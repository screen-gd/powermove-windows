//! Windows proxy generation through the bundled FFmpeg encoders: ProRes
//! video, ProRes with alpha, and an image sequence.
#![cfg(all(windows, feature = "generation"))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use pm_protocol::priority::{ProxyFormat, ProxySize};
use pm_proxy::{
    GenerationControl, GenerationRequest, ProxyStore, SequenceFrame, SequenceManifest,
    SequenceRate, generate_with_disk_probe,
};

fn tools() -> (PathBuf, PathBuf) {
    let dir = PathBuf::from(std::env::var_os("PM_FFMPEG_DIR").expect("source engine/env.ps1"));
    let bin = dir.join("bin");
    (
        bin.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)),
        bin.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX)),
    )
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn quota(_: &Path) -> pm_proxy::Result<(u64, u64)> {
    Ok((40 << 30, 100 << 30))
}

fn control<'a>(cancel: &'a AtomicBool, progress: &'a dyn Fn(f64)) -> GenerationControl<'a> {
    GenerationControl {
        cancel,
        pause: &|| false,
        on_pause: &|_| {},
        on_progress: progress,
    }
}

fn generate(
    source: &Path,
    hash: &str,
    format: ProxyFormat,
    ffmpeg: &Path,
    ffprobe: &Path,
    store: &ProxyStore,
    cancel: &AtomicBool,
) -> pm_proxy::GeneratedProxy {
    generate_with_disk_probe(
        GenerationRequest {
            source,
            source_hash: hash,
            format,
            size: ProxySize::Half,
            ffmpeg,
            ffprobe,
            store,
            control: control(cancel, &|_| {}),
        },
        &quota,
    )
    .unwrap()
}

#[test]
fn windows_bundled_ffmpeg_generates_video_proxies() {
    let (ffmpeg, ffprobe) = tools();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.mov");
    run(Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=24000/1001:duration=0.5",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "proxy",
            "-pix_fmt",
            "yuv422p10le",
        ])
        .arg(&source));

    let store = ProxyStore::open(temp.path().join("store")).unwrap();
    let cancel = AtomicBool::new(false);
    let hash = blake3::hash(&std::fs::read(&source).unwrap())
        .to_hex()
        .to_string();
    let made = generate(
        &source,
        &hash,
        ProxyFormat::ProResProxy,
        &ffmpeg,
        &ffprobe,
        &store,
        &cancel,
    );
    assert_eq!(made.stored.recipe.codec(), "prores_proxy");
    assert_eq!(
        (made.stored.recipe.width, made.stored.recipe.height),
        (80, 46)
    );

    let alpha = temp.path().join("alpha.mov");
    run(Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red@0.5:s=160x90:r=24:d=0.5,format=yuva444p10le",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4444",
            "-pix_fmt",
            "yuva444p10le",
        ])
        .arg(&alpha));
    let hash = blake3::hash(&std::fs::read(&alpha).unwrap())
        .to_hex()
        .to_string();
    let made = generate(
        &alpha,
        &hash,
        ProxyFormat::Hevc10,
        &ffmpeg,
        &ffprobe,
        &store,
        &cancel,
    );
    assert_eq!(made.stored.recipe.codec(), "prores_4444");
    assert!(made.stored.recipe.source_has_alpha);
}

#[test]
fn windows_media_foundation_generates_an_hevc_proxy_when_available() {
    let (ffmpeg, ffprobe) = tools();
    let available = [true, false].iter().any(|hardware| {
        Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=80x46:rate=24:duration=0.05",
                "-frames:v",
                "1",
                "-pix_fmt",
                "p010le",
                "-c:v",
                "hevc_mf",
                "-hw_encoding",
                if *hardware { "1" } else { "0" },
                "-bf",
                "0",
                "-f",
                "null",
                "-",
            ])
            .output()
            .is_ok_and(|output| output.status.success())
    });
    if !available {
        eprintln!("NOT RUN: no hardware or software Media Foundation HEVC encoder");
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("hevc-source.mov");
    run(Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=24000/1001:duration=0.5",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "proxy",
            "-pix_fmt",
            "yuv422p10le",
        ])
        .arg(&source));
    let hash = blake3::hash(&std::fs::read(&source).unwrap())
        .to_hex()
        .to_string();
    let store = ProxyStore::open(temp.path().join("store")).unwrap();
    let cancel = AtomicBool::new(false);
    let made = generate(
        &source,
        &hash,
        ProxyFormat::Hevc10,
        &ffmpeg,
        &ffprobe,
        &store,
        &cancel,
    );
    assert_eq!(made.stored.recipe.codec(), "hevc_10");
}

#[test]
fn windows_bundled_ffmpeg_generates_a_sequence_proxy() {
    let (ffmpeg, ffprobe) = tools();
    let temp = tempfile::tempdir().unwrap();
    let frames = temp.path().join("frames");
    std::fs::create_dir(&frames).unwrap();
    run(Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=24:duration=0.25",
            "-frames:v",
            "3",
            "-pix_fmt",
            "rgb24",
        ])
        .arg(frames.join("frame-%04d.png")));

    let frames: Vec<SequenceFrame> = (1..=3)
        .map(|n| {
            let path = frames.join(format!("frame-{n:04}.png"));
            SequenceFrame {
                hash: blake3::hash(&std::fs::read(&path).unwrap())
                    .to_hex()
                    .to_string(),
                path,
            }
        })
        .collect();
    let manifest = SequenceManifest {
        powermove_sequence: 1,
        rate: SequenceRate { num: 24, den: 1 },
        frames,
    };
    let source = temp.path().join("sequence.json");
    std::fs::write(&source, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let hash = manifest.content_hash().unwrap();
    let store = ProxyStore::open(temp.path().join("store")).unwrap();
    let cancel = AtomicBool::new(false);
    let made = generate(
        &source,
        &hash,
        ProxyFormat::ProResProxy,
        &ffmpeg,
        &ffprobe,
        &store,
        &cancel,
    );
    assert_eq!(made.stored.recipe.codec(), "prores_proxy");
    assert_eq!(
        made.stored.recipe.sequence,
        Some(pm_proxy::SEQUENCE_PIPELINE)
    );
}
