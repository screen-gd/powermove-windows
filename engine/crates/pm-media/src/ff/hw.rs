//! D3D11VA hardware decoding through FFmpeg's hwaccel (Windows), the
//! counterpart of VideoToolbox for H.264, HEVC, VP9 and AV1.
//!
//! One D3D11 device serves the whole process: [`device`] creates it on first
//! use and every hardware decoder takes a reference to it. FFmpeg's D3D11VA
//! device context serializes use of the immediate context with its own lock,
//! so decoders on different threads share it safely.
//!
//! [`supports`] asks the GPU's video decoder for the stream's profile, size
//! and output surface format before a decoder opens, so a stream the GPU
//! cannot decode goes straight to the software backend. Decoded NV12 or P010
//! surfaces are copied on the GPU into staging textures and read a couple of
//! frames later ([`Download`]) straight into a pool frame in the planar
//! layout FFmpeg's software decoders output (`yuv420p`, or `yuv420p10le`
//! LSB-aligned), so the rest of the pipeline cannot tell the two apart.
//! (`av_hwframe_transfer_data` waits for each frame as soon as it is
//! decoded, which keeps the GPU decoding one frame at a time and was slower
//! than software decoding for 4K H.264.) `PM_DECODE_SOFTWARE=1` turns
//! hardware decoding off.

use super::CodecInfo;
use super::cstr;
use super::decoder::PlanarLayout;
use crate::error::{MediaError, Result};
use crate::frame::{DecodedFrame, PixelFormat, Pixels, PoolFrame, PoolPlane};
use crate::index::FrameIndex;
use crate::pool::{FramePool, ceil_rshift};
use crate::sys::ffmpeg as ff;
use pm_protocol::color::Range;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0,
    D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
    D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10, D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2,
    D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11_VIDEO_DECODER_DESC, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoDevice,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::core::{GUID, Interface};

/// Whether `PM_DECODE_SOFTWARE=1` forces software decoding.
pub fn forced_software() -> bool {
    std::env::var_os("PM_DECODE_SOFTWARE").is_some_and(|v| v == "1")
}

/// The process's D3D11VA device context; never freed.
struct Device(*mut ff::AVBufferRef);

// SAFETY: the buffer is only read and referenced (atomically refcounted);
// FFmpeg locks the device's immediate context around its own use.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

/// The shared D3D11VA device (`AVBufferRef` holding an `AVHWDeviceContext`),
/// or why the default adapter could not provide one.
pub(crate) fn device() -> std::result::Result<*mut ff::AVBufferRef, String> {
    static DEVICE: OnceLock<std::result::Result<Device, String>> = OnceLock::new();
    let device = DEVICE.get_or_init(|| unsafe {
        super::init();
        let mut r = ptr::null_mut();
        let e = ff::av_hwdevice_ctx_create(
            &mut r,
            ff::AV_HWDEVICE_TYPE_D3D11VA,
            ptr::null(),
            ptr::null_mut(),
            0,
        );
        if e < 0 {
            Err(format!("no D3D11VA device: {}", super::err_str(e)))
        } else {
            Ok(Device(r))
        }
    });
    match device {
        Ok(d) => Ok(d.0),
        Err(e) => Err(e.clone()),
    }
}

/// Leading fields of FFmpeg's `AVD3D11VADeviceContext` (hwcontext_d3d11va.h).
#[repr(C)]
struct D3d11vaDeviceContext {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: unsafe extern "C" fn(*mut c_void),
    unlock: unsafe extern "C" fn(*mut c_void),
    lock_ctx: *mut c_void,
}

/// The FFmpeg decoder that runs a hardware decode for `codec_id`. AV1 names
/// FFmpeg's native decoder, which decodes through hwaccels only (the default
/// AV1 decoder is libdav1d).
pub(crate) fn decoder_name(codec_id: ff::AVCodecID) -> Option<&'static str> {
    Some(match codec_id {
        ff::AV_CODEC_ID_H264 => "h264",
        ff::AV_CODEC_ID_HEVC => "hevc",
        ff::AV_CODEC_ID_VP9 => "vp9",
        ff::AV_CODEC_ID_AV1 => "av1",
        _ => return None,
    })
}

/// Whether `codec` has a D3D11VA hwaccel that takes a device context.
pub(crate) unsafe fn has_d3d11va(codec: *const ff::AVCodec) -> bool {
    unsafe {
        let mut i = 0;
        loop {
            let c = ff::avcodec_get_hw_config(codec, i);
            if c.is_null() {
                return false;
            }
            if (*c).device_type == ff::AV_HWDEVICE_TYPE_D3D11VA
                && (*c).pix_fmt == ff::AV_PIX_FMT_D3D11
                && (*c).methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
            {
                return true;
            }
            i += 1;
        }
    }
}

/// What the hardware check reads about a video stream.
struct Shape<'a> {
    codec_id: ff::AVCodecID,
    profile: i32,
    format: ff::AVPixelFormat,
    width: i32,
    height: i32,
    /// The decoder configuration record (`avcC`, `hvcC`, ...) or Annex B
    /// parameter sets; empty when unknown.
    extradata: &'a [u8],
}

/// The D3D11 decoder profile and bit depth for a stream, when it is one the
/// hardware path takes: 4:2:0 without alpha, H.264 constrained baseline, main
/// or high at 8 bits, single-layer HEVC main or main 10, VP9 profile 0 or 2,
/// AV1 main at 8 or 10 bits. These are the profiles FFmpeg's DXVA code maps
/// to these GUIDs.
fn profile(s: &Shape<'_>) -> std::result::Result<(GUID, u8), String> {
    let d = unsafe { ff::av_pix_fmt_desc_get(s.format) };
    if d.is_null() {
        return Err("unknown pixel format".into());
    }
    let d = unsafe { &*d };
    let name = unsafe { cstr(d.name) }.unwrap_or_default();
    let depth = d.comp[0].depth as u8;
    if d.nb_components != 3
        || (d.log2_chroma_w, d.log2_chroma_h) != (1, 1)
        || d.flags as u32 & (ff::AV_PIX_FMT_FLAG_RGB | ff::AV_PIX_FMT_FLAG_ALPHA) != 0
        || !(depth == 8 || depth == 10)
    {
        return Err(format!("{name} is not 8- or 10-bit 4:2:0"));
    }
    // FFmpeg decodes a second HEVC layer (an alpha channel) in software
    // only; the hardware decodes the base layer.
    if s.codec_id == ff::AV_CODEC_ID_HEVC && hevc_layers(s.extradata) > 1 {
        return Err("HEVC with more than one layer (alpha)".into());
    }
    let p = s.profile;
    let guid = match (s.codec_id, p as u32, depth) {
        (
            ff::AV_CODEC_ID_H264,
            ff::AV_PROFILE_H264_CONSTRAINED_BASELINE
            | ff::AV_PROFILE_H264_MAIN
            | ff::AV_PROFILE_H264_HIGH,
            8,
        ) => D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
        (ff::AV_CODEC_ID_HEVC, ff::AV_PROFILE_HEVC_MAIN, 8) => D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
        (ff::AV_CODEC_ID_HEVC, ff::AV_PROFILE_HEVC_MAIN_10, _) => {
            D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10
        }
        (ff::AV_CODEC_ID_VP9, ff::AV_PROFILE_VP9_0, 8) => D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0,
        (ff::AV_CODEC_ID_VP9, ff::AV_PROFILE_VP9_2, 10) => {
            D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2
        }
        (ff::AV_CODEC_ID_AV1, ff::AV_PROFILE_AV1_MAIN, _) => D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0,
        _ => return Err(format!("profile {p} at {depth} bits has no D3D11 decoder")),
    };
    Ok((guid, depth))
}

/// The layer count an HEVC stream's video parameter set declares
/// (`vps_max_layers_minus1 + 1`), read from an `hvcC` record or Annex B
/// parameter sets; 1 when there is no VPS.
fn hevc_layers(extradata: &[u8]) -> u8 {
    // The VPS payload after its two-byte NAL header: vps_video_parameter_set_id
    // u(4), two flags, then vps_max_layers_minus1 u(6).
    let layers = |nal: &[u8]| {
        (nal.len() >= 4 && (nal[0] >> 1) & 0x3f == 32)
            .then(|| (((nal[2] & 0x03) << 4) | (nal[3] >> 4)) + 1)
    };
    let e = extradata;
    if e.len() > 23 && e[0] == 1 {
        // hvcC: 22-byte header, then arrays of length-prefixed NAL units.
        let mut at = 23;
        for _ in 0..e[22] {
            let Some(&[_, hi, lo]) = e.get(at..at + 3).map(|b| <&[u8; 3]>::try_from(b).unwrap())
            else {
                break;
            };
            at += 3;
            for _ in 0..u16::from_be_bytes([hi, lo]) {
                let Some(len) = e
                    .get(at..at + 2)
                    .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
                else {
                    return 1;
                };
                at += 2;
                let Some(nal) = e.get(at..at + len) else {
                    return 1;
                };
                if let Some(n) = layers(nal) {
                    return n;
                }
                at += len;
            }
        }
        return 1;
    }
    // Annex B: NAL units after 00 00 01 start codes.
    let mut i = 0;
    while i + 3 <= e.len() {
        if e[i..i + 3] == [0, 0, 1] {
            if let Some(n) = layers(&e[i + 3..]) {
                return n;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    1
}

/// Whether the GPU decodes the stream `par` describes in hardware: the
/// decoder profile is available for its size and output format. The reason
/// otherwise.
pub(crate) unsafe fn supports(
    par: *const ff::AVCodecParameters,
) -> std::result::Result<(), String> {
    unsafe {
        let extradata = if (*par).extradata.is_null() || (*par).extradata_size <= 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts((*par).extradata, (*par).extradata_size as usize)
        };
        check_gpu(&Shape {
            codec_id: (*par).codec_id,
            profile: (*par).profile,
            format: (*par).format,
            width: (*par).width,
            height: (*par).height,
            extradata,
        })
    }
}

/// [`supports`] for a probed stream: its codec parameters and the decoder
/// configuration its sample entry or Matroska track carries.
pub(crate) fn decodes(info: &CodecInfo, idx: &FrameIndex) -> std::result::Result<(), String> {
    let name = std::ffi::CString::new(info.pix_fmt.as_str()).map_err(|_| "pixel format name")?;
    let config = &idx.config;
    let extradata = config
        .atoms
        .iter()
        .find(|(kind, _)| matches!(kind, b"hvcC" | b"avcC" | b"vpcC" | b"av1C"))
        .map(|(_, data)| data.as_slice())
        .or(config.codec_private.as_deref())
        .unwrap_or_default();
    check_gpu(&Shape {
        codec_id: info.codec_id,
        profile: info.profile,
        format: unsafe { ff::av_get_pix_fmt(name.as_ptr()) },
        width: info.width,
        height: info.height,
        extradata,
    })
}

fn check_gpu(s: &Shape<'_>) -> std::result::Result<(), String> {
    let (guid, depth) = profile(s)?;
    unsafe {
        let device = device()?;
        let ctx = (*device).data as *const ff::AVHWDeviceContext;
        let hw = (*ctx).hwctx as *const D3d11vaDeviceContext;
        let video = ID3D11VideoDevice::from_raw_borrowed(&(*hw).video_device)
            .ok_or("the D3D11 device has no video device")?;
        let listed = (0..video.GetVideoDecoderProfileCount())
            .any(|i| video.GetVideoDecoderProfile(i).is_ok_and(|g| g == guid));
        if !listed {
            return Err(format!("the GPU has no decoder profile {guid:?}"));
        }
        let format = if depth > 8 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        if !video
            .CheckVideoDecoderFormat(&guid, format)
            .is_ok_and(|ok| ok.as_bool())
        {
            return Err(format!("the GPU does not decode {guid:?} to {format:?}"));
        }
        let desc = D3D11_VIDEO_DECODER_DESC {
            Guid: guid,
            SampleWidth: s.width as u32,
            SampleHeight: s.height as u32,
            OutputFormat: format,
        };
        match video.GetVideoDecoderConfigCount(&desc) {
            Ok(n) if n > 0 => Ok(()),
            _ => Err(format!(
                "the GPU does not decode {guid:?} at {}x{}",
                s.width, s.height
            )),
        }
    }
}

/// How many decoded surfaces wait in staging textures before the oldest is
/// read. The GPU decodes the next frames while earlier copies finish, so
/// reading a frame rarely waits; waiting on every frame as soon as it is
/// decoded runs the GPU one frame at a time, several times slower.
const DEPTH: usize = 2;

/// Copies one decoder's D3D11 surfaces to the CPU. Each surface is copied
/// on the GPU into a staging texture as soon as it is decoded (the surface
/// goes back to the decoder at once) and read into a pool frame [`DEPTH`]
/// frames later, so frames come out a few frames after the decoder outputs
/// them; [`Download::finish`] outputs the rest at the end of the stream.
pub(crate) struct Download {
    /// Staging textures holding a queued copy, oldest first.
    pending: VecDeque<Pending>,
    /// Staging textures free for the next copy.
    free: Vec<Staging>,
}

/// A CPU-readable texture shaped like the decoder's surfaces.
struct Staging {
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
}

/// A frame copied into `staging` and not read yet.
struct Pending {
    staging: Staging,
    pts: i64,
    width: usize,
    height: usize,
    range: Range,
}

/// Holds the D3D11VA device's lock (FFmpeg's, guarding the immediate
/// context) until dropped.
struct Locked(*const D3d11vaDeviceContext);

impl Locked {
    unsafe fn new(hw: *const D3d11vaDeviceContext) -> Locked {
        unsafe { ((*hw).lock)((*hw).lock_ctx) };
        Locked(hw)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { ((*self.0).unlock)((*self.0).lock_ctx) }
    }
}

/// The shared device's D3D11 objects and lock.
fn hwctx() -> Result<*const D3d11vaDeviceContext> {
    let device = device().map_err(MediaError::unsupported)?;
    unsafe {
        let ctx = (*device).data as *const ff::AVHWDeviceContext;
        Ok((*ctx).hwctx as *const D3d11vaDeviceContext)
    }
}

impl Download {
    pub(crate) fn new() -> Download {
        Download {
            pending: VecDeque::new(),
            free: Vec::new(),
        }
    }

    /// Queues the decoded D3D11 surface `f` (`pts`, sample `range`) for
    /// copying and appends to `out` the frames that are due.
    pub(crate) unsafe fn push(
        &mut self,
        pool: &FramePool,
        f: *const ff::AVFrame,
        pts: i64,
        range: Range,
        out: &mut Vec<DecodedFrame>,
    ) -> Result<()> {
        unsafe {
            let hw = hwctx()?;
            let raw = (*f).data[0] as *mut c_void;
            let texture = ID3D11Texture2D::from_raw_borrowed(&raw)
                .ok_or_else(|| MediaError::unsupported("hardware frame has no texture"))?;
            let index = (*f).data[1] as usize as u32;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 && desc.Format != DXGI_FORMAT_P010 {
                return Err(MediaError::unsupported(format!(
                    "hardware frames arrived as {:?}",
                    desc.Format
                )));
            }
            let fits = |s: &Staging| {
                (s.desc.Width, s.desc.Height, s.desc.Format)
                    == (desc.Width, desc.Height, desc.Format)
            };
            self.free.retain(fits);
            let staging = match self.free.pop() {
                Some(s) => s,
                None => staging(hw, &desc)?,
            };
            let context = ID3D11DeviceContext::from_raw_borrowed(&(*hw).device_context)
                .ok_or_else(|| MediaError::unsupported("D3D11VA device has no context"))?;
            {
                let _locked = Locked::new(hw);
                context.CopySubresourceRegion(&staging.texture, 0, 0, 0, 0, texture, index, None);
                context.Flush();
            }
            self.pending.push_back(Pending {
                staging,
                pts,
                width: (*f).width as usize,
                height: (*f).height as usize,
                range,
            });
            while self.pending.len() > DEPTH {
                out.push(self.read(pool, hw)?);
            }
            Ok(())
        }
    }

    /// Appends every queued frame to `out` (end of stream, or before
    /// frames the decoder produced in software).
    pub(crate) fn finish(&mut self, pool: &FramePool, out: &mut Vec<DecodedFrame>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let hw = hwctx()?;
        while !self.pending.is_empty() {
            out.push(unsafe { self.read(pool, hw) }?);
        }
        Ok(())
    }

    /// Drops the queued frames (the decoder was flushed).
    pub(crate) fn clear(&mut self) {
        self.free.extend(self.pending.drain(..).map(|p| p.staging));
    }

    /// Reads the oldest queued frame into a pool frame laid out as FFmpeg's
    /// software decoders lay out `yuv420p` (NV12 surfaces) or `yuv420p10le`
    /// (P010 surfaces): planar, LSB-aligned, with the same plane sizes and
    /// label. The device lock is held only to map and unmap.
    unsafe fn read(
        &mut self,
        pool: &FramePool,
        hw: *const D3d11vaDeviceContext,
    ) -> Result<DecodedFrame> {
        unsafe {
            let p = self.pending.pop_front().expect("a queued frame");
            let context = ID3D11DeviceContext::from_raw_borrowed(&(*hw).device_context)
                .ok_or_else(|| MediaError::unsupported("D3D11VA device has no context"))?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            {
                let _locked = Locked::new(hw);
                context
                    .Map(&p.staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| {
                        MediaError::unsupported(format!("hardware frame transfer: {e}"))
                    })?;
            }
            let pitch = mapped.RowPitch as usize;
            let luma = mapped.pData as *const u8;
            let surface = Surface {
                luma,
                luma_stride: pitch,
                chroma: luma.add(pitch * p.staging.desc.Height as usize),
                chroma_stride: pitch,
                width: p.width,
                height: p.height,
                high: p.staging.desc.Format == DXGI_FORMAT_P010,
            };
            let r = to_planar(pool, &surface, p.range);
            {
                let _locked = Locked::new(hw);
                context.Unmap(&p.staging.texture, 0);
            }
            self.free.push(p.staging);
            let (format, pixels) = r?;
            Ok(DecodedFrame {
                pts: p.pts,
                format,
                pixels,
                color: None,
            })
        }
    }
}

/// A staging texture the CPU reads, shaped like the surfaces `desc`
/// describes.
unsafe fn staging(hw: *const D3d11vaDeviceContext, desc: &D3D11_TEXTURE2D_DESC) -> Result<Staging> {
    unsafe {
        let device = ID3D11Device::from_raw_borrowed(&(*hw).device)
            .ok_or_else(|| MediaError::unsupported("D3D11VA device has no device"))?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|e| MediaError::unsupported(format!("staging texture: {e}")))?;
        let texture = texture.ok_or_else(|| MediaError::unsupported("staging texture"))?;
        Ok(Staging { texture, desc })
    }
}

/// A mapped NV12 or P010 surface: a luma plane and an interleaved chroma
/// plane, `high` for 16-bit (P010) samples.
struct Surface {
    luma: *const u8,
    luma_stride: usize,
    chroma: *const u8,
    chroma_stride: usize,
    width: usize,
    height: usize,
    high: bool,
}

unsafe fn to_planar(
    pool: &FramePool,
    s: &Surface,
    range: Range,
) -> Result<(Arc<PixelFormat>, Pixels)> {
    unsafe {
        let high = s.high;
        let sw = if high {
            ff::AV_PIX_FMT_YUV420P10LE
        } else {
            ff::AV_PIX_FMT_YUV420P
        };
        let (w, h) = (s.width, s.height);
        let mut layout = PlanarLayout::for_format(sw, w as i32, h as i32)
            .ok_or_else(|| MediaError::unsupported("planar 4:2:0 layout"))?;
        layout.pad_to(w, h, &[0; 8]);
        let slot = pool.acquire(layout.total)?;
        let base = slot.ptr();
        let (y, u, v) = (&layout.planes[0], &layout.planes[1], &layout.planes[2]);
        let (cw, ch) = (ceil_rshift(w, 1), ceil_rshift(h, 1));
        let (luma, chroma) = (s.luma, s.chroma);
        let (luma_stride, chroma_stride) = (s.luma_stride as isize, s.chroma_stride as isize);
        if high {
            // P010 keeps 10-bit samples in the top bits of each 16-bit word.
            for row in 0..h {
                let src = std::slice::from_raw_parts(
                    luma.offset(row as isize * luma_stride) as *const u16,
                    w,
                );
                let dst = std::slice::from_raw_parts_mut(
                    base.add(y.offset + row * y.stride) as *mut u16,
                    w,
                );
                for (d, s) in dst.iter_mut().zip(src) {
                    *d = s >> 6;
                }
            }
            for row in 0..ch {
                let src = std::slice::from_raw_parts(
                    chroma.offset(row as isize * chroma_stride) as *const u16,
                    cw * 2,
                );
                let du = std::slice::from_raw_parts_mut(
                    base.add(u.offset + row * u.stride) as *mut u16,
                    cw,
                );
                let dv = std::slice::from_raw_parts_mut(
                    base.add(v.offset + row * v.stride) as *mut u16,
                    cw,
                );
                for ((pair, a), b) in src.chunks_exact(2).zip(du.iter_mut()).zip(dv.iter_mut()) {
                    *a = pair[0] >> 6;
                    *b = pair[1] >> 6;
                }
            }
        } else {
            for row in 0..h {
                ptr::copy_nonoverlapping(
                    luma.offset(row as isize * luma_stride),
                    base.add(y.offset + row * y.stride),
                    w,
                );
            }
            for row in 0..ch {
                let src =
                    std::slice::from_raw_parts(chroma.offset(row as isize * chroma_stride), cw * 2);
                let du = std::slice::from_raw_parts_mut(base.add(u.offset + row * u.stride), cw);
                let dv = std::slice::from_raw_parts_mut(base.add(v.offset + row * v.stride), cw);
                for ((pair, a), b) in src.chunks_exact(2).zip(du.iter_mut()).zip(dv.iter_mut()) {
                    *a = pair[0];
                    *b = pair[1];
                }
            }
        }
        let label = cstr(ff::av_get_pix_fmt_name(sw)).unwrap_or_default();
        let format = Arc::new(layout.pixel_format(w, h, range, label));
        let planes = layout
            .planes
            .iter()
            .map(|pl| PoolPlane {
                slot: slot.clone(),
                offset: pl.offset,
                stride: pl.stride,
                decoder_ptr: base as usize + pl.offset,
            })
            .collect();
        Ok((
            format,
            Pixels::Pool(Arc::new(PoolFrame {
                planes,
                owner: None,
                copied: true,
            })),
        ))
    }
}
