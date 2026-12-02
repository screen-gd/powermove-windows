//! Decoders behind one interface, backend selection, sessions with exact
//! random access, hardware arbitration, and the decode service.
//!
//! Backend order per codec (section 13, decision 12, section 26 amendments
//! 6 and 13):
//!
//! | Codec | Backends, in order |
//! |---|---|
//! | ProRes (all) | VideoToolbox only |
//! | H.264 4:2:0 | VideoToolbox, FFmpeg |
//! | H.264 4:2:2 or 4:4:4 | FFmpeg, VideoToolbox (section 13: software) |
//! | HEVC, HEVC with alpha | VideoToolbox, FFmpeg |
//! | AV1 | VideoToolbox where the GPU decodes AV1 (M3 and later), dav1d |
//! | VP8, VP9 | FFmpeg native; with alpha, two paired FFmpeg native decoders |
//! | Everything else (DNxHD/DNxHR, CineForm, MJPEG, DV, MPEG-2, ...) | FFmpeg |
//!
//! On Windows, FFmpeg's D3D11VA hwaccel stands in for VideoToolbox: H.264,
//! HEVC and VP9 (8- or 10-bit 4:2:0) try D3D11VA, then FFmpeg; AV1 tries
//! D3D11VA, then dav1d. `PM_DECODE_SOFTWARE=1` skips D3D11VA.

pub mod arbiter;
pub mod diag;
pub mod scrub;
pub mod service;
pub mod session;
pub mod skip;

use crate::dav1d::Dav1dDecoder;
use crate::error::{MediaError, Result};
use crate::ff::alpha::AlphaPairDecoder;
use crate::ff::decoder::FfDecoder;
use crate::ff::{CodecInfo, Input, Packet};
use crate::frame::DecodedFrame;
use crate::index::FrameIndex;
use crate::pool::FramePool;
use crate::vt::DecodePurpose;
#[cfg(target_os = "macos")]
use crate::vt::{VtConfig, VtDecoder};
use arbiter::HardwareArbiter;
#[cfg(any(target_os = "macos", windows))]
use arbiter::{HwCodec, HwPermit};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Backend {
    VideoToolbox,
    Ffmpeg,
    Dav1d,
    /// VP8 or VP9 with alpha: two paired FFmpeg native decoders.
    FfmpegAlphaPair,
    /// FFmpeg's D3D11VA hwaccel (Windows), frames copied to the CPU.
    D3d11va,
}

/// What an open decoder is.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecoderInfo {
    pub backend: Backend,
    pub name: String,
    pub hardware: bool,
    /// Frames reach GPU-shareable memory without a copy.
    pub zero_copy: bool,
    /// VideoToolbox output format, when it applies.
    pub output: Option<String>,
}

/// One open decoder.
pub enum Decoder {
    #[cfg(target_os = "macos")]
    Vt {
        dec: VtDecoder,
        cfg: VtConfig,
        permit: Option<HwPermit>,
        /// Accounts for the CoreVideo buffers this decoder outputs.
        pool: FramePool,
    },
    Ff(FfDecoder),
    Dav1d(Dav1dDecoder),
    Alpha(AlphaPairDecoder),
    /// An FFmpeg decoder on the D3D11VA hwaccel and its hardware permit.
    #[cfg(windows)]
    D3d11 {
        dec: FfDecoder,
        permit: Option<HwPermit>,
    },
}

impl Decoder {
    pub fn info(&self) -> DecoderInfo {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, cfg, .. } => DecoderInfo {
                backend: Backend::VideoToolbox,
                name: format!("VideoToolbox {}", cfg.codec_type),
                hardware: dec.hardware(),
                zero_copy: true,
                output: Some(cfg.pixel_format.clone()),
            },
            Decoder::Ff(d) => DecoderInfo {
                backend: Backend::Ffmpeg,
                name: d.name().to_string(),
                hardware: false,
                zero_copy: d.direct(),
                output: None,
            },
            Decoder::Dav1d(_) => DecoderInfo {
                backend: Backend::Dav1d,
                name: "dav1d".into(),
                hardware: false,
                zero_copy: true,
                output: None,
            },
            Decoder::Alpha(d) => DecoderInfo {
                backend: Backend::FfmpegAlphaPair,
                name: d.name(),
                hardware: false,
                zero_copy: true,
                output: None,
            },
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => DecoderInfo {
                backend: Backend::D3d11va,
                name: format!("{} (D3D11VA)", dec.name()),
                hardware: dec.hardware(),
                zero_copy: !dec.hardware() && dec.direct(),
                output: None,
            },
        }
    }

    /// Sends one sample; appends any frames that are ready.
    pub fn send(&mut self, p: &Packet, out: &mut Vec<DecodedFrame>) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, pool, .. } => {
                let from = out.len();
                let r = dec.send(p, out);
                track(pool, &mut out[from..]);
                r
            }
            Decoder::Ff(d) => d.send(Some(p), out),
            Decoder::Dav1d(d) => d.send(Some(p), out),
            Decoder::Alpha(d) => d.send(Some(p), out),
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => dec.send(Some(p), out),
        }
    }

    /// Whether every sent sample's frame is available after [`sync`]
    /// without further input (no reorder delay inside the decoder).
    ///
    /// [`sync`]: Decoder::sync
    pub fn syncs(&self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { .. } => true,
            Decoder::Dav1d(_) => true,
            _ => false,
        }
    }

    /// Outputs every frame the decoder can produce from the samples sent so
    /// far without ending the stream (VideoToolbox waits for asynchronous
    /// frames; dav1d drains its frame threads).
    pub fn sync(&mut self, out: &mut Vec<DecodedFrame>) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, pool, .. } => {
                let from = out.len();
                let r = dec.sync(out);
                track(pool, &mut out[from..]);
                r
            }
            Decoder::Dav1d(d) => d.send(None, out),
            _ => Ok(()),
        }
    }

    /// End of stream: outputs every remaining frame. The decoder must be
    /// [`reset`](Decoder::reset) before more input.
    pub fn drain(&mut self, out: &mut Vec<DecodedFrame>) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { .. } => self.sync(out),
            Decoder::Ff(d) => d.send(None, out),
            Decoder::Dav1d(d) => d.send(None, out),
            Decoder::Alpha(d) => d.send(None, out),
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => dec.send(None, out),
        }
    }

    /// Prepares for decoding from another random-access point: an
    /// end-of-sequence sample for VideoToolbox, a flush for software decoders.
    pub fn reset(&mut self) -> Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, .. } => dec.start_sequence(),
            Decoder::Ff(d) => {
                d.flush();
                Ok(())
            }
            Decoder::Dav1d(d) => {
                d.flush();
                Ok(())
            }
            Decoder::Alpha(d) => {
                d.flush();
                Ok(())
            }
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => {
                dec.flush();
                Ok(())
            }
        }
    }

    /// Samples whose decode failed (VideoToolbox reports per frame).
    pub fn failures(&mut self) -> Vec<(i64, i32)> {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, .. } => std::mem::take(&mut dec.failures),
            _ => vec![],
        }
    }

    /// Invalidates a VideoToolbox session (or makes a D3D11VA decoder fail)
    /// as the system does when it takes the hardware away; `false` for
    /// other decoders. For tests.
    #[doc(hidden)]
    pub fn invalidate_hardware(&mut self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            Decoder::Vt { dec, .. } => {
                dec.invalidate();
                true
            }
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => dec.invalidate_hardware(),
            _ => false,
        }
    }

    /// Gives back a VideoToolbox decoder's hardware session permit (one
    /// that failed: its replacement may need it).
    pub fn release_hardware(&mut self) {
        #[cfg(target_os = "macos")]
        if let Decoder::Vt { permit, .. } = self {
            *permit = None;
        }
        #[cfg(windows)]
        if let Decoder::D3d11 { permit, .. } = self {
            *permit = None;
        }
    }

    /// Frames copied into GPU-shareable memory so far.
    pub fn copies(&self) -> usize {
        match self {
            Decoder::Ff(d) => d.copies,
            Decoder::Alpha(d) => d.copies(),
            #[cfg(windows)]
            Decoder::D3d11 { dec, .. } => dec.copies,
            _ => 0,
        }
    }
}

/// Counts VideoToolbox's output buffers in the frame pool's report.
#[cfg(target_os = "macos")]
fn track(pool: &FramePool, frames: &mut [DecodedFrame]) {
    for f in frames {
        if let crate::frame::Pixels::CoreVideo(b) = &mut f.pixels {
            b.track(pool);
        }
    }
}

/// Backend preferences for a stream, most preferred first.
#[cfg(target_os = "macos")]
pub fn backends(info: &CodecInfo, idx: &FrameIndex) -> Vec<Backend> {
    let prores = idx
        .config
        .fourcc
        .is_some_and(|f| crate::vt::is_prores_fourcc(&f))
        || info.codec == "prores";
    match info.codec.as_str() {
        _ if prores => vec![Backend::VideoToolbox],
        "h264" if (info.log2_chroma_w, info.log2_chroma_h) != (1, 1) => {
            vec![Backend::Ffmpeg, Backend::VideoToolbox]
        }
        "h264" | "hevc" => vec![Backend::VideoToolbox, Backend::Ffmpeg],
        "av1" => {
            if unsafe {
                crate::apple::cf::VTIsHardwareDecodeSupported(crate::apple::cf::fcc(b"av01"))
            } != 0
            {
                vec![Backend::VideoToolbox, Backend::Dav1d]
            } else {
                vec![Backend::Dav1d]
            }
        }
        "vp8" | "vp9" if info.alpha_mode => vec![Backend::FfmpegAlphaPair],
        _ => vec![Backend::Ffmpeg],
    }
}

/// Backend preferences on Windows: D3D11VA first for 8- and 10-bit 4:2:0
/// H.264 (8-bit), HEVC, VP9 and AV1 without alpha that the GPU decodes at
/// the stream's profile and size, unless `PM_DECODE_SOFTWARE=1`; then the
/// software backends as elsewhere.
#[cfg(windows)]
pub fn backends(info: &CodecInfo, idx: &FrameIndex) -> Vec<Backend> {
    let hardware = !crate::ff::hw::forced_software()
        && !info.alpha_mode
        && matches!(info.codec.as_str(), "h264" | "hevc" | "vp9" | "av1")
        && match crate::ff::hw::decodes(info, idx) {
            Ok(()) => true,
            Err(why) => {
                if std::env::var_os("PM_MEDIA_TRACE").is_some() {
                    eprintln!("{}: no D3D11VA: {why}", info.codec);
                }
                false
            }
        };
    let mut order = match info.codec.as_str() {
        "av1" => vec![Backend::Dav1d],
        "vp8" | "vp9" if info.alpha_mode => vec![Backend::FfmpegAlphaPair],
        _ => vec![Backend::Ffmpeg],
    };
    if hardware {
        order.insert(0, Backend::D3d11va);
    }
    order
}

/// Backend preferences off macOS and Windows: software, through FFmpeg's
/// decoders and dav1d.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn backends(info: &CodecInfo, idx: &FrameIndex) -> Vec<Backend> {
    let _ = idx;
    match info.codec.as_str() {
        "av1" => vec![Backend::Dav1d],
        "vp8" | "vp9" if info.alpha_mode => vec![Backend::FfmpegAlphaPair],
        _ => vec![Backend::Ffmpeg],
    }
}

/// Everything needed to open decoders for one stream.
pub struct StreamSpec<'a> {
    pub input: &'a Input,
    pub stream: usize,
    pub info: &'a CodecInfo,
    pub index: &'a FrameIndex,
    pub extradata: &'a [u8],
}

/// Opens the first backend that works for `spec`; `prefer` overrides the
/// order (it must be one of [`backends`]). Returns the decoder and the
/// reasons earlier backends were skipped.
pub fn open(
    spec: &StreamSpec<'_>,
    purpose: DecodePurpose,
    pool: &FramePool,
    arbiter: &dyn HardwareArbiter,
    threads: i32,
    prefer: Option<Backend>,
) -> Result<(Decoder, Vec<String>)> {
    let input = spec.input;
    let stream = Stream {
        stream: spec.stream,
        info: spec.info,
        index: spec.index,
        extradata: spec.extradata,
    };
    open_lazily(&stream, &|| Ok(input), purpose, pool, arbiter, threads, prefer)
}

/// A stream to open decoders for, without its demuxer.
pub(crate) struct Stream<'a> {
    pub stream: usize,
    pub info: &'a CodecInfo,
    pub index: &'a FrameIndex,
    pub extradata: &'a [u8],
}

/// As [`open`], asking `input` for the FFmpeg demuxer only when a backend
/// that reads through it (FFmpeg, its alpha pair) is tried. VideoToolbox
/// and dav1d decode from the index's samples and never need it, so a
/// session that opens one of those does not open (and probe) the file in
/// FFmpeg as well. A failed `input` is that backend's skip reason.
pub(crate) fn open_lazily<'i>(
    spec: &Stream<'_>,
    input: &impl Fn() -> Result<&'i Input>,
    purpose: DecodePurpose,
    pool: &FramePool,
    arbiter: &dyn HardwareArbiter,
    threads: i32,
    prefer: Option<Backend>,
) -> Result<(Decoder, Vec<String>)> {
    let mut order = backends(spec.info, spec.index);
    if let Some(p) = prefer {
        if !order.contains(&p) {
            return Err(MediaError::unsupported(format!(
                "{p:?} does not decode {}",
                spec.info.codec
            )));
        }
        order.retain(|b| *b != p);
        order.insert(0, p);
    }
    let mut skipped = Vec::new();
    for b in order {
        let r = match b {
            #[cfg(target_os = "macos")]
            Backend::VideoToolbox => open_vt(spec, purpose, arbiter, pool),
            #[cfg(not(target_os = "macos"))]
            Backend::VideoToolbox => {
                let _ = arbiter;
                Err(MediaError::unsupported("VideoToolbox is macOS only"))
            }
            Backend::Ffmpeg => input().and_then(|input| {
                FfDecoder::new_for_purpose(input, spec.stream, None, pool.clone(), threads, purpose)
                    .map(Decoder::Ff)
            }),
            Backend::Dav1d => Dav1dDecoder::new(pool.clone(), threads).map(Decoder::Dav1d),
            Backend::FfmpegAlphaPair => input().and_then(|input| {
                AlphaPairDecoder::new(input, spec.stream, pool.clone(), threads, purpose)
                    .map(Decoder::Alpha)
            }),
            #[cfg(windows)]
            Backend::D3d11va => {
                input().and_then(|input| open_d3d11(spec, input, purpose, arbiter, pool, threads))
            }
            #[cfg(not(windows))]
            Backend::D3d11va => Err(MediaError::unsupported("D3D11VA is Windows only")),
        };
        match r {
            Ok(d) => return Ok((d, skipped)),
            Err(e) => skipped.push(format!("{b:?}: {e}")),
        }
    }
    Err(MediaError::unsupported(format!(
        "no decoder for {}: {}",
        spec.info.codec,
        skipped.join("; ")
    )))
}

/// A D3D11VA decoder holding a hardware permit for its codec; without a
/// permit, or when the GPU or FFmpeg cannot decode the stream, the next
/// (software) backend opens instead.
#[cfg(windows)]
fn open_d3d11(
    spec: &Stream<'_>,
    input: &Input,
    purpose: DecodePurpose,
    arbiter: &dyn HardwareArbiter,
    pool: &FramePool,
    threads: i32,
) -> Result<Decoder> {
    let codec = match spec.info.codec.as_str() {
        "h264" => HwCodec::H264,
        "hevc" => HwCodec::Hevc,
        "av1" => HwCodec::Av1,
        _ => HwCodec::Other,
    };
    let permit = arbiter.try_acquire(codec).ok_or_else(|| {
        MediaError::unsupported(format!("no hardware {codec:?} session available"))
    })?;
    let dec = FfDecoder::new_d3d11va(input, spec.stream, pool.clone(), threads, purpose)?;
    Ok(Decoder::D3d11 {
        dec,
        permit: Some(permit),
    })
}

#[cfg(target_os = "macos")]
fn open_vt(
    spec: &Stream<'_>,
    purpose: DecodePurpose,
    arbiter: &dyn HardwareArbiter,
    pool: &FramePool,
) -> Result<Decoder> {
    let cfg = VtConfig::new(spec.info, spec.index, spec.extradata, purpose)?;
    let codec = HwCodec::from_fourcc(cfg.codec_fcc);
    let permit = if cfg.hardware_supported {
        arbiter.try_acquire(codec)
    } else {
        None
    };
    // Without a hardware session: ProRes still decodes in VideoToolbox's
    // software decoder (decision 12 keeps ProRes in VideoToolbox); other
    // codecs fall back to the next backend.
    if cfg.hardware_supported && permit.is_none() && !cfg.prores {
        return Err(MediaError::unsupported(format!(
            "no hardware {codec:?} session available"
        )));
    }
    let dec = VtDecoder::new(&cfg, spec.index.timebase, permit.is_some())?;
    Ok(Decoder::Vt {
        dec,
        cfg,
        permit,
        pool: pool.clone(),
    })
}
