//! Forward multiline arguments and real pipes without the Windows command shell.
use std::{
    env,
    path::Path,
    process::{self, Command},
};

fn main() {
    let exe = env::current_exe().unwrap();
    let script = Path::new(env!("FIXTURE_DIR"))
        .join(exe.file_stem().unwrap())
        .with_extension("py");
    let status = Command::new(env!("FIXTURE_PYTHON"))
        .arg(script)
        .args(env::args_os().skip(1))
        .status()
        .unwrap();
    process::exit(status.code().unwrap_or(1));
}
