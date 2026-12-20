//! Input of a headless host (`--listen`, `--powermove-mcp`) on Windows: its
//! stdin, ended by a console control event as end-of-file ends it. This is
//! the console-close/logoff/shutdown counterpart of `headless_input`'s Unix
//! signal handling: the host takes the same orderly end-of-input path instead
//! of dying with its projects half-written.
use std::io::Read;
use std::sync::mpsc;
use std::time::Duration;

static STOP: std::sync::OnceLock<mpsc::SyncSender<Option<Vec<u8>>>> = std::sync::OnceLock::new();

/// How long a signalled host has to close before it ends anyway (a script
/// holding the host, or an export, can outlast the signal's sender).
const CLOSE_LIMIT: Duration = Duration::from_secs(15);

unsafe extern "system" fn console_ctrl(ctrl: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
        CTRL_SHUTDOWN_EVENT,
    };
    if !matches!(
        ctrl,
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT
    ) {
        return windows::core::BOOL(0);
    }
    if let Some(stop) = STOP.get() {
        eprintln!("Powermove host: console control {ctrl}, closing its projects");
        let _ = stop.try_send(None);
        std::thread::spawn(|| {
            std::thread::sleep(CLOSE_LIMIT);
            eprintln!("Powermove host: still closing after {CLOSE_LIMIT:?}; ending");
            crate::quit_limit::stop_jobs_and_exit(1);
        });
        return windows::core::BOOL(1);
    }
    windows::core::BOOL(0)
}

/// Registers the console-control handler. A process that never takes
/// [`stdin`] keeps Windows' default behavior because the handler answers
/// events only once an input exists.
pub fn route_signals() {
    unsafe {
        let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(
            Some(console_ctrl),
            true,
        );
    }
}

/// The host's stdin. It reads as end-of-file once stdin ends or a console
/// control event [`route_signals`] hears arrives.
pub fn stdin() -> std::io::BufReader<Input> {
    let (tx, rx) = mpsc::sync_channel(8);
    let forward = tx.clone();
    // One input per process: a second would never see the control event.
    let _ = STOP.set(tx);
    let _ = std::thread::Builder::new()
        .name("pm-host-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                let mut chunk = vec![0; 64 * 1024];
                match stdin.read(&mut chunk) {
                    Ok(0) | Err(_) => {
                        let _ = forward.send(None);
                        return;
                    }
                    Ok(n) => {
                        chunk.truncate(n);
                        if forward.send(Some(chunk)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    std::io::BufReader::new(Input {
        chunks: rx,
        chunk: Vec::new(),
        at: 0,
        ended: false,
    })
}

pub struct Input {
    chunks: mpsc::Receiver<Option<Vec<u8>>>,
    chunk: Vec<u8>,
    at: usize,
    ended: bool,
}
impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.chunk.len() {
            if self.ended {
                return Ok(0);
            }
            match self.chunks.recv() {
                Ok(Some(chunk)) => {
                    self.chunk = chunk;
                    self.at = 0;
                }
                Ok(None) | Err(_) => self.ended = true,
            }
        }
        let n = out.len().min(self.chunk.len() - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn a_stop_reads_as_end_of_file_after_what_came_before() {
        let (tx, rx) = mpsc::sync_channel(4);
        let mut input = std::io::BufReader::new(Input {
            chunks: rx,
            chunk: Vec::new(),
            at: 0,
            ended: false,
        });
        tx.send(Some(b"{\"a\":1}\n{\"b\"".to_vec())).unwrap();
        tx.send(Some(b":2}\n".to_vec())).unwrap();
        tx.send(None).unwrap();
        tx.send(Some(b"after\n".to_vec())).unwrap();
        let lines: Vec<String> = (&mut input).lines().map(Result::unwrap).collect();
        assert_eq!(lines, ["{\"a\":1}", "{\"b\":2}"]);
        let mut rest = String::new();
        assert_eq!(input.read_line(&mut rest).unwrap(), 0);
    }
}
