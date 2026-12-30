//! The GPU compositor for a host app.
//!
//! Images that change rarely (background, cursor, overlay, device art, LUT, matte) are uploaded as
//! bytes. Per-frame video (screen, camera) and the output are passed as Metal textures on Apple
//! platforms, so frames never leave the GPU.
//!
//! Every input from the host is checked before it reaches the compositor, so a bad image comes
//! back as an error instead of a panic.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use screenshark_core as core;
use screenshark_render::{Compositor, CompositorError, ImageData, LutData, MatteData};

use crate::scene::CoreScene;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreRenderError {
    #[error("{message}")]
    Failed { message: String },
    /// An image, texture or size the compositor cannot use.
    #[error("{message}")]
    InvalidInput { message: String },
}

fn failed(message: impl Into<String>) -> CoreRenderError {
    CoreRenderError::Failed {
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> CoreRenderError {
    CoreRenderError::InvalidInput {
        message: message.into(),
    }
}

impl From<CompositorError> for CoreRenderError {
    fn from(e: CompositorError) -> Self {
        match e {
            CompositorError::InvalidInput(m) => invalid(m),
            e => failed(e.to_string()),
        }
    }
}

/// A BGRA8 image, tightly packed (`width × height × 4` bytes).
#[derive(uniffi::Record)]
pub struct CoreImage {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

fn image(i: &CoreImage) -> ImageData<'_> {
    ImageData {
        width: i.width,
        height: i.height,
        bytes: &i.bytes,
    }
}

/// `image` as compositor input, after checking it fits.
fn checked<'a>(
    c: &Compositor,
    what: &str,
    i: Option<&'a CoreImage>,
) -> Result<Option<ImageData<'a>>, CoreRenderError> {
    let Some(i) = i else { return Ok(None) };
    let data = image(i);
    c.check_image(what, &data)?;
    Ok(Some(data))
}

#[derive(uniffi::Object)]
pub struct CoreCompositor {
    inner: Mutex<Compositor>,
}

impl CoreCompositor {
    /// The compositor. A panic while it was held cannot leave it half-updated in a way later
    /// calls trip over (every setter replaces a whole slot), so a poisoned lock is recovered.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Compositor> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[uniffi::export]
impl CoreCompositor {
    /// A compositor on its own GPU device.
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, CoreRenderError> {
        let compositor = Compositor::new_headless()?;
        Ok(Arc::new(CoreCompositor {
            inner: Mutex::new(compositor),
        }))
    }

    /// `sharp` and `blurred` at the output size; none = black.
    pub fn set_background(
        &self,
        sharp: Option<CoreImage>,
        blurred: Option<CoreImage>,
    ) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let sharp = checked(&c, "background", sharp.as_ref())?;
        let blurred = checked(&c, "blurred background", blurred.as_ref())?;
        c.set_background(sharp, blurred);
        Ok(())
    }

    /// The screen frame as bytes (tests and non-Metal hosts).
    pub fn set_screen(&self, screen: Option<CoreImage>) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let screen = checked(&c, "screen", screen.as_ref())?;
        c.set_screen(screen);
        Ok(())
    }

    /// The camera frame as bytes.
    pub fn set_camera(&self, camera: Option<CoreImage>) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let camera = checked(&c, "camera", camera.as_ref())?;
        c.set_camera(camera);
        Ok(())
    }

    /// Straight-alpha cursor image.
    pub fn set_cursor(&self, cursor: Option<CoreImage>) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let cursor = checked(&c, "cursor", cursor.as_ref())?;
        c.set_cursor(cursor);
        Ok(())
    }

    /// Premultiplied overlay (text) at the output size.
    pub fn set_overlay(&self, overlay: Option<CoreImage>) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let overlay = checked(&c, "overlay", overlay.as_ref())?;
        c.set_overlay(overlay);
        Ok(())
    }

    /// One byte per pixel person matte.
    pub fn set_matte(
        &self,
        width: u32,
        height: u32,
        bytes: Option<Vec<u8>>,
    ) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let matte = bytes.as_ref().map(|b| MatteData {
            width,
            height,
            bytes: b,
        });
        if let Some(m) = &matte {
            c.check_matte(m)?;
        }
        c.set_matte(matte);
        Ok(())
    }

    /// `size³` RGBA8 entries, red fastest.
    pub fn set_lut(&self, size: u32, rgba: Option<Vec<u8>>) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let lut = rgba.as_ref().map(|b| LutData { size, rgba: b });
        if let Some(l) = &lut {
            c.check_lut(l)?;
        }
        c.set_lut(lut);
        Ok(())
    }

    /// Premultiplied device art and silhouette.
    pub fn set_device(
        &self,
        art: Option<CoreImage>,
        silhouette: Option<CoreImage>,
    ) -> Result<(), CoreRenderError> {
        let mut c = self.lock();
        let art = checked(&c, "device art", art.as_ref())?;
        let silhouette = checked(&c, "device silhouette", silhouette.as_ref())?;
        match (art, silhouette) {
            (Some(a), Some(s)) => c.set_device(Some((a, s))),
            _ => c.set_device(None),
        }
        Ok(())
    }

    /// Renders the scene at output time `t` and returns BGRA bytes (tests and non-Metal hosts).
    pub fn render_bgra(
        &self,
        scene: Arc<CoreScene>,
        t: f64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, CoreRenderError> {
        let mut c = self.lock();
        c.check_size("output", width, height)?;
        let texture = render(&mut c, &scene, t, width, height);
        Ok(c.read_bgra(&texture)?)
    }
}

/// A host GPU texture (a `MTLTexture` pointer on Apple platforms) as a wgpu texture on the
/// compositor's device, after checking it is a single-sample 2D BGRA8 texture of
/// `width × height` with the usage `usage` needs. The texture is retained while in use.
///
/// # Safety
/// `ptr` must be null or point to a live texture of the platform's GPU API.
pub(crate) unsafe fn import_texture(
    c: &Compositor,
    ptr: u64,
    width: u32,
    height: u32,
    usage: wgpu::TextureUsages,
) -> Result<wgpu::Texture, CoreRenderError> {
    c.check_size("texture", width, height)?;
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: forwarded from the caller.
        unsafe { metal::wrap(c.device(), ptr, width, height, usage) }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (ptr, usage);
        Err(invalid("host textures are only supported with Metal"))
    }
}

fn render(c: &mut Compositor, scene: &CoreScene, t: f64, width: u32, height: u32) -> wgpu::Texture {
    let inner = scene.inner();
    let description = inner.describe(t, core::Size::new(width as f64, height as f64));
    let effect = inner.inputs().project.style.cursor.click_effect;
    c.render(&description, effect, width, height)
}

#[cfg(target_vendor = "apple")]
mod metal {
    use std::ptr::NonNull;

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_metal::{
        MTLDevice, MTLPixelFormat, MTLResource, MTLTexture, MTLTextureType, MTLTextureUsage,
    };
    use wgpu::hal::api::Metal;

    use super::*;

    /// The compositor's `MTLDevice`, if it runs on Metal.
    fn raw_device(device: &wgpu::Device) -> Option<*const ProtocolObject<dyn MTLDevice>> {
        // SAFETY: only reads the raw device pointer.
        let hal = unsafe { device.as_hal::<Metal>() }?;
        Some(Retained::as_ptr(hal.raw_device()))
    }

    /// Wraps a host `MTLTexture` as a wgpu texture after checking it is a single-sample 2D
    /// BGRA8 texture of `width × height` on the compositor's device, with the usage `usage`
    /// needs. The wrapper retains the texture.
    ///
    /// # Safety
    /// `ptr` must be null or point to a live `MTLTexture`.
    pub(super) unsafe fn wrap(
        device: &wgpu::Device,
        ptr: u64,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
    ) -> Result<wgpu::Texture, CoreRenderError> {
        let raw = NonNull::new(ptr as *mut ProtocolObject<dyn MTLTexture>)
            .ok_or_else(|| invalid("null texture"))?;
        // SAFETY: the caller guarantees a live texture; retaining keeps it alive while wgpu uses it.
        let raw: Retained<ProtocolObject<dyn MTLTexture>> =
            unsafe { Retained::retain(raw.as_ptr()) }
                .ok_or_else(|| failed("texture retain failed"))?;

        if raw.textureType() != MTLTextureType::Type2D
            || raw.pixelFormat() != MTLPixelFormat::BGRA8Unorm
            || raw.sampleCount() != 1
        {
            return Err(invalid(
                "texture must be a single-sample 2D BGRA8Unorm texture",
            ));
        }
        if raw.width() != width as usize || raw.height() != height as usize {
            return Err(invalid(format!(
                "texture is {}×{}, not the {width}×{height} given",
                raw.width(),
                raw.height()
            )));
        }
        let mut needed = MTLTextureUsage::empty();
        if usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) {
            needed |= MTLTextureUsage::ShaderRead;
        }
        if usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
            needed |= MTLTextureUsage::RenderTarget;
        }
        if !raw.usage().contains(needed) {
            return Err(invalid("texture lacks the usage this call needs"));
        }
        let ours = raw_device(device).ok_or_else(|| failed("compositor is not on Metal"))?;
        if !std::ptr::eq(Retained::as_ptr(&raw.device()), ours) {
            return Err(invalid(
                "texture was not created on the compositor's Metal device",
            ));
        }

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // SAFETY: format, type and size were checked against the host texture above.
        let hal = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                raw,
                wgpu::TextureFormat::Bgra8Unorm,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width,
                    height,
                    depth: 1,
                },
                None,
            )
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("host texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage,
            view_formats: &[],
        };
        // SAFETY: the hal texture was created on this device's Metal device (checked above).
        Ok(unsafe {
            device.create_texture_from_hal::<Metal>(hal, &desc, wgpu::TextureUses::UNINITIALIZED)
        })
    }

    #[uniffi::export]
    impl CoreCompositor {
        /// The `MTLDevice` the compositor renders with, as a pointer, so the host can create its
        /// textures (e.g. a `CVMetalTextureCache`) on the same device. Not retained.
        pub fn metal_device(&self) -> u64 {
            raw_device(self.lock().device()).map_or(0, |p| p as u64)
        }

        /// The screen frame: a BGRA8 `MTLTexture` pointer on [`Self::metal_device`].
        ///
        /// # Safety (caller)
        /// The texture must stay alive until this call returns (it is copied on the GPU).
        pub fn set_screen_metal(
            &self,
            texture: u64,
            width: u32,
            height: u32,
        ) -> Result<(), CoreRenderError> {
            let mut c = self.lock();
            c.check_size("screen", width, height)?;
            // SAFETY: the host passes null or a live texture.
            let tex = unsafe {
                wrap(
                    c.device(),
                    texture,
                    width,
                    height,
                    wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                )?
            };
            let view = tex.create_view(&Default::default());
            c.set_screen_view(&view, width, height);
            Ok(())
        }

        /// The camera frame: a BGRA8 `MTLTexture` pointer on [`Self::metal_device`].
        /// The compositor retains it until the next camera frame replaces it.
        pub fn set_camera_metal(
            &self,
            texture: u64,
            width: u32,
            height: u32,
        ) -> Result<(), CoreRenderError> {
            let mut c = self.lock();
            c.check_size("camera", width, height)?;
            // SAFETY: as above.
            let tex = unsafe {
                wrap(
                    c.device(),
                    texture,
                    width,
                    height,
                    wgpu::TextureUsages::TEXTURE_BINDING,
                )?
            };
            c.set_camera_view(tex.create_view(&Default::default()), width, height);
            Ok(())
        }

        /// Renders the scene at output time `t` into a BGRA8 `MTLTexture` (e.g. backed by a
        /// `CVPixelBuffer`, usable as a render target) and waits for the GPU to finish.
        pub fn render_metal(
            &self,
            scene: Arc<CoreScene>,
            t: f64,
            target: u64,
            width: u32,
            height: u32,
        ) -> Result<(), CoreRenderError> {
            let mut c = self.lock();
            c.check_size("output", width, height)?;
            // SAFETY: the host passes null or a live texture.
            let target = unsafe {
                wrap(
                    c.device(),
                    target,
                    width,
                    height,
                    wgpu::TextureUsages::RENDER_ATTACHMENT,
                )?
            };
            let view = target.create_view(&Default::default());
            let inner = scene.inner();
            let description = inner.describe(t, core::Size::new(width as f64, height as f64));
            let effect = inner.inputs().project.style.cursor.click_effect;
            c.render_into(&description, effect, &view, width, height);
            c.device()
                .poll(wgpu::PollType::wait_indefinitely())
                .map_err(|e| failed(e.to_string()))?;
            Ok(())
        }
    }
}
