//! GPU compositor for ScreenShark.
//!
//! A [`Compositor`] holds the input images (background, screen, cursor, camera, matte, LUT,
//! overlay, device art) and turns a [`FrameDescription`] from the core scene into one
//! output image. Images can be uploaded as BGRA bytes, or — for the screen and camera frames —
//! passed as existing `wgpu` texture views so a host app can avoid CPU copies.

#![forbid(unsafe_code)]

use std::fmt;

use screenshark_core::{ClickEffect, FrameDescription, Rect};
use wgpu::util::DeviceExt;

mod params;
mod readback;

use params::{Inputs, Params};
pub use params::{camera_fill_scale, motion_samples};
pub use readback::YuvReadback;

/// Format of every 8-bit image the compositor creates (byte order B, G, R, A; not sRGB-decoded).
pub const IMAGE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// Format of the output texture returned by [`Compositor::render`].
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// A tightly packed 8-bit BGRA image.
#[derive(Debug, Clone, Copy)]
pub struct ImageData<'a> {
    pub width: u32,
    pub height: u32,
    /// `width × height × 4` bytes, rows top to bottom.
    pub bytes: &'a [u8],
}

/// A tightly packed one-channel 8-bit coverage image (the person matte).
#[derive(Debug, Clone, Copy)]
pub struct MatteData<'a> {
    pub width: u32,
    pub height: u32,
    /// `width × height` bytes.
    pub bytes: &'a [u8],
}

/// How decoded video encodes colour (its YCbCr matrix).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvMatrix {
    /// Standard definition (BT.601).
    Bt601,
    /// High definition (BT.709), what screen recordings use.
    Bt709,
}

/// A decoded 8-bit video frame in planar YUV 4:2:0, as decoders produce it: the compositor
/// converts it to RGB on the GPU ([`Compositor::set_screen_yuv`]). Rows may be padded.
#[derive(Debug, Clone, Copy)]
pub struct YuvData<'a> {
    pub width: u32,
    pub height: u32,
    /// Luma, `width × height` samples in rows of `y_stride` bytes.
    pub y: &'a [u8],
    pub y_stride: u32,
    /// Blue- and red-difference chroma, each [`chroma_size`](Self::chroma_size) samples in rows
    /// of `chroma_stride` bytes.
    pub cb: &'a [u8],
    pub cr: &'a [u8],
    pub chroma_stride: u32,
    pub matrix: YuvMatrix,
    /// Full range (0–255) rather than video range (luma 16–235, chroma 16–240).
    pub full_range: bool,
}

impl YuvData<'_> {
    /// The size of each chroma plane: half the frame, rounded up.
    pub fn chroma_size(&self) -> (u32, u32) {
        (self.width.div_ceil(2), self.height.div_ceil(2))
    }
}

/// A colour lookup table of `size³` RGBA8 entries, red varying fastest, then green, then blue.
#[derive(Debug, Clone, Copy)]
pub struct LutData<'a> {
    pub size: u32,
    pub rgba: &'a [u8],
}

/// Errors from the compositor.
#[derive(Debug)]
pub enum CompositorError {
    /// No suitable GPU adapter was found.
    NoAdapter(String),
    /// The adapter refused to create a device.
    Device(String),
    /// Reading the output back from the GPU failed.
    Readback(String),
    /// An image or size the compositor cannot use (wrong byte count, zero or beyond the device's
    /// limits). Check inputs with the `check_*` methods before passing them in.
    InvalidInput(String),
}

impl fmt::Display for CompositorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompositorError::NoAdapter(e) => write!(f, "no GPU adapter: {e}"),
            CompositorError::Device(e) => write!(f, "could not create GPU device: {e}"),
            CompositorError::Readback(e) => write!(f, "could not read back the output: {e}"),
            CompositorError::InvalidInput(e) => write!(f, "invalid input: {e}"),
        }
    }
}

impl std::error::Error for CompositorError {}

/// A sampled image bound to the compositor.
#[derive(Debug, Clone)]
struct Bound {
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    /// The texture when the compositor created it (and may therefore overwrite and reuse it).
    owned: Option<wgpu::Texture>,
}

impl Bound {
    fn owned(texture: wgpu::Texture, width: u32, height: u32) -> Self {
        Self {
            view: texture.create_view(&Default::default()),
            width,
            height,
            owned: Some(texture),
        }
    }

    fn external(view: wgpu::TextureView, width: u32, height: u32) -> Self {
        Self {
            view,
            width,
            height,
            owned: None,
        }
    }

    /// This image's texture if it is ours and has exactly this shape.
    fn reusable(
        existing: Option<Bound>,
        width: u32,
        height: u32,
        mips: u32,
        format: wgpu::TextureFormat,
    ) -> Option<Bound> {
        let b = existing?;
        let t = b.owned.as_ref()?;
        (t.width() == width.max(1)
            && t.height() == height.max(1)
            && t.mip_level_count() == mips
            && t.format() == format)
            .then_some(b)
    }
}

/// A compositor-owned mip chain with per-level views and downsample bind groups.
struct MipChain {
    image: Bound,
    levels: Vec<wgpu::TextureView>,
    downsample_groups: Vec<wgpu::BindGroup>,
}

/// The YUV-to-RGB pass for decoded video.
struct YuvPrep {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

/// The plane textures of the last YUV frame, reused while its size stays the same.
struct YuvPlanes {
    width: u32,
    height: u32,
    y: wgpu::Texture,
    cb: wgpu::Texture,
    cr: wgpu::Texture,
    conversion: wgpu::Buffer,
    group: wgpu::BindGroup,
}

/// The YUV-to-RGB conversion for `yuv.wgsl`, as video players (OBS among them) convert: three
/// rows with `rgb = row · (Y, Cb, Cr, 1)` on the normalized samples, then the smallest and
/// largest Y, Cb, Cr the range allows.
fn yuv_conversion(matrix: YuvMatrix, full_range: bool) -> [[f32; 4]; 5] {
    let (kr, kb) = match matrix {
        YuvMatrix::Bt601 => (0.299, 0.114),
        YuvMatrix::Bt709 => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    // Y = Yn · ys + yo (0…1); C = Cn · cs + co (−0.5…0.5).
    let (ys, yo, cs) = if full_range {
        (1.0, 0.0, 1.0)
    } else {
        (255.0 / 219.0, -16.0 / 219.0, 255.0 / 224.0)
    };
    let co = -128.0 / 255.0 * cs;
    let row = |cb: f32, cr: f32| [ys, cb * cs, cr * cs, yo + (cb + cr) * co];
    let (min, max) = if full_range {
        ([0.0; 4], [1.0; 4])
    } else {
        let v = |n: f32| n / 255.0;
        (
            [v(16.0), v(16.0), v(16.0), 0.0],
            [v(235.0), v(240.0), v(240.0), 1.0],
        )
    };
    [
        row(0.0, 2.0 * (1.0 - kr)),
        row(-2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg),
        row(2.0 * (1.0 - kb), 0.0),
        min,
        max,
    ]
}

/// Pipelines used to prepare images.
struct Prep {
    copy: wgpu::RenderPipeline,
    downsample: wgpu::RenderPipeline,
    texture_layout: wgpu::BindGroupLayout,
}

/// Composites frame descriptions into output images on the GPU.
pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    prep: Prep,
    yuv: YuvPrep,
    yuv_planes: Option<YuvPlanes>,
    linear_sampler: wgpu::Sampler,
    mip_sampler: wgpu::Sampler,
    lut_sampler: wgpu::Sampler,
    black: Bound,
    white: Bound,
    empty_lut: wgpu::TextureView,
    bg_sharp: Option<Bound>,
    bg_blurred: Option<Bound>,
    screen: Option<MipChain>,
    params_buffer: wgpu::Buffer,
    cursor: Option<Bound>,
    camera: Option<Bound>,
    matte: Option<Bound>,
    lut: Option<(wgpu::TextureView, u32)>,
    overlay: Option<Bound>,
    device_art: Option<(Bound, Bound)>,
}

/// Number of mip levels for a chain down to 1 × 1.
pub fn mip_level_count(width: u32, height: u32) -> u32 {
    let (mut w, mut h, mut n) = (width.max(1), height.max(1), 1);
    while w > 1 || h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        n += 1;
    }
    n
}

/// `max(|Δx|, |Δy|, |ΔmaxX|, |ΔmaxY|)` between two rects.
pub fn shift(a: Rect, b: Rect) -> f64 {
    (a.x - b.x)
        .abs()
        .max((a.y - b.y).abs())
        .max((a.max_x() - b.max_x()).abs())
        .max((a.max_y() - b.max_y()).abs())
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    fragment: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_fullscreen"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn texture_entry(binding: u32, dim: wgpu::TextureViewDimension) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: dim,
            multisampled: false,
        },
        count: None,
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn sampler(device: &wgpu::Device, mip: wgpu::MipmapFilterMode) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: None,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: mip,
        ..Default::default()
    })
}

fn extent(width: u32, height: u32, depth: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: depth,
    }
}

fn level_view(texture: &wgpu::Texture, level: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        base_mip_level: level,
        mip_level_count: Some(1),
        ..Default::default()
    })
}

impl Compositor {
    /// Creates a compositor on an existing device and queue.
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let main_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compositor"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compositor.wgsl").into()),
        });
        let prep_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prepare"),
            source: wgpu::ShaderSource::Wgsl(include_str!("prepare.wgsl").into()),
        });

        use wgpu::TextureViewDimension::{D2, D3};
        let mut entries = vec![
            uniform_entry(0),
            sampler_entry(1),
            sampler_entry(2),
            sampler_entry(3),
        ];
        for binding in 4..=14 {
            entries.push(texture_entry(binding, if binding == 11 { D3 } else { D2 }));
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("compositor"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("compositor"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = fullscreen_pipeline(
            &device,
            &main_module,
            &pipeline_layout,
            "fs_main",
            OUTPUT_FORMAT,
        );

        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prepare texture"),
            entries: &[texture_entry(0, D2), sampler_entry(2)],
        });
        let texture_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prepare texture"),
            bind_group_layouts: &[Some(&texture_layout)],
            immediate_size: 0,
        });
        let prep = Prep {
            copy: fullscreen_pipeline(&device, &prep_module, &texture_pl, "fs_copy", IMAGE_FORMAT),
            downsample: fullscreen_pipeline(
                &device,
                &prep_module,
                &texture_pl,
                "fs_downsample",
                IMAGE_FORMAT,
            ),
            texture_layout,
        };

        let yuv_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv"),
            source: wgpu::ShaderSource::Wgsl(include_str!("yuv.wgsl").into()),
        });
        let yuv_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv"),
            entries: &[
                texture_entry(0, D2),
                texture_entry(1, D2),
                texture_entry(2, D2),
                sampler_entry(3),
                uniform_entry(4),
            ],
        });
        let yuv_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv"),
            bind_group_layouts: &[Some(&yuv_layout)],
            immediate_size: 0,
        });
        let yuv = YuvPrep {
            pipeline: fullscreen_pipeline(&device, &yuv_module, &yuv_pl, "fs_yuv", IMAGE_FORMAT),
            layout: yuv_layout,
            sampler: sampler(&device, wgpu::MipmapFilterMode::Nearest),
        };

        let linear_sampler = sampler(&device, wgpu::MipmapFilterMode::Nearest);
        let mip_sampler = sampler(&device, wgpu::MipmapFilterMode::Linear);
        let lut_sampler = sampler(&device, wgpu::MipmapFilterMode::Nearest);

        let solid = |rgba: [u8; 4]| -> Bound {
            let texture = device.create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("solid"),
                    size: extent(1, 1, 1),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: IMAGE_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &rgba,
            );
            Bound::owned(texture, 1, 1)
        };
        let black = solid([0, 0, 0, 255]);
        let white = solid([255, 255, 255, 255]);
        let empty_lut = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("empty lut"),
                    size: extent(1, 1, 1),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D3,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[0, 0, 0, 255],
            )
            .create_view(&Default::default());

        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compositor params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            device,
            queue,
            pipeline,
            layout,
            prep,
            yuv,
            yuv_planes: None,
            linear_sampler,
            mip_sampler,
            lut_sampler,
            black,
            white,
            empty_lut,
            bg_sharp: None,
            bg_blurred: None,
            screen: None,
            params_buffer,
            cursor: None,
            camera: None,
            matte: None,
            lut: None,
            overlay: None,
            device_art: None,
        }
    }

    /// Creates a compositor on a newly created headless device (no window or surface).
    pub fn new_headless() -> Result<Self, CompositorError> {
        // Vulkan, Metal or DX12 only (override with `WGPU_BACKEND`): the OpenGL backend renders
        // the compositor wrongly on some drivers (Parallels' virgl, for one).
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| CompositorError::NoAdapter(e.to_string()))?;
        // The adapter's own limits: the defaults cap textures at 8192 px, below what large
        // captures and exports need.
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("screenshark compositor"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| CompositorError::Device(e.to_string()))?;
        Ok(Self::new(device, queue))
    }

    /// The device the compositor renders with.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The queue the compositor submits to.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    // -----------------------------------------------------------------------------------------
    // Input checks
    //
    // The setters treat bad sizes as programming errors and panic. Hosts that take images from
    // outside (bindings, decoders) check them here first.

    /// Whether a `width × height` 2D texture fits this device.
    pub fn check_size(&self, what: &str, width: u32, height: u32) -> Result<(), CompositorError> {
        let max = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(CompositorError::InvalidInput(format!(
                "{what} is {width}×{height}; each side must be 1…{max}"
            )));
        }
        Ok(())
    }

    /// Whether `image` fits this device and holds exactly `width × height × 4` bytes.
    pub fn check_image(&self, what: &str, image: &ImageData) -> Result<(), CompositorError> {
        self.check_size(what, image.width, image.height)?;
        let expected = image.width as usize * image.height as usize * 4;
        if image.bytes.len() != expected {
            return Err(CompositorError::InvalidInput(format!(
                "{what} has {} bytes; {}×{} BGRA needs {expected}",
                image.bytes.len(),
                image.width,
                image.height
            )));
        }
        Ok(())
    }

    /// Whether `matte` fits this device and holds exactly `width × height` bytes.
    pub fn check_matte(&self, matte: &MatteData) -> Result<(), CompositorError> {
        self.check_size("matte", matte.width, matte.height)?;
        let expected = matte.width as usize * matte.height as usize;
        if matte.bytes.len() != expected {
            return Err(CompositorError::InvalidInput(format!(
                "matte has {} bytes; {}×{} needs {expected}",
                matte.bytes.len(),
                matte.width,
                matte.height
            )));
        }
        Ok(())
    }

    /// Whether `frame` fits this device and its planes hold all their rows.
    pub fn check_yuv(&self, what: &str, frame: &YuvData) -> Result<(), CompositorError> {
        self.check_size(what, frame.width, frame.height)?;
        let (cw, ch) = frame.chroma_size();
        let plane = |name: &str, bytes: &[u8], stride: u32, w: u32, h: u32| {
            let needed = stride as usize * (h as usize - 1) + w as usize;
            if stride < w || bytes.len() < needed {
                return Err(CompositorError::InvalidInput(format!(
                    "{what}'s {name} plane has {} bytes in rows of {stride}; {w}×{h} needs {needed}",
                    bytes.len()
                )));
            }
            Ok(())
        };
        plane("luma", frame.y, frame.y_stride, frame.width, frame.height)?;
        plane("Cb", frame.cb, frame.chroma_stride, cw, ch)?;
        plane("Cr", frame.cr, frame.chroma_stride, cw, ch)
    }

    /// Whether `lut` fits this device and holds exactly `size³` RGBA entries.
    pub fn check_lut(&self, lut: &LutData) -> Result<(), CompositorError> {
        let max = self.device.limits().max_texture_dimension_3d;
        let n = lut.size;
        if n == 0 || n > max {
            return Err(CompositorError::InvalidInput(format!(
                "LUT size is {n}; it must be 1…{max}"
            )));
        }
        let expected = (n as usize).pow(3) * 4;
        if lut.rgba.len() != expected {
            return Err(CompositorError::InvalidInput(format!(
                "LUT has {} bytes; size {n} needs {expected}",
                lut.rgba.len()
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Image upload and preparation

    fn create_image(&self, label: &str, width: u32, height: u32, mips: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: extent(width.max(1), height.max(1), 1),
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: IMAGE_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    }

    fn write_level0(&self, texture: &wgpu::Texture, image: &ImageData) {
        assert_eq!(
            image.bytes.len(),
            image.width as usize * image.height as usize * 4,
            "BGRA image must be tightly packed"
        );
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            image.bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: Some(image.height),
            },
            extent(image.width, image.height, 1),
        );
    }

    /// Writes `image` into `existing` if it is a compositor texture of the same size, otherwise
    /// into a new texture.
    fn upload(&self, label: &str, image: &ImageData, existing: Option<Bound>) -> Bound {
        let bound = Bound::reusable(existing, image.width, image.height, 1, IMAGE_FORMAT)
            .unwrap_or_else(|| {
                Bound::owned(
                    self.create_image(label, image.width, image.height, 1),
                    image.width,
                    image.height,
                )
            });
        if let Some(texture) = &bound.owned {
            self.write_level0(texture, image);
        }
        bound
    }

    fn run_pass(
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        bind_group: &wgpu::BindGroup,
        target: &wgpu::TextureView,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn texture_bind_group(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.prep.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        })
    }

    /// A mip chain for a `width × height` image: `existing` when it has that shape, else new.
    fn mip_chain(
        &self,
        label: &str,
        width: u32,
        height: u32,
        existing: Option<MipChain>,
    ) -> MipChain {
        let mips = mip_level_count(width, height);
        if let Some(chain) = existing
            && Bound::reusable(Some(chain.image.clone()), width, height, mips, IMAGE_FORMAT)
                .is_some()
        {
            return chain;
        }
        let texture = self.create_image(label, width, height, mips);
        let levels: Vec<wgpu::TextureView> = (0..mips).map(|l| level_view(&texture, l)).collect();
        let downsample_groups = levels[..levels.len() - 1]
            .iter()
            .map(|src| self.texture_bind_group(src))
            .collect();
        MipChain {
            image: Bound::owned(texture, width, height),
            levels,
            downsample_groups,
        }
    }

    /// Fills levels 1… of the chain from the level above (level 0 must already be filled).
    fn build_mips(&self, encoder: &mut wgpu::CommandEncoder, chain: &MipChain) {
        for (group, dst) in chain.downsample_groups.iter().zip(&chain.levels[1..]) {
            Self::run_pass(encoder, &self.prep.downsample, group, dst);
        }
    }

    fn upload_mipped(
        &self,
        label: &str,
        image: &ImageData,
        existing: Option<MipChain>,
    ) -> MipChain {
        let chain = self.mip_chain(label, image.width, image.height, existing);
        if let Some(texture) = &chain.image.owned {
            self.write_level0(texture, image);
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.build_mips(&mut encoder, &chain);
        self.queue.submit([encoder.finish()]);
        chain
    }

    /// Sets (or clears) the sharp and blurred backgrounds, both at output size.
    pub fn set_background(&mut self, sharp: Option<ImageData>, blurred: Option<ImageData>) {
        let (old_sharp, old_blurred) = (self.bg_sharp.take(), self.bg_blurred.take());
        self.bg_sharp = sharp.map(|i| self.upload("background", &i, old_sharp));
        self.bg_blurred = blurred.map(|i| self.upload("background blurred", &i, old_blurred));
    }

    /// Sets (or clears) the screen recording frame from bytes and builds its mip chain.
    pub fn set_screen(&mut self, image: Option<ImageData>) {
        let old = self.screen.take();
        self.screen = image.map(|i| self.upload_mipped("screen", &i, old));
    }

    /// Sets the screen frame from a texture view the host already has on this device. The
    /// compositor copies it on the GPU into its own mip chain (no CPU round trip). The chain is
    /// reused from frame to frame while the size stays the same.
    ///
    /// The view must be a filterable float 2D view of `width × height` texels.
    pub fn set_screen_view(&mut self, view: &wgpu::TextureView, width: u32, height: u32) {
        let old = self.screen.take();
        let chain = self.mip_chain("screen", width, height, old);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let bg = self.texture_bind_group(view);
        Self::run_pass(&mut encoder, &self.prep.copy, &bg, &chain.levels[0]);
        self.build_mips(&mut encoder, &chain);
        self.queue.submit([encoder.finish()]);
        self.screen = Some(chain);
    }

    /// Sets the screen frame from decoded YUV planes, converted to RGB on the GPU into the
    /// screen's mip chain: a third of the upload of BGRA bytes, and no conversion on the CPU.
    /// Check the frame with [`check_yuv`](Self::check_yuv) first.
    pub fn set_screen_yuv(&mut self, frame: &YuvData) {
        let (w, h) = (frame.width, frame.height);
        let (cw, ch) = frame.chroma_size();
        let planes = match self.yuv_planes.take() {
            Some(p) if (p.width, p.height) == (w, h) => p,
            _ => self.yuv_planes(w, h),
        };
        let write = |texture: &wgpu::Texture, bytes: &[u8], stride: u32, w: u32, h: u32| {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(h),
                },
                extent(w, h, 1),
            );
        };
        write(&planes.y, frame.y, frame.y_stride, w, h);
        write(&planes.cb, frame.cb, frame.chroma_stride, cw, ch);
        write(&planes.cr, frame.cr, frame.chroma_stride, cw, ch);
        let rows = yuv_conversion(frame.matrix, frame.full_range);
        let bytes: Vec<u8> = rows
            .iter()
            .flatten()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        self.queue.write_buffer(&planes.conversion, 0, &bytes);

        let old = self.screen.take();
        let chain = self.mip_chain("screen", w, h, old);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        Self::run_pass(
            &mut encoder,
            &self.yuv.pipeline,
            &planes.group,
            &chain.levels[0],
        );
        self.build_mips(&mut encoder, &chain);
        self.queue.submit([encoder.finish()]);
        self.yuv_planes = Some(planes);
        self.screen = Some(chain);
    }

    /// New plane textures for `width × height` YUV 4:2:0 frames.
    fn yuv_planes(&self, width: u32, height: u32) -> YuvPlanes {
        let plane = |label: &str, w: u32, h: u32| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent(w, h, 1),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let (y, cb, cr) = (
            plane("screen luma", width, height),
            plane("screen Cb", cw, ch),
            plane("screen Cr", cw, ch),
        );
        let conversion = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv conversion"),
            size: std::mem::size_of::<[[f32; 4]; 5]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (yv, cbv, crv) = (view(&y), view(&cb), view(&cr));
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv"),
            layout: &self.yuv.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&yv),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&cbv),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&crv),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.yuv.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: conversion.as_entire_binding(),
                },
            ],
        });
        YuvPlanes {
            width,
            height,
            y,
            cb,
            cr,
            conversion,
            group,
        }
    }

    /// Sets (or clears) the cursor image (straight alpha).
    pub fn set_cursor(&mut self, image: Option<ImageData>) {
        let old = self.cursor.take();
        self.cursor = image.map(|i| self.upload("cursor", &i, old));
    }

    /// Sets (or clears) the camera frame from bytes.
    pub fn set_camera(&mut self, image: Option<ImageData>) {
        let old = self.camera.take();
        self.camera = image.map(|i| self.upload("camera", &i, old));
    }

    /// Samples a host texture view as the camera frame directly (zero-copy).
    ///
    /// The view must be a filterable float 2D view of `width × height` texels on this device.
    pub fn set_camera_view(&mut self, view: wgpu::TextureView, width: u32, height: u32) {
        self.camera = Some(Bound::external(view, width, height));
    }

    /// Sets (or clears) the person matte (one byte of coverage per camera pixel).
    pub fn set_matte(&mut self, matte: Option<MatteData>) {
        self.matte = matte.map(|m| {
            assert_eq!(
                m.bytes.len(),
                m.width as usize * m.height as usize,
                "matte must be one tightly packed byte per pixel"
            );
            let texture = self.device.create_texture_with_data(
                &self.queue,
                &wgpu::TextureDescriptor {
                    label: Some("matte"),
                    size: extent(m.width, m.height, 1),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                m.bytes,
            );
            Bound::owned(texture, m.width, m.height)
        });
    }

    /// Sets (or clears) the camera colour LUT.
    pub fn set_lut(&mut self, lut: Option<LutData>) {
        self.lut = lut.map(|l| {
            let n = l.size;
            assert_eq!(
                l.rgba.len(),
                (n as usize).pow(3) * 4,
                "LUT must hold size³ RGBA entries"
            );
            let texture = self.device.create_texture_with_data(
                &self.queue,
                &wgpu::TextureDescriptor {
                    label: Some("lut"),
                    size: extent(n, n, n),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D3,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                l.rgba,
            );
            (texture.create_view(&Default::default()), n)
        });
    }

    /// Sets (or clears) the premultiplied text overlay (output size).
    pub fn set_overlay(&mut self, image: Option<ImageData>) {
        let old = self.overlay.take();
        self.overlay = image.map(|i| self.upload("overlay", &i, old));
    }

    /// Samples a host texture view as the premultiplied overlay directly (zero-copy).
    ///
    /// The view must be a filterable float 2D view of `width × height` texels on this device.
    pub fn set_overlay_view(&mut self, view: wgpu::TextureView, width: u32, height: u32) {
        self.overlay = Some(Bound::external(view, width, height));
    }

    /// Sets (or clears) the device frame art and its shadow silhouette (both premultiplied);
    /// both get mip chains.
    pub fn set_device(&mut self, device: Option<(ImageData, ImageData)>) {
        self.device_art = device.map(|(art, silhouette)| {
            (
                self.upload_mipped("device art", &art, None).image,
                self.upload_mipped("device silhouette", &silhouette, None)
                    .image,
            )
        });
    }

    // -----------------------------------------------------------------------------------------
    // Rendering

    /// Renders `description` straight into a host render target: a `width × height` view of a
    /// texture with [`OUTPUT_FORMAT`] and `RENDER_ATTACHMENT` usage, on this device. The work is
    /// submitted to the queue before returning.
    pub fn render_into(
        &mut self,
        description: &FrameDescription,
        click_effect: ClickEffect,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        // Sensitive-data masks cover with their quarters' colours now (Screen Studio's), not a
        // blur of the screen, so the blurred screen isn't made for them.
        let params = Params::new(self.inputs(), description, click_effect, width, height);
        self.queue
            .write_buffer(&self.params_buffer, 0, bytemuck::bytes_of(&params));
        let uniform = &self.params_buffer;

        let or = |b: &Option<Bound>, fallback: &Bound| b.as_ref().unwrap_or(fallback).view.clone();
        let views = [
            or(&self.bg_sharp, &self.black),
            or(&self.bg_blurred, &self.black),
            self.screen
                .as_ref()
                .map_or_else(|| self.black.view.clone(), |c| c.image.view.clone()),
            // Binding 7: once the blurred screen for masks; now just the screen.
            self.screen
                .as_ref()
                .map_or_else(|| self.black.view.clone(), |c| c.image.view.clone()),
            or(&self.cursor, &self.black),
            or(&self.camera, &self.black),
            or(&self.matte, &self.white),
            self.lut
                .as_ref()
                .map_or_else(|| self.empty_lut.clone(), |(v, _)| v.clone()),
            or(&self.overlay, &self.black),
            self.device_art
                .as_ref()
                .map_or_else(|| self.black.view.clone(), |(a, _)| a.view.clone()),
            self.device_art
                .as_ref()
                .map_or_else(|| self.black.view.clone(), |(_, s)| s.view.clone()),
        ];
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&self.mip_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&self.lut_sampler),
            },
        ];
        for (i, v) in views.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: 4 + i as u32,
                resource: wgpu::BindingResource::TextureView(v),
            });
        }
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compositor"),
            layout: &self.layout,
            entries: &entries,
        });

        let mut encoder = self.device.create_command_encoder(&Default::default());
        Self::run_pass(&mut encoder, &self.pipeline, &bind_group, target);
        self.queue.submit([encoder.finish()]);
    }

    /// Renders `description` with the given click effect into a new `width × height` texture
    /// ([`OUTPUT_FORMAT`]; usable as a texture binding, copy source and render attachment).
    pub fn render(
        &mut self,
        description: &FrameDescription,
        click_effect: ClickEffect,
        width: u32,
        height: u32,
    ) -> wgpu::Texture {
        let output = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("composited frame"),
            size: extent(width, height, 1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.render_into(
            description,
            click_effect,
            &output.create_view(&Default::default()),
            width,
            height,
        );
        output
    }

    /// Reads an [`OUTPUT_FORMAT`] texture back as tightly packed BGRA bytes (blocking).
    pub fn read_bgra(&self, texture: &wgpu::Texture) -> Result<Vec<u8>, CompositorError> {
        let (w, h) = (texture.width(), texture.height());
        let row = w * 4;
        let padded =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(h),
                },
            },
            extent(w, h, 1),
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| CompositorError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| CompositorError::Readback(e.to_string()))?
            .map_err(|e| CompositorError::Readback(e.to_string()))?;
        let mut out = Vec::with_capacity((row * h) as usize);
        {
            let mapped = buffer
                .get_mapped_range(..)
                .map_err(|e| CompositorError::Readback(e.to_string()))?;
            for y in 0..h as usize {
                let start = y * padded as usize;
                out.extend_from_slice(&mapped[start..start + row as usize]);
            }
        }
        buffer.unmap();
        Ok(out)
    }

    /// Renders and reads back in one call.
    pub fn render_bgra(
        &mut self,
        description: &FrameDescription,
        click_effect: ClickEffect,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, CompositorError> {
        let texture = self.render(description, click_effect, width, height);
        self.read_bgra(&texture)
    }

    fn inputs(&self) -> Inputs {
        Inputs {
            has_screen: self.screen.is_some(),
            has_cursor: self.cursor.is_some(),
            camera_size: self.camera.as_ref().map(|c| (c.width, c.height)),
            lut_size: self.lut.as_ref().map(|(_, n)| *n),
            has_overlay: self.overlay.is_some(),
            silhouette_width: self.device_art.as_ref().map(|(_, s)| s.width),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_inputs() {
        let Ok(c) = Compositor::new_headless() else {
            return;
        };
        let bytes = [0u8; 16];
        let image = |width, height, n| ImageData {
            width,
            height,
            bytes: &bytes[..n],
        };
        assert!(c.check_image("test", &image(2, 2, 16)).is_ok());
        assert!(c.check_image("test", &image(2, 2, 15)).is_err());
        assert!(c.check_image("test", &image(0, 4, 0)).is_err());
        assert!(c.check_size("test", u32::MAX, 1).is_err());
        let matte = MatteData {
            width: 4,
            height: 4,
            bytes: &bytes,
        };
        assert!(c.check_matte(&matte).is_ok());
        assert!(c.check_matte(&MatteData { height: 5, ..matte }).is_err());
        let lut = LutData {
            size: 1,
            rgba: &bytes[..4],
        };
        assert!(c.check_lut(&lut).is_ok());
        assert!(c.check_lut(&LutData { size: 2, ..lut }).is_err());
        assert!(c.check_lut(&LutData { size: 0, ..lut }).is_err());
    }

    #[test]
    fn mip_counts() {
        assert_eq!(mip_level_count(1, 1), 1);
        assert_eq!(mip_level_count(640, 400), 10);
        assert_eq!(mip_level_count(63, 128), 8);
    }

    /// RGB (0–1) for 8-bit Y, Cb, Cr through the conversion, as `yuv.wgsl` computes it.
    fn convert(c: [[f32; 4]; 5], y: u8, cb: u8, cr: u8) -> [f32; 3] {
        let raw = [y, cb, cr].map(|s| f32::from(s) / 255.0);
        let v = [
            raw[0].clamp(c[3][0], c[4][0]),
            raw[1].clamp(c[3][1], c[4][1]),
            raw[2].clamp(c[3][2], c[4][2]),
            1.0,
        ];
        [c[0], c[1], c[2]].map(|r| r.iter().zip(v).map(|(a, b)| a * b).sum())
    }

    #[test]
    fn yuv_conversion_matches_the_standards() {
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01);
        let video = yuv_conversion(YuvMatrix::Bt709, false);
        assert!(near(convert(video, 16, 128, 128), [0.0; 3]));
        assert!(near(convert(video, 235, 128, 128), [1.0; 3]));
        // BT.709 video-range primaries.
        assert!(near(convert(video, 63, 102, 240), [1.0, 0.0, 0.0]));
        assert!(near(convert(video, 173, 42, 26), [0.0, 1.0, 0.0]));
        assert!(near(convert(video, 32, 240, 118), [0.0, 0.0, 1.0]));
        // Below black and above white in video range stay black and white.
        assert!(near(convert(video, 4, 128, 128), [0.0; 3]));
        assert!(near(convert(video, 250, 128, 128), [1.0; 3]));
        let full = yuv_conversion(YuvMatrix::Bt601, true);
        assert!(near(convert(full, 255, 128, 128), [1.0; 3]));
        assert!(near(convert(full, 76, 85, 255), [1.0, 0.0, 0.0]));
    }

    #[test]
    fn yuv_frames_convert_on_the_gpu() {
        let Ok(mut c) = Compositor::new_headless() else {
            return;
        };
        // Odd sizes and padded rows, as decoders hand them over; luma varies (beyond the video
        // range too), chroma doesn't (so filtering and siting can't move the expected values).
        let (w, h, stride, chroma_stride) = (33u32, 17u32, 48u32, 32u32);
        let y: Vec<u8> = (0..stride * h)
            .map(|i| (16 + (i % stride) * 6) as u8)
            .collect();
        let cb = vec![90u8; (chroma_stride * h.div_ceil(2)) as usize];
        let cr = vec![200u8; (chroma_stride * h.div_ceil(2)) as usize];
        let frame = YuvData {
            width: w,
            height: h,
            y: &y,
            y_stride: stride,
            cb: &cb,
            cr: &cr,
            chroma_stride,
            matrix: YuvMatrix::Bt709,
            full_range: false,
        };
        c.check_yuv("test", &frame).unwrap();
        c.set_screen_yuv(&frame);

        // The same pass into a texture that can be read back.
        let target = c.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent(w, h, 1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: IMAGE_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let planes = c.yuv_planes.as_ref().unwrap();
        let mut encoder = c.device.create_command_encoder(&Default::default());
        let view = target.create_view(&Default::default());
        Compositor::run_pass(&mut encoder, &c.yuv.pipeline, &planes.group, &view);
        c.queue.submit([encoder.finish()]);
        let bgra = c.read_bgra(&target).unwrap();

        let rows = yuv_conversion(YuvMatrix::Bt709, false);
        for py in 0..h {
            for px in 0..w {
                let luma = y[(py * stride + px) as usize];
                let want =
                    convert(rows, luma, 90, 200).map(|v| (v.clamp(0.0, 1.0) * 255.0).round());
                let i = ((py * w + px) * 4) as usize;
                let got = [bgra[i + 2], bgra[i + 1], bgra[i]].map(f32::from);
                for (g, e) in got.iter().zip(want) {
                    assert!(
                        (g - e).abs() <= 1.0,
                        "({px}, {py}): got {got:?}, expected {want:?}"
                    );
                }
            }
        }
    }
}
