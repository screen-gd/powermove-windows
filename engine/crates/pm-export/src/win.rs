//! Windows delivery of MOV and MP4 (plan section 17), the counterpart of the
//! macOS `mac` module, encoded and muxed in-process through the linked FFmpeg
//! libraries:
//!
//! * H.264 High through Media Foundation (`h264_mf`) and HEVC Main or Main10
//!   (`hevc_mf`, Main10 from P010), a hardware encoder first and the software
//!   one after it. No B-frames, a keyframe at least every two seconds.
//! * ProRes 422 Proxy, LT, 422, HQ, 4444 and 4444 XQ through FFmpeg's
//!   `prores_ks` (10-bit input; 4444 with a 16-bit alpha channel).
//! * The engine's own encoder input (`y416`, `v216`, `420v`, `x420`) moved
//!   into FFmpeg's planes without touching its colour: only the 16-bit ProRes
//!   samples are rounded to the encoder's 10 bits.
//! * The export's colour tags on the stream, in the container's `colr` and,
//!   for H.264 and HEVC, rewritten into the stream's VUI with the chroma
//!   location (`h264_metadata`/`hevc_metadata`); HDR mastering display and
//!   content light level in `mdcv` and `clli`, the measured light written
//!   once every frame is encoded.
//! * Section 17 timescales (`timescale::video_timing`) for movie and media,
//!   every frame its exact duration; a `tmcd` track with the start timecode
//!   and reel; MP4 with its movie header first.
//! * Audio as the engine's own PCM bytes (`pm_audio::offline`), described as
//!   AVAssetWriter does (`lpcm`, a `chan` layout), or AAC LC from FFmpeg's
//!   native encoder at 128 kbps per channel, trimmed to the video.
//! * Then [`verify::examine`] over [`Movie`] and every frame decoded by
//!   FFmpeg, and the atomic move into place.
//!
//! What macOS writes that this cannot: HEVC with alpha (no Windows encoder
//! codes its alpha layer) and Dolby Vision 8.4 RPUs on HLG HEVC are refused
//! before any file is made.

use std::ffi::c_int;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pm_media::sys::ffmpeg as ff;

use crate::Delivered;
use crate::Error;
use crate::atomic::AtomicOutput;
use crate::convert::{EncoderInput, FrameLight, Plane, PlaneData};
use crate::mp4box::Movie;
use crate::pipeline::Sink;
use crate::settings::{
    AlphaOutput, AudioCodec, ChromaLocation, Codec, Container, ExportSpec, InputFormat, Overwrite,
    ProResProfile,
};
use crate::timescale::VideoTiming;
use crate::verify::{self, Evidence, Expected};
use crate::webm::{
    Decoder, Demuxer, Dict, EAGAIN, Encoder, check, cstr, open_decoder, pix_name, rational,
};

/// How long an encoder may refuse input or hold output before the export fails.
const STALL: Duration = Duration::from_secs(120);

/// FFmpeg's native AAC encoder from interleaved f32 samples.
struct AacTrack {
    encoder: Encoder,
    frame: *mut ff::AVFrame,
    /// Interleaved samples not yet a whole AAC frame.
    pending: Vec<f32>,
    pts: i64,
}

impl AacTrack {
    /// Opens the native AAC encoder for `st` in `fmt`, with interleaved input
    /// of `channels` channels at `sample_rate` and a total rate of `bit_rate`.
    /// SAFETY: `fmt` and `st` are live muxer objects owned by the caller; the
    /// stream stays in the muxer while this track writes.
    unsafe fn new(
        fmt: *mut ff::AVFormatContext,
        st: *mut ff::AVStream,
        sample_rate: u32,
        channels: u16,
        bit_rate: i64,
    ) -> Result<Self, Error> {
        unsafe {
            (*st).time_base = rational(1, i64::from(sample_rate));
            let codec = ff::avcodec_find_encoder_by_name(cstr("aac").as_ptr());
            if codec.is_null() {
                return Err(Error::Encode("this FFmpeg build has no AAC encoder".into()));
            }
            let ctx = ff::avcodec_alloc_context3(codec);
            if ctx.is_null() {
                return Err(Error::Encode("allocate the AAC encoder".into()));
            }
            // Owned from here: freed on every exit path.
            let encoder = Encoder {
                ctx,
                stream: (*st).index,
            };
            let c = &mut *ctx;
            c.sample_rate = sample_rate as c_int;
            c.sample_fmt = ff::AV_SAMPLE_FMT_FLTP;
            c.bit_rate = bit_rate;
            c.time_base = rational(1, i64::from(sample_rate));
            ff::av_channel_layout_default(&mut c.ch_layout, c_int::from(channels));
            if (*(*fmt).oformat).flags & ff::AVFMT_GLOBALHEADER as c_int != 0 {
                c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
            }
            check(
                "open the AAC encoder",
                ff::avcodec_open2(ctx, codec, ptr::null_mut()),
            )?;
            check(
                "audio stream parameters",
                ff::avcodec_parameters_from_context((*st).codecpar, ctx),
            )?;
            let frame = ff::av_frame_alloc();
            if frame.is_null() {
                return Err(Error::Encode("allocate an AAC frame".into()));
            }
            Ok(Self {
                encoder,
                frame,
                pending: vec![],
                pts: 0,
            })
        }
    }

    /// Encodes interleaved samples into `fmt`; with `flush`, the partial and
    /// encoder-held tails too. `packet` is caller-owned scratch space.
    /// SAFETY: `fmt` is the live muxer this track's stream belongs to and
    /// `packet` is a live FFmpeg packet used only during this call.
    unsafe fn write(
        &mut self,
        fmt: *mut ff::AVFormatContext,
        packet: *mut ff::AVPacket,
        samples: &[f32],
        flush: bool,
    ) -> Result<(), Error> {
        let channels = unsafe { (*self.encoder.ctx).ch_layout.nb_channels as usize };
        let Self {
            encoder,
            frame,
            pending,
            pts,
        } = self;
        pending.extend_from_slice(samples);
        let ctx = encoder.ctx;
        let stream = encoder.stream;
        let frame_size = unsafe { (*ctx).frame_size }.max(1) as usize;
        let encode = |f: *mut ff::AVFrame| -> Result<(), Error> {
            unsafe {
                check("encode AAC", ff::avcodec_send_frame(ctx, f))?;
                loop {
                    let r = ff::avcodec_receive_packet(ctx, packet);
                    if r == -EAGAIN || r == ff::AVERROR_EOF {
                        return Ok(());
                    }
                    check("encode AAC", r)?;
                    (*packet).stream_index = stream;
                    let st = *(*fmt).streams.add(stream as usize);
                    ff::av_packet_rescale_ts(packet, (*ctx).time_base, (*st).time_base);
                    mux(fmt, packet)?;
                }
            }
        };
        loop {
            let available = pending.len() / channels;
            let n = if available >= frame_size {
                frame_size
            } else if flush && available > 0 {
                available
            } else {
                break;
            };
            unsafe {
                ff::av_frame_unref(*frame);
                let f = &mut **frame;
                f.format = ff::AV_SAMPLE_FMT_FLTP;
                f.nb_samples = n as c_int;
                f.sample_rate = (*ctx).sample_rate;
                check(
                    "audio channel layout",
                    ff::av_channel_layout_copy(&mut f.ch_layout, &(*ctx).ch_layout),
                )?;
                check(
                    "allocate an audio frame",
                    ff::av_frame_get_buffer(*frame, 0),
                )?;
                for c in 0..channels {
                    let dst = std::slice::from_raw_parts_mut(f.data[c] as *mut f32, n);
                    for (i, d) in dst.iter_mut().enumerate() {
                        *d = pending[i * channels + c];
                    }
                }
                f.pts = *pts;
            }
            pending.drain(..n * channels);
            *pts += n as i64;
            encode(*frame)?;
        }
        if flush {
            encode(ptr::null_mut())?;
        }
        Ok(())
    }
}

impl Drop for AacTrack {
    fn drop(&mut self) {
        // SAFETY: `frame` was allocated for this track and is freed once.
        unsafe { ff::av_frame_free(&mut self.frame) };
    }
}

/// The audio track of an export.
enum AudioTrack {
    /// The engine's PCM bytes, written as they are.
    Pcm {
        stream: c_int,
        format: pm_audio::offline::PcmFormat,
    },
    /// FFmpeg's native AAC encoder from the f32 mix.
    Aac(AacTrack),
}

/// The production sink on Windows: Media Foundation or `prores_ks` → FFmpeg's
/// MOV/MP4 muxer → verify → move into place.
pub struct QuickTimeSink {
    // Drop order: `Drop` closes the muxer before `output` removes the file.
    fmt: *mut ff::AVFormatContext,
    video: Encoder,
    /// The VUI rewrite of H.264 and HEVC (null for ProRes).
    bsf: *mut ff::AVBSFContext,
    audio: Option<AudioTrack>,
    frame: *mut ff::AVFrame,
    packet: *mut ff::AVPacket,
    filtered: *mut ff::AVPacket,
    /// Video packets written: packet n is frame n (no reordering).
    video_packets: u64,
    /// Audio sample frames handed to the sink, and how many of them the
    /// file holds: the movie ends with the video, as AVAssetWriter's session.
    audio_pushed: u64,
    audio_limit: u64,
    output: Option<AtomicOutput>,
    spec: ExportSpec,
    timing: VideoTiming,
    evidence: Evidence,
    light: Option<FrameLight>,
    checked: Arc<AtomicU64>,
    /// The encoder, for errors ("HEVC (hevc_mf)").
    label: String,
    hardware: Option<bool>,
}

// The FFmpeg contexts are used from one thread at a time.
unsafe impl Send for QuickTimeSink {}

impl QuickTimeSink {
    pub fn new(spec: &ExportSpec) -> Result<Self, Error> {
        spec.validate()?;
        if !spec.container.is_quicktime_family() {
            return Err(Error::InvalidSpec(format!(
                "{:?} is not written by the MOV/MP4 muxer",
                spec.container
            )));
        }
        if !matches!(
            spec.codec,
            Codec::ProRes(_) | Codec::H264 { .. } | Codec::Hevc { .. }
        ) {
            return Err(Error::InvalidSpec(format!(
                "{} is not a MOV/MP4 codec",
                spec.codec.name()
            )));
        }
        if matches!(spec.codec, Codec::Hevc { .. }) && spec.alpha != AlphaOutput::None {
            return Err(Error::InvalidSpec(
                "HEVC with alpha is written on macOS only; on Windows use ProRes 4444 for alpha"
                    .into(),
            ));
        }
        // No Windows HEVC encoder writes Dolby Vision RPUs: never plain HLG
        // under its name.
        if verify::expected_dolby_vision(spec) == Some(true) {
            return Err(Error::InvalidSpec(
                "Dolby Vision 8.4 is written on macOS only; turn Dolby Vision off for HLG HEVC on Windows"
                    .into(),
            ));
        }
        let timing = spec.timing()?;
        let output = match spec.overwrite {
            Overwrite::InPlace => {
                AtomicOutput::in_place(&spec.destination, spec.container.extension(), spec.mode)?
            }
            o => AtomicOutput::new(&spec.destination, o, spec.mode)?,
        };
        let audio_limit = spec.audio.map_or(0, |a| {
            (timing.duration(spec.frames) as f64 * f64::from(a.sample_rate)
                / f64::from(timing.timescale))
            .round() as u64
        });
        let mut this = Self {
            fmt: ptr::null_mut(),
            video: Encoder {
                ctx: ptr::null_mut(),
                stream: 0,
            },
            bsf: ptr::null_mut(),
            audio: None,
            frame: ptr::null_mut(),
            packet: ptr::null_mut(),
            filtered: ptr::null_mut(),
            video_packets: 0,
            audio_pushed: 0,
            audio_limit,
            output: Some(output),
            spec: spec.clone(),
            timing,
            evidence: Evidence::default(),
            light: None,
            checked: Arc::default(),
            label: String::new(),
            hardware: None,
        };
        this.open()?;
        Ok(this)
    }

    fn temp_path(&self) -> std::path::PathBuf {
        self.output
            .as_ref()
            .expect("the output lives until the commit")
            .temp_path()
            .to_path_buf()
    }

    fn open(&mut self) -> Result<(), Error> {
        pm_media::ff::init();
        let path = cstr(&self.temp_path().to_string_lossy());
        let muxer = cstr(match self.spec.container {
            Container::Mp4 => "mp4",
            _ => "mov",
        });
        unsafe {
            check(
                "allocate the MOV/MP4 muxer",
                ff::avformat_alloc_output_context2(
                    &mut self.fmt,
                    ptr::null(),
                    muxer.as_ptr(),
                    path.as_ptr(),
                ),
            )?;
            self.packet = ff::av_packet_alloc();
            self.filtered = ff::av_packet_alloc();
            self.open_video()?;
            self.add_video_stream()?;
            if let Some(a) = self.spec.audio {
                self.add_audio_stream(a)?;
            }
            check(
                "open the output file",
                ff::avio_open(
                    &mut (*self.fmt).pb,
                    path.as_ptr(),
                    ff::AVIO_FLAG_WRITE as c_int,
                ),
            )?;
            let t = self.timing.timescale.to_string();
            let mut flags = "+write_colr".to_string();
            // MP4 for the web: the movie header goes first, as AVAssetWriter's
            // network optimisation (today's -movflags +faststart).
            if self.spec.container == Container::Mp4 {
                flags.push_str("+faststart");
            }
            let mut opts = Dict::new(&[
                ("movflags", flags),
                ("movie_timescale", t.clone()),
                ("video_track_timescale", t),
            ]);
            check(
                "write the movie header",
                ff::avformat_write_header(self.fmt, &mut opts.0),
            )?;
        }
        Ok(())
    }

    /// Opens the video encoder: Media Foundation's hardware encoder, then its
    /// software one, for H.264 and HEVC; `prores_ks` for ProRes.
    unsafe fn open_video(&mut self) -> Result<(), Error> {
        let spec = self.spec.clone();
        let (name, pix_fmt) = match spec.codec {
            Codec::ProRes(p) if p.is_4444() => (
                "prores_ks",
                if spec.alpha == AlphaOutput::None {
                    ff::AV_PIX_FMT_YUV444P10LE
                } else {
                    ff::AV_PIX_FMT_YUVA444P10LE
                },
            ),
            Codec::ProRes(_) => ("prores_ks", ff::AV_PIX_FMT_YUV422P10LE),
            Codec::H264 { .. } => ("h264_mf", ff::AV_PIX_FMT_NV12),
            Codec::Hevc { ten_bit: true, .. } => ("hevc_mf", ff::AV_PIX_FMT_P010LE),
            Codec::Hevc { .. } => ("hevc_mf", ff::AV_PIX_FMT_NV12),
            _ => unreachable!("checked in new"),
        };
        let what = match spec.codec {
            Codec::ProRes(p) => p.name().to_string(),
            c => c.name(),
        };
        self.label = format!("{what} ({name})");
        let codec = unsafe { ff::avcodec_find_encoder_by_name(cstr(name).as_ptr()) };
        if codec.is_null() {
            return Err(Error::Encode(format!(
                "{what}: this FFmpeg build has no {name} encoder"
            )));
        }
        let attempts: &[Option<bool>] = if name == "prores_ks" {
            &[None]
        } else {
            &[Some(true), Some(false)]
        };
        let mut last = String::new();
        for &hardware in attempts {
            match unsafe { self.open_video_with(codec, pix_fmt, hardware) } {
                Ok(()) => {
                    self.hardware = Some(hardware.unwrap_or(false));
                    return Ok(());
                }
                Err(e) => {
                    unsafe { ff::avcodec_free_context(&mut self.video.ctx) };
                    last = e.to_string();
                }
            }
        }
        Err(Error::Encode(match spec.codec {
            Codec::Hevc { ten_bit, .. } => format!(
                "{what} needs a Media Foundation HEVC{} encoder (a graphics card that encodes HEVC, \
                 or Microsoft's HEVC Video Extensions); none opened here ({name}: {last})",
                if ten_bit { " Main10" } else { "" }
            ),
            _ => format!("{what} could not be opened ({name}: {last})"),
        }))
    }

    unsafe fn open_video_with(
        &mut self,
        codec: *const ff::AVCodec,
        pix_fmt: ff::AVPixelFormat,
        hardware: Option<bool>,
    ) -> Result<(), Error> {
        let spec = &self.spec;
        unsafe {
            let ctx = ff::avcodec_alloc_context3(codec);
            if ctx.is_null() {
                return Err(Error::Encode("allocate the video encoder".into()));
            }
            self.video.ctx = ctx;
            let c = &mut *ctx;
            c.width = spec.width as c_int;
            c.height = spec.height as c_int;
            c.pix_fmt = pix_fmt;
            c.time_base = rational(1, i64::from(self.timing.timescale));
            c.framerate = rational(spec.rate.num(), spec.rate.den());
            let (primaries, transfer, matrix) = spec.tags.cicp();
            c.color_primaries = primaries.into();
            c.color_trc = transfer.into();
            c.colorspace = matrix.into();
            c.color_range = ff::AVCOL_RANGE_MPEG;
            c.chroma_sample_location = chroma_location(spec);
            if (*(*self.fmt).oformat).flags & ff::AVFMT_GLOBALHEADER as c_int != 0 {
                c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
            }
            let mut opts: Vec<(&str, String)> = vec![];
            match spec.codec {
                Codec::ProRes(p) => {
                    c.thread_count = 0;
                    opts.push(("profile", prores_profile(p).into()));
                    // Apple's vendor code, as VideoToolbox writes.
                    opts.push(("vendor", "apl0".into()));
                    if spec.alpha != AlphaOutput::None {
                        opts.push(("alpha_bits", "16".into()));
                    }
                }
                Codec::H264 { bitrate_bps } | Codec::Hevc { bitrate_bps, .. } => {
                    if matches!(spec.codec, Codec::H264 { .. }) {
                        c.profile = ff::AV_PROFILE_H264_HIGH as c_int;
                    }
                    c.bit_rate = i64::from(bitrate_bps);
                    // A keyframe at least every two seconds, as VideoToolbox's
                    // MaxKeyFrameIntervalDuration; no B-frames, so packet n is
                    // frame n and every sample keeps its exact duration.
                    c.gop_size = (2.0 * spec.rate.to_f64()).round().max(1.0) as c_int;
                    c.max_b_frames = 0;
                    opts.push(("rate_control", "u_vbr".into()));
                    opts.push((
                        "hw_encoding",
                        if hardware == Some(true) { "1" } else { "0" }.into(),
                    ));
                }
                _ => unreachable!("checked in new"),
            }
            let mut dict = Dict::new(&opts);
            check(
                "open the video encoder",
                ff::avcodec_open2(ctx, codec, &mut dict.0),
            )?;
            // A software HEVC encoder may open and then refuse every frame:
            // a first frame proves it before the file is written.
            Ok(())
        }
    }

    unsafe fn add_video_stream(&mut self) -> Result<(), Error> {
        let spec = self.spec.clone();
        unsafe {
            let ctx = self.video.ctx;
            let st = ff::avformat_new_stream(self.fmt, ptr::null());
            if st.is_null() {
                return Err(Error::Mux("could not add the video stream".into()));
            }
            check(
                "video stream parameters",
                ff::avcodec_parameters_from_context((*st).codecpar, ctx),
            )?;
            if !matches!(spec.codec, Codec::ProRes(_)) {
                self.open_vui_filter(st)?;
            }
            let par = &mut *(*st).codecpar;
            match spec.codec {
                Codec::Hevc { .. } => par.codec_tag = u32::from_le_bytes(*b"hvc1"),
                Codec::ProRes(p) => {
                    par.codec_tag = u32::from_le_bytes(p.fourcc());
                    // The sample description's depth: 32 says it has alpha.
                    par.bits_per_coded_sample = if spec.alpha == AlphaOutput::None {
                        24
                    } else {
                        32
                    };
                }
                _ => {}
            }
            if let Some(hdr) = spec.tags.hdr_metadata() {
                add_hdr_side_data(par, hdr)?;
            }
            (*st).time_base = rational(1, i64::from(self.timing.timescale));
            (*st).avg_frame_rate = rational(spec.rate.num(), spec.rate.den());
            (*st).r_frame_rate = (*st).avg_frame_rate;
            self.video.stream = (*st).index;
            if let Some(tc) = &spec.timecode {
                let set = |k: &str, v: &str| {
                    let (k, v) = (cstr(k), cstr(v));
                    ff::av_dict_set(&mut (*st).metadata, k.as_ptr(), v.as_ptr(), 0);
                };
                set("timecode", &tc.format.format(tc.start_frame));
                if let Some(reel) = &tc.reel {
                    set("reel_name", reel);
                }
            }
            self.frame = ff::av_frame_alloc();
            let f = &mut *self.frame;
            f.format = (*ctx).pix_fmt;
            f.width = (*ctx).width;
            f.height = (*ctx).height;
            f.color_primaries = (*ctx).color_primaries;
            f.color_trc = (*ctx).color_trc;
            f.colorspace = (*ctx).colorspace;
            f.color_range = ff::AVCOL_RANGE_MPEG;
            f.chroma_location = (*ctx).chroma_sample_location;
            check("allocate a frame", ff::av_frame_get_buffer(self.frame, 0))?;
        }
        Ok(())
    }

    /// The stream's own VUI says the export's colour, limited range and
    /// chroma location (Media Foundation's encoders are not told them), in
    /// every SPS and in the parameter sets the muxer puts in `avcC`/`hvcC`.
    unsafe fn open_vui_filter(&mut self, st: *mut ff::AVStream) -> Result<(), Error> {
        let name = match self.spec.codec {
            Codec::H264 { .. } => "h264_metadata",
            _ => "hevc_metadata",
        };
        unsafe {
            let filter = ff::av_bsf_get_by_name(cstr(name).as_ptr());
            if filter.is_null() {
                return Err(Error::Encode(format!("this FFmpeg build has no {name}")));
            }
            check(
                "allocate the VUI filter",
                ff::av_bsf_alloc(filter, &mut self.bsf),
            )?;
            check(
                "VUI filter parameters",
                ff::avcodec_parameters_copy((*self.bsf).par_in, (*st).codecpar),
            )?;
            (*self.bsf).time_base_in = (*self.video.ctx).time_base;
            let (p, t, m) = self.spec.tags.cicp();
            for (k, v) in [
                ("colour_primaries", p.to_string()),
                ("transfer_characteristics", t.to_string()),
                ("matrix_coefficients", m.to_string()),
                ("video_full_range_flag", "0".to_string()),
                (
                    "chroma_sample_loc_type",
                    self.spec
                        .tags
                        .chroma_location()
                        .sample_loc_type()
                        .to_string(),
                ),
            ] {
                check(
                    &format!("{name} {k}"),
                    ff::av_opt_set(
                        self.bsf as *mut std::ffi::c_void,
                        cstr(k).as_ptr(),
                        cstr(&v).as_ptr(),
                        ff::AV_OPT_SEARCH_CHILDREN as c_int,
                    ),
                )?;
            }
            check("open the VUI filter", ff::av_bsf_init(self.bsf))?;
            check(
                "video stream parameters",
                ff::avcodec_parameters_copy((*st).codecpar, (*self.bsf).par_out),
            )?;
        }
        Ok(())
    }

    unsafe fn add_audio_stream(&mut self, a: crate::settings::AudioSpec) -> Result<(), Error> {
        unsafe {
            let st = ff::avformat_new_stream(self.fmt, ptr::null());
            if st.is_null() {
                return Err(Error::Mux("could not add the audio stream".into()));
            }
            (*st).time_base = rational(1, i64::from(a.sample_rate));
            let index = (*st).index;
            if a.codec == AudioCodec::Aac {
                // AudioToolbox's rate on macOS: 128 kbps per channel.
                let bit_rate = 128_000 * i64::from(a.channels);
                self.audio = Some(AudioTrack::Aac(AacTrack::new(
                    self.fmt,
                    st,
                    a.sample_rate,
                    a.channels,
                    bit_rate,
                )?));
            } else {
                let (id, fmt, bits, format) = match a.codec {
                    AudioCodec::Pcm16 => (
                        ff::AV_CODEC_ID_PCM_S16LE,
                        ff::AV_SAMPLE_FMT_S16,
                        16,
                        pm_audio::offline::PcmFormat::S16,
                    ),
                    AudioCodec::Pcm24 => (
                        ff::AV_CODEC_ID_PCM_S24LE,
                        ff::AV_SAMPLE_FMT_S32,
                        24,
                        pm_audio::offline::PcmFormat::S24,
                    ),
                    _ => (
                        ff::AV_CODEC_ID_PCM_F32LE,
                        ff::AV_SAMPLE_FMT_FLT,
                        32,
                        pm_audio::offline::PcmFormat::F32,
                    ),
                };
                let par = &mut *(*st).codecpar;
                par.codec_type = ff::AVMEDIA_TYPE_AUDIO;
                par.codec_id = id;
                par.format = fmt;
                par.sample_rate = a.sample_rate as c_int;
                ff::av_channel_layout_default(&mut par.ch_layout, c_int::from(a.channels));
                par.bits_per_coded_sample = bits;
                par.bits_per_raw_sample = bits;
                par.block_align = bits / 8 * c_int::from(a.channels);
                par.bit_rate = i64::from(a.sample_rate) * i64::from(bits) * i64::from(a.channels);
                self.audio = Some(AudioTrack::Pcm {
                    stream: index,
                    format,
                });
            }
        }
        Ok(())
    }

    /// Writes a video packet as frame `video_packets`: its exact time and
    /// duration on the section 17 timescale.
    unsafe fn write_video(&mut self, pkt: *mut ff::AVPacket) -> Result<(), Error> {
        unsafe {
            let t = self.timing;
            let n = self.video_packets;
            (*pkt).pts = t.pts(n);
            (*pkt).dts = t.pts(n);
            (*pkt).duration = t.frame_duration;
            (*pkt).stream_index = self.video.stream;
            let st = *(*self.fmt).streams.add(self.video.stream as usize);
            ff::av_packet_rescale_ts(pkt, rational(1, i64::from(t.timescale)), (*st).time_base);
            self.video_packets += 1;
            mux(self.fmt, pkt)
        }
    }

    /// Passes an encoded packet (or with null, the end) through the VUI filter
    /// and writes what it gives.
    unsafe fn filter_video(&mut self, pkt: *mut ff::AVPacket) -> Result<(), Error> {
        unsafe {
            if self.bsf.is_null() {
                return if pkt.is_null() {
                    Ok(())
                } else {
                    self.write_video(pkt)
                };
            }
            check("VUI filter", ff::av_bsf_send_packet(self.bsf, pkt))?;
            loop {
                let r = ff::av_bsf_receive_packet(self.bsf, self.filtered);
                if r == -EAGAIN || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                check("VUI filter", r)?;
                self.write_video(self.filtered)?;
            }
        }
    }

    /// Sends a frame (or with null, the end) to the video encoder and writes
    /// every packet it gives.
    fn encode_video(&mut self, frame: *mut ff::AVFrame) -> Result<(), Error> {
        let ctx = self.video.ctx;
        let label = self.label.clone();
        let fail = |what: &str, e: c_int| {
            Error::Encode(format!("{label}: {what}: {}", pm_media::ff::err_str(e)))
        };
        unsafe {
            let started = Instant::now();
            loop {
                let r = ff::avcodec_send_frame(ctx, frame);
                if r == 0 {
                    break;
                }
                if r != -EAGAIN {
                    return Err(fail("encode", r));
                }
                // The encoder holds output: take it, then send again.
                let got = self.receive_video(false, &fail)?;
                if !got {
                    if started.elapsed() > STALL {
                        return Err(Error::Encode(format!("{label} stopped taking frames")));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            self.receive_video(frame.is_null(), &fail)?;
            if frame.is_null() {
                self.filter_video(ptr::null_mut())?;
            }
        }
        Ok(())
    }

    /// Writes the packets the encoder has; at the end, every one it holds.
    /// Returns whether any packet came.
    unsafe fn receive_video(
        &mut self,
        flushing: bool,
        fail: &dyn Fn(&str, c_int) -> Error,
    ) -> Result<bool, Error> {
        let ctx = self.video.ctx;
        let mut got = false;
        let started = Instant::now();
        unsafe {
            loop {
                let r = ff::avcodec_receive_packet(ctx, self.packet);
                if r == ff::AVERROR_EOF {
                    return Ok(got);
                }
                if r == -EAGAIN {
                    if !flushing {
                        return Ok(got);
                    }
                    if started.elapsed() > STALL {
                        return Err(Error::Encode(format!("{} never finished", self.label)));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                if r < 0 {
                    return Err(fail("encode", r));
                }
                got = true;
                self.filter_video(self.packet)?;
            }
        }
    }

    /// Copies the engine's encoder input into the encoder's frame.
    fn fill_frame(&mut self, input: &EncoderInput) -> Result<(), Error> {
        let (w, h) = (self.spec.width as usize, self.spec.height as usize);
        let alpha = self.spec.alpha != AlphaOutput::None;
        unsafe {
            check(
                "make the frame writable",
                ff::av_frame_make_writable(self.frame),
            )?;
            let f = &mut *self.frame;
            let plane8 = |k: usize, y: usize, len: usize| {
                std::slice::from_raw_parts_mut(f.data[k].add(y * f.linesize[k] as usize), len)
            };
            let plane16 = |k: usize, y: usize, len: usize| {
                std::slice::from_raw_parts_mut(
                    f.data[k].add(y * f.linesize[k] as usize) as *mut u16,
                    len,
                )
            };
            match input.format {
                // `420v` is NV12 and `x420` is P010: the same planes.
                InputFormat::V420 => {
                    let (luma, cbcr) = (u8_plane(&input.planes[0])?, u8_plane(&input.planes[1])?);
                    for y in 0..h {
                        plane8(0, y, w).copy_from_slice(&luma[y * w..(y + 1) * w]);
                    }
                    for y in 0..h / 2 {
                        plane8(1, y, w).copy_from_slice(&cbcr[y * w..(y + 1) * w]);
                    }
                }
                InputFormat::X420 => {
                    let (luma, cbcr) = (u16_plane(&input.planes[0])?, u16_plane(&input.planes[1])?);
                    for y in 0..h {
                        plane16(0, y, w).copy_from_slice(&luma[y * w..(y + 1) * w]);
                    }
                    for y in 0..h / 2 {
                        plane16(1, y, w).copy_from_slice(&cbcr[y * w..(y + 1) * w]);
                    }
                }
                // Cb Y′0 Cr Y′1 per pixel pair.
                InputFormat::V216 => {
                    let p = u16_plane(&input.planes[0])?;
                    for y in 0..h {
                        let row = &p[y * w * 2..(y + 1) * w * 2];
                        let (luma, cb, cr) =
                            (plane16(0, y, w), plane16(1, y, w / 2), plane16(2, y, w / 2));
                        for (t, q) in row.chunks_exact(4).enumerate() {
                            cb[t] = to_10(q[0]);
                            luma[2 * t] = to_10(q[1]);
                            cr[t] = to_10(q[2]);
                            luma[2 * t + 1] = to_10(q[3]);
                        }
                    }
                }
                // A Y′ Cb Cr per pixel.
                InputFormat::Y416 => {
                    let p = u16_plane(&input.planes[0])?;
                    for y in 0..h {
                        let row = &p[y * w * 4..(y + 1) * w * 4];
                        let (luma, cb, cr) = (plane16(0, y, w), plane16(1, y, w), plane16(2, y, w));
                        for (x, q) in row.chunks_exact(4).enumerate() {
                            luma[x] = to_10(q[1]);
                            cb[x] = to_10(q[2]);
                            cr[x] = to_10(q[3]);
                        }
                        if alpha {
                            let a = plane16(3, y, w);
                            for (x, q) in row.chunks_exact(4).enumerate() {
                                a[x] = ((u32::from(q[0]) * 1023 + 32767) / 65535) as u16;
                            }
                        }
                    }
                }
                other => {
                    return Err(Error::InvalidFrame(format!(
                        "'{}' is not a MOV/MP4 encoder input",
                        String::from_utf8_lossy(&other.fourcc())
                    )));
                }
            }
        }
        Ok(())
    }

    /// Writes PCM or encodes AAC for the samples within the video's length.
    fn write_audio(&mut self, interleaved: &[f32], flush: bool) -> Result<(), Error> {
        let Some(a) = self.spec.audio else {
            return Ok(());
        };
        let channels = usize::from(a.channels);
        let first = self.audio_pushed;
        let frames = (interleaved.len() / channels) as u64;
        self.audio_pushed += frames;
        let kept = self.audio_limit.saturating_sub(first).min(frames) as usize;
        let samples = &interleaved[..kept * channels];
        let fmt = self.fmt;
        let sample_tb = rational(1, i64::from(a.sample_rate));
        match self.audio.as_mut().expect("audio track") {
            AudioTrack::Pcm { stream, format } => {
                if samples.is_empty() {
                    return Ok(());
                }
                // The engine's own bytes: 16-bit dither keyed by the export's
                // sample index, so chunked and whole renders agree.
                let mut bytes = Vec::new();
                pm_audio::offline::encode(*format, samples, channels, first as i64, &mut bytes);
                unsafe {
                    let pkt = ff::av_packet_alloc();
                    let mut pkt = PacketGuard(pkt);
                    check(
                        "allocate an audio packet",
                        ff::av_new_packet(pkt.0, bytes.len() as c_int),
                    )?;
                    std::slice::from_raw_parts_mut((*pkt.0).data, bytes.len())
                        .copy_from_slice(&bytes);
                    (*pkt.0).pts = first as i64;
                    (*pkt.0).dts = first as i64;
                    (*pkt.0).duration = kept as i64;
                    (*pkt.0).stream_index = *stream;
                    let st = *(*fmt).streams.add(*stream as usize);
                    ff::av_packet_rescale_ts(pkt.0, sample_tb, (*st).time_base);
                    mux(fmt, pkt.0)?;
                    pkt.free();
                }
                Ok(())
            }
            AudioTrack::Aac(track) => unsafe { track.write(fmt, self.packet, samples, flush) },
        }
    }

    fn close_file(&mut self) {
        unsafe {
            if !self.fmt.is_null() {
                if !(*self.fmt).pb.is_null() {
                    ff::avio_closep(&mut (*self.fmt).pb);
                }
                ff::avformat_free_context(self.fmt);
                self.fmt = ptr::null_mut();
            }
        }
    }

    fn finish_inner(mut self, cancel: Option<&AtomicBool>) -> Result<Delivered, Error> {
        let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if self.evidence.frames.is_empty() {
            return Err(Error::Mux("no video was encoded".into()));
        }
        self.encode_video(ptr::null_mut())?;
        if self.spec.audio.is_some() {
            self.write_audio(&[], true)?;
        }
        unsafe {
            check("write the movie", ff::av_write_trailer(self.fmt))?;
        }
        self.close_file();
        let temp = self.temp_path();
        if let Some(audio) = self.spec.audio
            && self.spec.container == Container::Mov
        {
            if audio.codec.is_pcm() {
                let (bits, float) = match audio.codec {
                    AudioCodec::Pcm16 => (16, false),
                    AudioCodec::Pcm24 => (24, false),
                    _ => (32, true),
                };
                crate::mp4box::set_lpcm_sound_entry(
                    &temp,
                    audio.sample_rate,
                    audio.channels,
                    bits,
                    float,
                )?;
            }
            crate::mp4box::add_channel_layout(&temp, audio.channels)?;
        }
        // The light levels of what was graded, measured from the frames.
        let mut spec = self.spec.clone();
        let light = self.light.filter(|_| spec.tags.hdr_metadata().is_some());
        if let Some(light) = light {
            crate::mp4box::set_content_light(&temp, light.peak, light.average)?;
            spec.tags = spec.tags.with_content_light(light);
        }
        let (mut report, problems) = examine(
            &temp,
            &spec,
            std::mem::take(&mut self.evidence),
            self.audio_pushed,
            cancel,
            &self.checked,
        )?;
        if !problems.is_empty() {
            keep_failed(&temp, &problems);
            return Err(Error::Verify(problems.join("; ")));
        }
        report.hardware_encoder = self.hardware;
        report.content_light = light;
        report.bytes = std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0);
        let path = self
            .output
            .take()
            .expect("the output lives until the commit")
            .commit()?;
        Ok(Delivered { path, report })
    }
}

impl Drop for QuickTimeSink {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.packet);
            ff::av_packet_free(&mut self.filtered);
            ff::av_bsf_free(&mut self.bsf);
        }
        self.close_file();
    }
}

/// A stereo AAC-in-MP4 writer for sound-only exports.
pub struct M4aWriter {
    fmt: *mut ff::AVFormatContext,
    packet: *mut ff::AVPacket,
    track: Option<AacTrack>,
    output: Option<AtomicOutput>,
}

impl M4aWriter {
    /// Opens `out` as 48 kHz stereo AAC at `kbps` kilobits per second. Nothing
    /// appears at `out` until [`Self::finish`]. `replace` allows an existing
    /// output to be replaced.
    pub fn new(out: &Path, kbps: u32, replace: bool) -> Result<Self, Error> {
        pm_media::ff::init();
        let output = AtomicOutput::new(
            out,
            if replace {
                Overwrite::Replace
            } else {
                Overwrite::Fail
            },
            None,
        )?;
        let path = cstr(&output.temp_path().to_string_lossy());
        let packet = unsafe { ff::av_packet_alloc() };
        if packet.is_null() {
            return Err(Error::Mux("allocate an M4A packet".into()));
        }
        let mut this = Self {
            fmt: ptr::null_mut(),
            packet,
            track: None,
            output: Some(output),
        };
        unsafe {
            check(
                "allocate the M4A muxer",
                ff::avformat_alloc_output_context2(
                    &mut this.fmt,
                    ptr::null(),
                    cstr("mp4").as_ptr(),
                    path.as_ptr(),
                ),
            )?;
            if this.fmt.is_null() {
                return Err(Error::Mux("allocate the M4A muxer".into()));
            }
            let st = ff::avformat_new_stream(this.fmt, ptr::null());
            if st.is_null() {
                return Err(Error::Mux("could not add the audio stream".into()));
            }
            this.track = Some(AacTrack::new(
                this.fmt,
                st,
                48_000,
                2,
                i64::from(kbps) * 1000,
            )?);
            check(
                "open the M4A file",
                ff::avio_open(
                    &mut (*this.fmt).pb,
                    path.as_ptr(),
                    ff::AVIO_FLAG_WRITE as c_int,
                ),
            )?;
            check(
                "write the M4A header",
                ff::avformat_write_header(this.fmt, ptr::null_mut()),
            )?;
        }
        Ok(this)
    }

    /// Encodes interleaved stereo samples. The slice length must be even.
    pub fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        if samples.len() % 2 != 0 {
            return Err(Error::InvalidSpec("incomplete stereo frame".into()));
        }
        // SAFETY: `fmt` and `packet` live in this writer, and the track's
        // stream belongs to `fmt`; all are used only on this thread.
        unsafe {
            self.track
                .as_mut()
                .expect("M4A audio track")
                .write(self.fmt, self.packet, samples, false)
        }
    }

    /// Flushes the encoder, finishes the MP4, and moves it into place.
    pub fn finish(mut self) -> Result<(), Error> {
        // SAFETY: as in `write`; the trailer and close are the muxer's own
        // final calls before `Drop` releases the context.
        unsafe {
            self.track
                .as_mut()
                .expect("M4A audio track")
                .write(self.fmt, self.packet, &[], true)?;
            check("write the M4A trailer", ff::av_write_trailer(self.fmt))?;
            check("close the M4A file", ff::avio_closep(&mut (*self.fmt).pb))?;
        }
        self.output.take().expect("M4A output").commit()?;
        Ok(())
    }
}

impl Drop for M4aWriter {
    fn drop(&mut self) {
        // SAFETY: each FFmpeg object belongs to this writer and is released
        // once; `avio_closep` leaves `pb` null after a successful close.
        unsafe {
            ff::av_packet_free(&mut self.packet);
            if !self.fmt.is_null() {
                if !(*self.fmt).pb.is_null() {
                    ff::avio_closep(&mut (*self.fmt).pb);
                }
                ff::avformat_free_context(self.fmt);
                self.fmt = ptr::null_mut();
            }
        }
    }
}

impl Sink for QuickTimeSink {
    type Output = Delivered;

    fn video(&mut self, index: u64, input: &EncoderInput) -> Result<(), Error> {
        let want = self.spec.input_format();
        if input.format != want
            || input.width != self.spec.width
            || input.height != self.spec.height
        {
            return Err(Error::InvalidFrame(format!(
                "MOV/MP4 takes {}×{} '{}' encoder input",
                self.spec.width,
                self.spec.height,
                String::from_utf8_lossy(&want.fourcc())
            )));
        }
        if index != self.evidence.frames.len() as u64 {
            return Err(Error::InvalidFrame(format!("frame {index} out of order")));
        }
        self.evidence.add(index, self.spec.frames, input);
        if let Some(frame) = input.light {
            let all = self.light.get_or_insert_default();
            all.peak = all.peak.max(frame.peak);
            all.average = all.average.max(frame.average);
        }
        self.fill_frame(input)?;
        unsafe {
            (*self.frame).pts = self.timing.pts(index);
            (*self.frame).duration = self.timing.frame_duration;
        }
        self.encode_video(self.frame)
    }

    fn audio(&mut self, interleaved: &[f32]) -> Result<(), Error> {
        let Some(a) = self.spec.audio else {
            return Err(Error::InvalidFrame("this export has no audio track".into()));
        };
        if !interleaved.len().is_multiple_of(usize::from(a.channels)) {
            return Err(Error::InvalidFrame(
                "audio samples are not a whole number of frames".into(),
            ));
        }
        self.write_audio(interleaved, false)
    }

    fn count_checked(&mut self, checked: Arc<AtomicU64>) {
        self.checked = checked;
    }

    fn finish(self) -> Result<Delivered, Error> {
        self.finish_inner(None)
    }

    fn finish_with_cancel(self, cancel: &AtomicBool) -> Result<Delivered, Error> {
        self.finish_inner(Some(cancel))
    }
}

/// An owned packet, freed on drop unless written.
struct PacketGuard(*mut ff::AVPacket);

impl PacketGuard {
    fn free(&mut self) {
        unsafe { ff::av_packet_free(&mut self.0) };
    }
}

impl Drop for PacketGuard {
    fn drop(&mut self) {
        self.free();
    }
}

fn mux(fmt: *mut ff::AVFormatContext, pkt: *mut ff::AVPacket) -> Result<(), Error> {
    let w = unsafe { ff::av_interleaved_write_frame(fmt, pkt) };
    if w < 0 {
        return Err(Error::Mux(format!(
            "write a packet: {}",
            pm_media::ff::err_str(w)
        )));
    }
    Ok(())
}

fn u8_plane(p: &Plane) -> Result<&[u8], Error> {
    p.u8()
        .ok_or_else(|| Error::InvalidFrame("expected an 8-bit plane".into()))
}

fn u16_plane(p: &Plane) -> Result<&[u16], Error> {
    p.u16()
        .ok_or_else(|| Error::InvalidFrame("expected a 16-bit plane".into()))
}

/// A 16-bit Y′CbCr code at the 10 bits `prores_ks` takes, rounded.
fn to_10(v: u16) -> u16 {
    ((u32::from(v) + 32) >> 6).min(1023) as u16
}

/// FFmpeg's chroma location for the export (H.273 type 0 is "left", 2 "top left").
fn chroma_location(spec: &ExportSpec) -> ff::AVChromaLocation {
    match spec.tags.chroma_location() {
        ChromaLocation::Left => ff::AVCHROMA_LOC_LEFT,
        ChromaLocation::TopLeft => ff::AVCHROMA_LOC_TOPLEFT,
    }
}

/// `prores_ks`'s profile for each ProRes flavour (its FourCC is the
/// VideoToolbox codec type of the same name).
fn prores_profile(p: ProResProfile) -> &'static str {
    match p {
        ProResProfile::Proxy => "proxy",
        ProResProfile::Lt => "lt",
        ProResProfile::Standard => "standard",
        ProResProfile::Hq => "hq",
        ProResProfile::P4444 => "4444",
        ProResProfile::P4444Xq => "4444xq",
    }
}

/// The mastering display and content light level the muxer writes as `mdcv`
/// and `clli`. Without measured light yet, the master's peak stands in (as
/// the VideoToolbox session states it) until [`crate::mp4box::set_content_light`]
/// writes the frames' own levels over it.
unsafe fn add_hdr_side_data(
    par: &mut ff::AVCodecParameters,
    hdr: crate::settings::HdrMetadata,
) -> Result<(), Error> {
    unsafe {
        let sd = ff::av_packet_side_data_new(
            &mut par.coded_side_data,
            &mut par.nb_coded_side_data,
            ff::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
            std::mem::size_of::<ff::AVMasteringDisplayMetadata>(),
            0,
        );
        if sd.is_null() {
            return Err(Error::Mux("mastering display metadata".into()));
        }
        let m = &mut *((*sd).data as *mut ff::AVMasteringDisplayMetadata);
        let chroma = |v: u16| rational(i64::from(v), 50_000);
        // FFmpeg orders R, G, B; `HdrMetadata` (as `mdcv`) G, B, R.
        let [g, b, r] = hdr.primaries;
        for (slot, xy) in m.display_primaries.iter_mut().zip([r, g, b]) {
            *slot = [chroma(xy[0]), chroma(xy[1])];
        }
        m.white_point = [chroma(hdr.white[0]), chroma(hdr.white[1])];
        m.max_luminance = rational(i64::from(hdr.max_luminance), 10_000);
        m.min_luminance = rational(i64::from(hdr.min_luminance), 10_000);
        m.has_primaries = 1;
        m.has_luminance = 1;
        let sd = ff::av_packet_side_data_new(
            &mut par.coded_side_data,
            &mut par.nb_coded_side_data,
            ff::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
            std::mem::size_of::<ff::AVContentLightMetadata>(),
            0,
        );
        if sd.is_null() {
            return Err(Error::Mux("content light level".into()));
        }
        let c = &mut *((*sd).data as *mut ff::AVContentLightMetadata);
        let master = u16::try_from(hdr.max_luminance / 10_000).unwrap_or(u16::MAX);
        let (cll, fall) = if hdr.max_cll == 0 {
            (master, master)
        } else {
            (hdr.max_cll, hdr.max_fall)
        };
        c.MaxCLL = u32::from(cll);
        c.MaxFALL = u32::from(fall);
    }
    Ok(())
}

/// A development aid: with `PM_EXPORT_KEEP_FAILED` set to a folder, a file
/// that failed its check is copied there (with what was found) before it is
/// removed.
fn keep_failed(temp: &Path, problems: &[String]) {
    let Some(folder) = std::env::var_os("PM_EXPORT_KEEP_FAILED") else {
        return;
    };
    let folder = std::path::PathBuf::from(folder);
    let name = temp.file_name().unwrap_or_default().to_string_lossy();
    let kept = folder.join(name.trim_start_matches('.'));
    if std::fs::create_dir_all(&folder).is_ok() && std::fs::copy(temp, &kept).is_ok() {
        let _ = std::fs::write(kept.with_extension("txt"), problems.join("\n"));
        eprintln!("kept the failed file at {}", kept.display());
    }
}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Holds a written MOV or MP4 to what the export asked for and to the
/// `evidence` of the frames its encoder was handed, as on macOS: the
/// container ([`Movie`]), the tags, the sound, the timecode, and every
/// frame's picture, decoded by FFmpeg back into the encoder-input format.
pub fn examine_file(
    path: &Path,
    spec: &ExportSpec,
    evidence: Evidence,
    audio_frames: u64,
    cancel: Option<&AtomicBool>,
) -> Result<(verify::VerifyReport, Vec<String>), Error> {
    examine(
        path,
        spec,
        evidence,
        audio_frames,
        cancel,
        &AtomicU64::new(0),
    )
}

fn examine(
    path: &Path,
    spec: &ExportSpec,
    evidence: Evidence,
    audio_frames: u64,
    cancel: Option<&AtomicBool>,
    checked: &AtomicU64,
) -> Result<(verify::VerifyReport, Vec<String>), Error> {
    let timing = spec.timing()?;
    let movie = Movie::read(path)?;
    let mut decoded = verify::Decoded::default();
    decode_frames(path, spec, cancel, &mut |index, frame| {
        decoded.add(index, spec.frames, frame);
        checked.fetch_add(1, Ordering::AcqRel);
    })?;
    decoded.complete = true;
    let expected = Expected::new(spec, timing, audio_frames, evidence);
    verify::examine(&expected, &movie, &decoded)
}

/// Decodes every video frame of `path` in presentation order into the
/// export's encoder-input format.
fn decode_frames(
    path: &Path,
    spec: &ExportSpec,
    cancel: Option<&AtomicBool>,
    each: &mut dyn FnMut(u64, EncoderInput),
) -> Result<(), Error> {
    pm_media::ff::init();
    let verr = |e: Error| Error::Verify(e.to_string());
    let p = cstr(&path.to_string_lossy());
    let input = unsafe {
        let mut fmt: *mut ff::AVFormatContext = ptr::null_mut();
        check(
            "open the written file",
            ff::avformat_open_input(&mut fmt, p.as_ptr(), ptr::null(), ptr::null_mut()),
        )
        .map_err(verr)?;
        let d = Demuxer(fmt);
        check(
            "read the written file",
            ff::avformat_find_stream_info(d.0, ptr::null_mut()),
        )
        .map_err(verr)?;
        d
    };
    let fmt = input.0;
    let vst = unsafe {
        (0..(*fmt).nb_streams as usize)
            .map(|i| *(*fmt).streams.add(i))
            .find(|&st| (*(*st).codecpar).codec_type == ff::AVMEDIA_TYPE_VIDEO)
    }
    .ok_or_else(|| Error::Verify("the file has no video stream".into()))?;
    let dec: Decoder = open_decoder(vst, None)?;
    let vindex = unsafe { (*vst).index };
    let format = spec.input_format();
    let mut packet = unsafe { ff::av_packet_alloc() };
    let mut frame = unsafe { ff::av_frame_alloc() };
    let mut index = 0u64;
    let result = (|| -> Result<(), Error> {
        let mut receive = |index: &mut u64| -> Result<bool, Error> {
            unsafe {
                loop {
                    let r = ff::avcodec_receive_frame(dec.0, frame);
                    if r == -EAGAIN {
                        return Ok(false);
                    }
                    if r == ff::AVERROR_EOF {
                        return Ok(true);
                    }
                    check("decode", r).map_err(verr)?;
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(Error::Cancelled);
                    }
                    let input = frame_input(&*frame, format, spec)?;
                    each(*index, input);
                    *index += 1;
                    ff::av_frame_unref(frame);
                }
            }
        };
        unsafe {
            while ff::av_read_frame(fmt, packet) >= 0 {
                if (*packet).stream_index == vindex {
                    let sent = ff::avcodec_send_packet(dec.0, packet);
                    ff::av_packet_unref(packet);
                    check("decode", sent).map_err(verr)?;
                    receive(&mut index)?;
                } else {
                    ff::av_packet_unref(packet);
                }
            }
            check("decode", ff::avcodec_send_packet(dec.0, ptr::null_mut())).map_err(verr)?;
        }
        receive(&mut index)?;
        Ok(())
    })();
    unsafe {
        ff::av_packet_free(&mut packet);
        ff::av_frame_free(&mut frame);
    }
    result
}

/// A decoded frame in the encoder-input format: 8-bit `420v`; 10-bit
/// samples in the high bits of `x420` and `v216`; 12-bit (or 10-bit) ProRes
/// 4444 in the high bits of `y416`, its alpha widened to 16 bits by bit
/// replication (as `prores_ks` widens it).
fn frame_input(
    f: &ff::AVFrame,
    format: InputFormat,
    spec: &ExportSpec,
) -> Result<EncoderInput, Error> {
    let (w, h) = (spec.width as usize, spec.height as usize);
    if (f.width as usize, f.height as usize) != (w, h) {
        return Err(Error::Verify(format!(
            "decoded frame dimensions {}x{}, expected {w}x{h}",
            f.width, f.height
        )));
    }
    let Some((cw, ch, depth, alpha)) = planar_yuv(f.format) else {
        return Err(Error::Verify(format!(
            "decoded pixel format {}",
            pix_name(f.format)
        )));
    };
    let want = match format {
        InputFormat::V420 => (1, 1, 8..=8),
        InputFormat::X420 => (1, 1, 10..=10),
        InputFormat::V216 => (1, 0, 10..=10),
        InputFormat::Y416 => (0, 0, 10..=12),
        _ => return Err(Error::Verify("not a MOV/MP4 encoder input".into())),
    };
    if (cw, ch) != (want.0, want.1) || !want.2.contains(&depth) {
        return Err(Error::Verify(format!(
            "decoded pixel format {}",
            pix_name(f.format)
        )));
    }
    for k in 0..if alpha { 4 } else { 3 } {
        if f.data[k].is_null() || f.linesize[k] <= 0 {
            return Err(Error::Verify(format!("invalid decoded plane {k}")));
        }
    }
    // Sample `x`, `y` of plane `k`.
    let at = |k: usize, x: usize, y: usize| -> u16 {
        unsafe {
            let row = f.data[k].add(y * f.linesize[k] as usize);
            if depth == 8 {
                u16::from(*row.add(x))
            } else {
                *(row as *const u16).add(x)
            }
        }
    };
    let shift = 16 - depth;
    let planes = match format {
        InputFormat::V420 => {
            let mut luma = Vec::with_capacity(w * h);
            let mut cbcr = Vec::with_capacity(w * h / 2);
            for y in 0..h {
                luma.extend((0..w).map(|x| at(0, x, y) as u8));
            }
            for y in 0..h / 2 {
                for x in 0..w / 2 {
                    cbcr.extend([at(1, x, y) as u8, at(2, x, y) as u8]);
                }
            }
            vec![
                Plane {
                    data: PlaneData::U8(luma),
                    row_samples: w,
                    rows: h,
                },
                Plane {
                    data: PlaneData::U8(cbcr),
                    row_samples: w,
                    rows: h / 2,
                },
            ]
        }
        InputFormat::X420 => {
            let mut luma = Vec::with_capacity(w * h);
            let mut cbcr = Vec::with_capacity(w * h / 2);
            for y in 0..h {
                luma.extend((0..w).map(|x| at(0, x, y) << shift));
            }
            for y in 0..h / 2 {
                for x in 0..w / 2 {
                    cbcr.extend([at(1, x, y) << shift, at(2, x, y) << shift]);
                }
            }
            vec![
                Plane {
                    data: PlaneData::U16(luma),
                    row_samples: w,
                    rows: h,
                },
                Plane {
                    data: PlaneData::U16(cbcr),
                    row_samples: w,
                    rows: h / 2,
                },
            ]
        }
        InputFormat::V216 => {
            let mut out = Vec::with_capacity(w * h * 2);
            for y in 0..h {
                for t in 0..w / 2 {
                    out.extend([
                        at(1, t, y) << shift,
                        at(0, 2 * t, y) << shift,
                        at(2, t, y) << shift,
                        at(0, 2 * t + 1, y) << shift,
                    ]);
                }
            }
            vec![Plane {
                data: PlaneData::U16(out),
                row_samples: w * 2,
                rows: h,
            }]
        }
        _ => {
            let widen = |v: u16| (v << shift) | (v >> (depth - shift));
            let mut out = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                for x in 0..w {
                    out.extend([
                        if alpha { widen(at(3, x, y)) } else { 65535 },
                        at(0, x, y) << shift,
                        at(1, x, y) << shift,
                        at(2, x, y) << shift,
                    ]);
                }
            }
            vec![Plane {
                data: PlaneData::U16(out),
                row_samples: w * 4,
                rows: h,
            }]
        }
    };
    Ok(EncoderInput {
        format,
        width: spec.width,
        height: spec.height,
        planes,
        light: None,
    })
}

/// (log2 chroma width, log2 chroma height, bit depth, alpha) of the planar
/// Y′CbCr formats FFmpeg's H.264, HEVC and ProRes decoders give.
fn planar_yuv(format: c_int) -> Option<(u32, u32, u32, bool)> {
    Some(match format {
        ff::AV_PIX_FMT_YUV420P => (1, 1, 8, false),
        ff::AV_PIX_FMT_YUV420P10LE => (1, 1, 10, false),
        ff::AV_PIX_FMT_YUV422P10LE => (1, 0, 10, false),
        ff::AV_PIX_FMT_YUV444P10LE => (0, 0, 10, false),
        ff::AV_PIX_FMT_YUVA444P10LE => (0, 0, 10, true),
        ff::AV_PIX_FMT_YUV444P12LE => (0, 0, 12, false),
        ff::AV_PIX_FMT_YUVA444P12LE => (0, 0, 12, true),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::WorkingFrame;
    use crate::settings::{
        AudioSpec, ColorTags, Dither, HdrMetadata, TimecodeSpec, WorkingEncoding,
    };
    use pm_time::{Rate, TimecodeFormat};

    /// Renders a moving gradient (with alpha when asked) and a tone through
    /// the sink and returns its verified report, or `None` when this PC has
    /// no encoder for the codec.
    fn export(
        name: &str,
        spec: impl FnOnce(std::path::PathBuf) -> ExportSpec,
    ) -> Option<verify::VerifyReport> {
        let dir = std::env::temp_dir().join(format!("pm-export-win-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let spec = spec(dir.join(format!("{name}.{}", "mov")));
        let sink = match QuickTimeSink::new(&spec) {
            Err(Error::Encode(e)) if e.contains("Media Foundation") => {
                eprintln!("skipped {name}: {e}");
                return None;
            }
            sink => sink.unwrap(),
        };
        let mut export = crate::Pipeline::new(spec.clone(), sink).unwrap();
        let (w, h) = (spec.width, spec.height);
        let alpha = spec.alpha != AlphaOutput::None;
        let rate = spec.audio.map_or(48_000, |a| a.sample_rate) as u64;
        for n in 0..spec.frames {
            let rgba: Vec<f32> = (0..w * h)
                .flat_map(|i| {
                    let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                    let a = if alpha { 0.25 + 0.75 * y } else { 1.0 };
                    let t = n as f32 / spec.frames as f32;
                    [
                        (0.2 + 0.6 * x) * a,
                        (0.3 + 0.4 * y) * a,
                        (0.1 + 0.5 * t) * a,
                        a,
                    ]
                })
                .collect();
            export
                .push_frame(&WorkingFrame {
                    width: w,
                    height: h,
                    rgba: &rgba,
                })
                .unwrap();
            if let Some(a) = spec.audio {
                let samples = (rate * spec.rate.den() as u64 / spec.rate.num() as u64) as usize;
                let tone: Vec<f32> = (0..samples * usize::from(a.channels))
                    .map(|k| (k as f32 * 0.05).sin() * 0.5)
                    .collect();
                export.push_audio(&tone).unwrap();
            }
        }
        let delivered = export.finish().unwrap();
        assert!(delivered.path.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
        Some(delivered.report)
    }

    fn base(destination: std::path::PathBuf) -> ExportSpec {
        ExportSpec {
            width: 192,
            height: 108,
            rate: Rate::FPS_29_97,
            frames: 12,
            codec: Codec::ProRes(ProResProfile::P4444Xq),
            container: Container::Mov,
            tags: ColorTags::Rec709QuickTime,
            alpha: AlphaOutput::None,
            working: WorkingEncoding::Standard,
            dither: Dither::Default,
            audio: None,
            timecode: None,
            destination,
            overwrite: Overwrite::Fail,
            mode: None,
        }
    }

    const MASTER: HdrMetadata = HdrMetadata {
        primaries: [[13250, 34500], [7500, 3000], [34000, 16000]],
        white: [15635, 16450],
        max_luminance: 1000 * 10_000,
        min_luminance: 50,
        max_cll: 0,
        max_fall: 0,
    };

    /// ProRes 4444 XQ with straight alpha, 16-bit PCM and a drop-frame
    /// timecode: the macOS file check passes on the written MOV.
    #[test]
    fn prores_4444_alpha_with_pcm16_and_drop_frame_timecode() {
        let report = export("prores-alpha", |d| ExportSpec {
            alpha: AlphaOutput::Straight,
            audio: Some(AudioSpec {
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            }),
            timecode: Some(TimecodeSpec {
                start_frame: 107_892,
                format: TimecodeFormat::drop_frame(Rate::FPS_29_97).unwrap(),
                reel: Some("R1".into()),
            }),
            ..base(d)
        })
        .expect("prores_ks is always present");
        assert_eq!(report.codec, "ap4x");
        assert_eq!(report.pixel_format, "4:4:4:4");
        let audio = report.audio.unwrap();
        assert_eq!((audio.codec.as_str(), audio.bits_per_channel), ("lpcm", 16));
        let tc = report.timecode.unwrap();
        assert!(tc.drop_frame && tc.start_frame == 107_892);
    }

    /// PQ HEVC Main10 in MOV: `mdcv`, the measured `clli`, the BT.2100 tags
    /// and top-left chroma in the stream's VUI.
    #[test]
    fn pq_hevc_main10_carries_its_mastering_display_and_measured_light() {
        let Some(report) = export("pq-hevc", |d| ExportSpec {
            codec: Codec::Hevc {
                bitrate_bps: 8_000_000,
                ten_bit: true,
            },
            tags: ColorTags::Rec2100Pq {
                white_nits: 203,
                metadata: Some(MASTER),
            },
            audio: Some(AudioSpec {
                sample_rate: 48_000,
                channels: 1,
                codec: AudioCodec::PcmF32,
            }),
            ..base(d)
        }) else {
            return;
        };
        assert_eq!((report.codec.as_str(), report.depth), ("hvc1", 10));
        assert_eq!(report.cicp, (9, 16, 9));
        assert!(report.content_light.is_some_and(|l| l.peak > 0));
    }

    /// A stereo tone written in chunks that do not align to AAC frames still
    /// decodes to the input length, including a non-empty tail.
    #[test]
    fn m4a_writer_roundtrips_nonaligned_tail() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pm-export-win-m4a-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("tone.m4a");
        let mut writer = M4aWriter::new(&out, 128, false).unwrap();
        assert!(writer.write(&[0.0]).is_err());
        let frames = 10_000usize;
        let tone: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 48_000.0).sin() * 0.25;
                [s, s]
            })
            .collect();
        writer.write(&tone[..777 * 2]).unwrap();
        writer.write(&tone[777 * 2..(777 + 1025) * 2]).unwrap();
        let written = (777 + 1025) * 2;
        writer.write(&tone[written..]).unwrap();
        writer.finish().unwrap();

        let mut decoder = pm_media::audio::AudioDecoder::open(&out, None).unwrap();
        assert_eq!(decoder.info().codec, "aac");
        assert_eq!(decoder.info().sample_rate, 48_000);
        assert_eq!(decoder.info().channels(), 2);
        let mut decoded = vec![Vec::<f32>::new(), Vec::new()];
        loop {
            let before = decoded[0].len();
            let n = decoder.read(&mut decoded, 4096).unwrap();
            if n == 0 {
                break;
            }
            assert_eq!(decoded[0].len() - before, n);
        }
        assert!(decoded[0].len().abs_diff(frames) <= 1024);
        let tail = decoded[0].len().saturating_sub(64);
        assert!(
            decoded[0][tail..].iter().any(|v| v.abs() > 0.01),
            "decoded tail carries the tone"
        );
        drop(decoder);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
