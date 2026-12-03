//! Real speech through the real runtime and a real model. Ignored by default:
//! it needs the runtime folder (`PM_TRANSCRIBE_RUNTIME`: the platform
//! transcribe library, ggml, contract.json) and a downloaded model
//! (`PM_TRANSCRIBE_MODEL`, a catalog GGUF). Run it with `--ignored`; without
//! those it fails.
use pm_transcribe::runtime::Runtime;
use std::{path::PathBuf, process::Command, sync::atomic::AtomicBool};

#[cfg(target_os = "macos")]
fn synthesize(text: &str, out: &std::path::Path) -> bool {
    Command::new("/usr/bin/say")
        .args(["--file-format=WAVE", "--data-format=LEF32@16000", "-o"])
        .arg(out)
        .arg(text)
        .status()
        .unwrap()
        .success()
}
#[cfg(windows)]
fn synthesize(text: &str, out: &std::path::Path) -> bool {
    // System.Speech writes 16 kHz mono PCM; the text and output path cross as
    // environment variables, never as interpolated script.
    let script = r#"
Add-Type -AssemblyName System.Speech
$format = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono)
$speech = New-Object System.Speech.Synthesis.SpeechSynthesizer
$speech.SetOutputToWaveFile($env:PM_SPEECH_OUT, $format)
$speech.Speak($env:PM_SPEECH_TEXT)
$speech.Dispose()
"#;
    Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("PM_SPEECH_OUT", out)
        .env("PM_SPEECH_TEXT", text)
        .status()
        .unwrap()
        .success()
}
#[cfg(not(any(target_os = "macos", windows)))]
fn synthesize(_: &str, _: &std::path::Path) -> bool {
    false
}
fn wave_samples(bytes: &[u8]) -> Vec<f32> {
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let mut format = None;
    let mut data = None;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let start = at + 8;
        let end = start + size.min(bytes.len().saturating_sub(start));
        if id == b"fmt " {
            let chunk = &bytes[start..end];
            format = Some((
                u16::from_le_bytes(chunk[0..2].try_into().unwrap()),
                u16::from_le_bytes(chunk[2..4].try_into().unwrap()),
                u32::from_le_bytes(chunk[4..8].try_into().unwrap()),
                u16::from_le_bytes(chunk[14..16].try_into().unwrap()),
            ));
        } else if id == b"data" {
            data = Some(&bytes[start..end]);
        }
        at = start + size + size % 2;
    }
    let (kind, channels, rate, bits) = format.expect("WAVE fmt chunk");
    assert_eq!((channels, rate), (1, 16_000));
    let data = data.expect("WAVE data chunk");
    match (kind, bits) {
        // IEEE float32 (macOS `say`).
        (3, 32) => data
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect(),
        // PCM16 (Windows System.Speech).
        (1, 16) => data
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes(c.try_into().unwrap()) as f32 / 32768.)
            .collect(),
        _ => panic!("unsupported WAVE format {kind}/{bits}"),
    }
}
fn samples(text: &str) -> Vec<f32> {
    let out = std::env::temp_dir().join(format!("pm-transcribe-say-{}.wav", std::process::id()));
    assert!(synthesize(text, &out), "speech synthesis failed");
    let bytes = std::fs::read(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    wave_samples(&bytes)
}
#[test]
#[ignore = "needs PM_TRANSCRIBE_RUNTIME and PM_TRANSCRIBE_MODEL (a runtime folder and a downloaded model)"]
fn spoken_words_come_back_with_their_times() {
    let runtime = PathBuf::from(
        std::env::var_os("PM_TRANSCRIBE_RUNTIME").expect("set PM_TRANSCRIBE_RUNTIME"),
    );
    let model =
        PathBuf::from(std::env::var_os("PM_TRANSCRIBE_MODEL").expect("set PM_TRANSCRIBE_MODEL"));
    let runtime = Runtime::load(&runtime).unwrap();
    let mut model = runtime.model(&model, 4).unwrap();
    let audio = samples("The quick brown fox jumps over the lazy dog.");
    let result = model.run(&audio, None, &AtomicBool::new(false)).unwrap();
    eprintln!("heard: {:?} ({} words)", result.text, result.words.len());
    let text = result.text.to_lowercase();
    assert!(text.contains("quick brown fox"), "{result:?}");
    assert!(result.words.len() >= 8, "{result:?}");
    let duration_ms = (audio.len() * 1000 / 16_000) as i64;
    for pair in result.words.windows(2) {
        assert!(pair[0].t0_ms <= pair[1].t0_ms, "{result:?}");
    }
    assert!(
        result.words.iter().all(|w| w.t1_ms <= duration_ms + 200),
        "{result:?}"
    );
    // A raised flag stops the run.
    let cancelled = model.run(&audio, None, &AtomicBool::new(true));
    assert!(
        matches!(cancelled, Err(pm_transcribe::runtime::Error::Cancelled)),
        "{cancelled:?}"
    );
}
