//! Exportable surfaces on Windows: a plain wgpu texture in place of an
//! adopted IOSurface (`bridge_out::surface` on macOS). The same pool/cache
//! machinery drives it; presentation reads it back to the CPU instead of
//! drawing it through a window-server surface. Field-for-field compatible
//! with the macOS `ExportedSurface` except `iosurface`, which has no
//! Windows counterpart (read pixels via [`Self::read_f32`], which needs the
//! device and queue the surface was created on — both kept here).

use pm_protocol::common::Size;
use pm_protocol::interop::{SurfaceFormat, SurfaceRequest};

use super::BridgeOutError;

/// One exported surface: the wgpu texture the frame is rendered into.
pub struct ExportedSurface {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub size: Size,
    pub format: SurfaceFormat,
    /// Kept for CPU readback (`read_f32`), the Windows counterpart of the
    /// IOSurface's direct CPU mapping.
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// The wgpu format of a viewer surface format.
pub fn wgpu_format(format: SurfaceFormat) -> Result<wgpu::TextureFormat, BridgeOutError> {
    match format {
        SurfaceFormat::Bgra8Unorm => Ok(wgpu::TextureFormat::Bgra8Unorm),
        SurfaceFormat::Rgba16Float => Ok(wgpu::TextureFormat::Rgba16Float),
        other => Err(BridgeOutError::Format(other)),
    }
}

impl ExportedSurface {
    /// Creates the frame's render-target texture (same usage flags the
    /// IOSurface texture gets: drawn into, sampled, copied out, and written
    /// by uploads).
    pub fn create(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        request: &SurfaceRequest,
    ) -> Result<Self, BridgeOutError> {
        let Size { width, height } = request.size;
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(BridgeOutError::Size(request.size));
        }
        let format = wgpu_format(request.format)?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer pool surface"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            // COPY_DST: the viewer uploads a disk-rendered frame into it.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Self {
            texture,
            view,
            size: request.size,
            format: request.format,
            device: device.clone(),
            queue: queue.clone(),
        })
    }

    /// The surface's pixels as f32 RGBA, tightly packed, top-down. Blocks
    /// until the copy completes; the surface's GPU work must be done.
    pub fn read_f32(&self) -> Result<Vec<f32>, crate::readback::ReadbackError> {
        crate::readback::read_f32(&self.device, &self.queue, &self.texture)
    }
}
