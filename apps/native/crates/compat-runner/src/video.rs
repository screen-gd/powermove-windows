//! `<video>` in a realm: a file's frames at a time, for `drawImage` (an
//! extension that reads a clip's frames, as rotoscoping does). AVFoundation
//! decodes them exactly at the asked time, colour-managed, upright, in sRGB.
use crate::{Error, Result};
use pm_recorder::ImageData;
use std::path::Path;

/// One opened video.
pub(crate) struct Video {
    #[cfg(target_os = "macos")]
    generator: objc2::rc::Retained<objc2_av_foundation::AVAssetImageGenerator>,
    #[cfg(windows)]
    reader: windows::Win32::Media::MediaFoundation::IMFSourceReader,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
}
// SAFETY: the generator (the source reader on Windows) is only used under the
// host's lock, one call at a time; AVFoundation objects and Media Foundation's
// free-threaded reader may be used from any one thread at a time.
unsafe impl Send for Video {}

fn unreadable() -> Error {
    Error::Host("The video cannot be decoded.".into())
}

#[cfg(target_os = "macos")]
impl Video {
    pub fn open(path: &Path) -> Result<Self> {
        use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
        use objc2_core_media::kCMTimeZero;
        use objc2_foundation::{NSString, NSURL};
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: a file URL and no options; the asset is kept by the generator.
        let (generator, duration) = unsafe {
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            #[allow(deprecated)]
            let duration = asset.duration().seconds();
            let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
            generator.setAppliesPreferredTrackTransform(true);
            // Exact frames: the frame at the time asked, never a nearby one.
            generator.setRequestedTimeToleranceBefore(kCMTimeZero);
            generator.setRequestedTimeToleranceAfter(kCMTimeZero);
            (generator, duration)
        };
        if !(duration.is_finite() && duration > 0.) {
            return Err(Error::Host(format!(
                "The video cannot be decoded (duration {duration})."
            )));
        }
        let mut video = Self {
            generator,
            duration,
            width: 0,
            height: 0,
        };
        let first = video.frame(0.)?;
        (video.width, video.height) = (first.width(), first.height());
        Ok(video)
    }
    pub fn frame(&self, seconds: f64) -> Result<ImageData> {
        use objc2_core_media::CMTime;
        let at = seconds.clamp(0., self.duration);
        // SAFETY: a valid CMTime and a null actual-time pointer.
        #[allow(deprecated)]
        let image = unsafe {
            self.generator.copyCGImageAtTime_actualTime_error(
                CMTime::with_seconds(at, 600_000),
                std::ptr::null_mut(),
            )
        }
        .map_err(|error| {
            Error::Host(format!(
                "The video's frame at {at} s cannot be decoded: {}",
                error.localizedDescription()
            ))
        })?;
        crate::image::rgba_of(&image).ok_or_else(unreadable)
    }
}

/// Media Foundation's source reader, AVFoundation's counterpart: the system's
/// decoders, converted to RGB by its video processor, which also turns a
/// rotated track upright; the display aperture is cropped here. A frame is the
/// one shown at the asked time: the reader seeks to the key frame before it
/// and decodes forward.
#[cfg(windows)]
impl Video {
    pub fn open(path: &Path) -> Result<Self> {
        use windows::Win32::Media::MediaFoundation::*;
        use windows::Win32::System::Variant::VT_UI8;
        use windows::core::HSTRING;
        static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        crate::image::wic::com();
        // SAFETY: started once for the process and never shut down.
        if !*STARTED.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok()) {
            return Err(unreadable());
        }
        let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        // SAFETY: COM calls on owned interfaces with valid arguments.
        let (reader, duration) = unsafe {
            let open = || -> windows::core::Result<_> {
                let mut attributes = None;
                MFCreateAttributes(&mut attributes, 1)?;
                let attributes = attributes.ok_or(windows::Win32::Foundation::E_FAIL)?;
                attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
                let reader =
                    MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attributes)?;
                reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                reader.SetStreamSelection(video_stream, true)?;
                let rgb = MFCreateMediaType()?;
                rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                reader.SetCurrentMediaType(video_stream, None, &rgb)?;
                let value = reader.GetPresentationAttribute(
                    MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                    &MF_PD_DURATION,
                )?;
                let raw = &value.Anonymous.Anonymous;
                // In 100 ns units.
                let duration = if raw.vt == VT_UI8 {
                    raw.Anonymous.uhVal as f64 / 1e7
                } else {
                    f64::NAN
                };
                Ok((reader, duration))
            };
            open().map_err(|error| {
                Error::Host(format!("The video cannot be decoded: {}", error.message()))
            })?
        };
        if !(duration.is_finite() && duration > 0.) {
            return Err(Error::Host(format!(
                "The video cannot be decoded (duration {duration})."
            )));
        }
        let mut video = Self {
            reader,
            duration,
            width: 0,
            height: 0,
        };
        let first = video.frame(0.)?;
        (video.width, video.height) = (first.width(), first.height());
        Ok(video)
    }
    pub fn frame(&self, seconds: f64) -> Result<ImageData> {
        use windows::Win32::Media::MediaFoundation::*;
        use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
        use windows::Win32::System::Variant::VT_I8;
        let at = seconds.clamp(0., self.duration);
        let target = (at * 1e7).round() as i64;
        let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        crate::image::wic::com();
        let failed = |error: windows::core::Error| {
            Error::Host(format!(
                "The video's frame at {at} s cannot be decoded: {}",
                error.message()
            ))
        };
        // SAFETY: COM calls on owned interfaces with valid out pointers.
        let sample = unsafe {
            let mut position = PROPVARIANT::default();
            (*position.Anonymous.Anonymous).vt = VT_I8;
            (*position.Anonymous.Anonymous).Anonymous.hVal = target;
            self.reader
                .SetCurrentPosition(&windows::core::GUID::zeroed(), &position)
                .map_err(failed)?;
            let mut chosen: Option<IMFSample> = None;
            loop {
                let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                self.reader
                    .ReadSample(
                        video_stream,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut time),
                        Some(&mut sample),
                    )
                    .map_err(failed)?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
                let Some(sample) = sample else { continue };
                // Past the asked time: the frame before is the one shown at it.
                if time > target && chosen.is_some() {
                    break;
                }
                let length = sample.GetSampleDuration().unwrap_or(0);
                chosen = Some(sample);
                if time >= target || (length > 0 && time + length > target) {
                    break;
                }
            }
            chosen.ok_or_else(unreadable)?
        };
        self.pixels(&sample).ok_or_else(unreadable)
    }

    /// A decoded RGB32 sample's pixels, cropped to the display aperture.
    fn pixels(
        &self,
        sample: &windows::Win32::Media::MediaFoundation::IMFSample,
    ) -> Option<ImageData> {
        use windows::Win32::Media::MediaFoundation::*;
        use windows::core::Interface;
        let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        // SAFETY: COM calls on owned interfaces; the locked buffer holds
        // `height` rows `pitch` bytes apart from `scan0`.
        unsafe {
            let format = self.reader.GetCurrentMediaType(video_stream).ok()?;
            let size = format.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let (width, height) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
            let (mut x, mut y, mut w, mut h) = (0, 0, width, height);
            let mut area = [0u8; 16];
            if format
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
                .is_ok()
            {
                // MFVideoArea: OffsetX and OffsetY (fraction, value), then the size.
                let offset = |at: usize| i16::from_le_bytes([area[at + 2], area[at + 3]]);
                let side = |at: usize| i32::from_le_bytes(area[at..at + 4].try_into().unwrap());
                let (ax, ay, aw, ah) = (offset(0), offset(4), side(8), side(12));
                if ax >= 0 && ay >= 0 && aw > 0 && ah > 0 {
                    let (ax, ay, aw, ah) = (ax as usize, ay as usize, aw as usize, ah as usize);
                    if ax + aw <= width && ay + ah <= height {
                        (x, y, w, h) = (ax, ay, aw, ah);
                    }
                }
            }
            crate::image::rgba_bytes(w as u64, h as u64).ok()?;
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let mut pixels = vec![0u8; w * h * 4];
            let mut copy = |scan0: *const u8, pitch: isize| {
                for row in 0..h {
                    let line = scan0.offset((y + row) as isize * pitch).add(x * 4);
                    let line = std::slice::from_raw_parts(line, w * 4);
                    for (to, from) in pixels[row * w * 4..][..w * 4]
                        .chunks_exact_mut(4)
                        .zip(line.chunks_exact(4))
                    {
                        // BGRX to opaque RGBA.
                        to.copy_from_slice(&[from[2], from[1], from[0], 255]);
                    }
                }
            };
            if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
                let (mut scan0, mut pitch) = (std::ptr::null_mut(), 0);
                planar.Lock2D(&mut scan0, &mut pitch).ok()?;
                copy(scan0, pitch as isize);
                let _ = planar.Unlock2D();
            } else {
                let (mut data, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
                let pitch = format
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map_or(width as isize * 4, |s| s as i32 as isize);
                let enough = (length as usize) >= pitch.unsigned_abs() * height;
                if enough {
                    let scan0 = if pitch < 0 {
                        data.offset(-pitch * (height as isize - 1))
                    } else {
                        data
                    };
                    copy(scan0, pitch);
                }
                let _ = buffer.Unlock();
                if !enough {
                    return None;
                }
            }
            ImageData::from_rgba(w as u32, h as u32, pixels).ok()
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
impl Video {
    pub fn open(_: &Path) -> Result<Self> {
        Err(unreadable())
    }
    pub fn frame(&self, _: f64) -> Result<ImageData> {
        Err(unreadable())
    }
}

#[cfg(all(test, any(target_os = "macos", windows)))]
mod tests {
    #[test]
    fn a_clip_opens_with_its_duration_size_and_frames() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../engine/fixtures/h264-aac.mp4");
        let video = super::Video::open(&path).unwrap();
        assert!((video.duration - 2.).abs() < 0.05, "{}", video.duration);
        assert_eq!((video.width, video.height), (160, 90));
        let red = video.frame(0.5).unwrap();
        let green = video.frame(1.5).unwrap();
        let at =
            |frame: &pm_recorder::ImageData| frame.bytes()[(45 * 160 + 80) * 4..][..4].to_vec();
        // Colour-managed from the clip's tagged colour: red (247, 36, 0), green (63, 251, 0).
        assert!(at(&red)[0] > 200 && at(&red)[1] < 80, "{:?}", at(&red));
        assert!(
            at(&green)[1] > 200 && at(&green)[0] < 100,
            "{:?}",
            at(&green)
        );
    }
}
