//! Output frames for encoders, as OBS and HandBrake hand them over: composited, converted to
//! YUV 4:2:0 on the GPU, and read back through a ring of buffers. The CPU composes the next
//! frames while the GPU draws and copies earlier ones, reading 1.5 bytes a pixel instead of 4,
//! and nothing is allocated per frame.

use std::collections::VecDeque;
use std::sync::mpsc;

use screenshark_core::{ClickEffect, FrameDescription};

use super::{
    Compositor, CompositorError, OUTPUT_FORMAT, YuvMatrix, extent, fullscreen_pipeline,
    texture_entry, uniform_entry,
};

/// The RGB-to-YUV rows for `to_yuv.wgsl` (`sample = row.xyz · rgb + row.w`): Y, Cb, Cr in
/// `matrix`, video range unless `full_range`.
pub(crate) fn rgb_to_yuv(matrix: YuvMatrix, full_range: bool) -> [[f32; 4]; 3] {
    let (kr, kb) = match matrix {
        YuvMatrix::Bt601 => (0.299, 0.114),
        YuvMatrix::Bt709 => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    // Y 0…1 and C −0.5…0.5 to the stored range.
    let (ys, yo, cs) = if full_range {
        (1.0, 0.0, 1.0)
    } else {
        (219.0 / 255.0, 16.0 / 255.0, 224.0 / 255.0)
    };
    let co = 128.0 / 255.0;
    let cb = cs / (2.0 * (1.0 - kb));
    let cr = cs / (2.0 * (1.0 - kr));
    [
        [kr * ys, kg * ys, kb * ys, yo],
        [-kr * cb, -kg * cb, (1.0 - kb) * cb, co],
        [(1.0 - kr) * cr, -kg * cr, -kb * cr, co],
    ]
}

/// One frame's GPU resources.
struct Slot {
    /// Rendered into through `rgb` (tests write it directly).
    #[cfg_attr(not(test), allow(dead_code))]
    rgb_texture: wgpu::Texture,
    rgb: wgpu::TextureView,
    y: wgpu::Texture,
    cb: wgpu::Texture,
    cr: wgpu::Texture,
    group: wgpu::BindGroup,
    buffer: wgpu::Buffer,
    /// While in flight: its submission, the map's result, and the caller's tag.
    pending: Option<(
        wgpu::SubmissionIndex,
        mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
        u64,
    )>,
}

/// Bytes per row in the readback buffer (copies need 256-byte rows).
fn padded(bytes: u32) -> u32 {
    bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
}

/// Renders frames into a ring of `depth` slots and reads them back as YUV 4:2:0.
pub struct YuvReadback {
    width: u32,
    height: u32,
    luma: wgpu::RenderPipeline,
    chroma: wgpu::RenderPipeline,
    slots: Vec<Slot>,
    /// Slots in flight, oldest first.
    flight: VecDeque<usize>,
    next: usize,
}

impl YuvReadback {
    /// A ring of `depth` frames of `width × height` (even sizes, as encoders want), converted
    /// with `matrix` into video range (or full range).
    pub fn new(
        compositor: &Compositor,
        width: u32,
        height: u32,
        depth: usize,
        matrix: YuvMatrix,
        full_range: bool,
    ) -> Self {
        let device = compositor.device();
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("to yuv"),
            source: wgpu::ShaderSource::Wgsl(include_str!("to_yuv.wgsl").into()),
        });
        use wgpu::TextureViewDimension::D2;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("to yuv"),
            entries: &[texture_entry(0, D2), uniform_entry(1)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("to yuv"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let luma = fullscreen_pipeline(
            device,
            &module,
            &pipeline_layout,
            "fs_luma",
            wgpu::TextureFormat::R8Unorm,
        );
        let target = Some(wgpu::ColorTargetState {
            format: wgpu::TextureFormat::R8Unorm,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        });
        let chroma = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fs_chroma"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_fullscreen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_chroma"),
                compilation_options: Default::default(),
                targets: &[target.clone(), target],
            }),
            multiview_mask: None,
            cache: None,
        });

        let rows = rgb_to_yuv(matrix, full_range);
        let bytes: Vec<u8> = rows
            .iter()
            .flatten()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        let conversion = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("to yuv conversion"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        compositor.queue().write_buffer(&conversion, 0, &bytes);

        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let buffer_size = u64::from(padded(width)) * u64::from(height)
            + 2 * u64::from(padded(cw)) * u64::from(ch);
        let texture = |label: &str, w: u32, h: u32, format: wgpu::TextureFormat, sampled: bool| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent(w, h, 1),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | if sampled {
                        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
                    } else {
                        wgpu::TextureUsages::COPY_SRC
                    },
                view_formats: &[],
            })
        };
        let slots = (0..depth.max(1))
            .map(|_| {
                let rgb_texture = texture("output frame", width, height, OUTPUT_FORMAT, true);
                let rgb = rgb_texture.create_view(&Default::default());
                let r8 = wgpu::TextureFormat::R8Unorm;
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("to yuv"),
                    layout: &layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&rgb),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: conversion.as_entire_binding(),
                        },
                    ],
                });
                Slot {
                    rgb_texture,
                    rgb,
                    y: texture("output luma", width, height, r8, false),
                    cb: texture("output Cb", cw, ch, r8, false),
                    cr: texture("output Cr", cw, ch, r8, false),
                    group,
                    buffer: device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("output readback"),
                        size: buffer_size,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    }),
                    pending: None,
                }
            })
            .collect();
        Self {
            width,
            height,
            luma,
            chroma,
            slots,
            flight: VecDeque::new(),
            next: 0,
        }
    }

    /// Bytes in one frame: the planes tightly packed, Y then Cb then Cr.
    pub fn frame_len(&self) -> usize {
        let (cw, ch) = (self.width.div_ceil(2), self.height.div_ceil(2));
        (self.width * self.height + 2 * cw * ch) as usize
    }

    /// Whether every slot is in flight: [`pop`](Self::pop) one before the next push.
    pub fn is_full(&self) -> bool {
        self.flight.len() == self.slots.len()
    }

    /// Renders `description` and starts reading it back, remembered by `tag`. The ring must not
    /// be full.
    pub fn push(
        &mut self,
        compositor: &mut Compositor,
        description: &FrameDescription,
        click_effect: ClickEffect,
        tag: u64,
    ) {
        let index = self.claim();
        let (w, h) = (self.width, self.height);
        compositor.render_into(description, click_effect, &self.slots[index].rgb, w, h);
        self.read(compositor, index, tag);
    }

    /// The next free slot. The ring must not be full.
    fn claim(&mut self) -> usize {
        assert!(!self.is_full(), "pop a frame before pushing another");
        let index = self.next;
        self.next = (self.next + 1) % self.slots.len();
        index
    }

    /// Converts slot `index`'s frame to YUV and starts reading it back.
    fn read(&mut self, compositor: &Compositor, index: usize, tag: u64) {
        let (w, h) = (self.width, self.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let slot = &mut self.slots[index];
        let device = compositor.device();
        let mut encoder = device.create_command_encoder(&Default::default());
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        fn attachment(v: &wgpu::TextureView) -> Option<wgpu::RenderPassColorAttachment<'_>> {
            Some(wgpu::RenderPassColorAttachment {
                view: v,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })
        }
        let (y, cb, cr) = (view(&slot.y), view(&slot.cb), view(&slot.cr));
        for (pipeline, targets) in [
            (&self.luma, vec![attachment(&y)]),
            (&self.chroma, vec![attachment(&cb), attachment(&cr)]),
        ] {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &targets,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &slot.group, &[]);
            pass.draw(0..3, 0..1);
        }
        let mut offset = 0u64;
        for (texture, pw, ph) in [(&slot.y, w, h), (&slot.cb, cw, ch), (&slot.cr, cw, ch)] {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &slot.buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(padded(pw)),
                        rows_per_image: Some(ph),
                    },
                },
                extent(pw, ph, 1),
            );
            offset += u64::from(padded(pw)) * u64::from(ph);
        }
        let submission = compositor.queue().submit([encoder.finish()]);
        let (tx, rx) = mpsc::channel();
        slot.buffer.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        slot.pending = Some((submission, rx, tag));
        self.flight.push_back(index);
    }

    /// Waits for the oldest frame in flight and writes it to `out` (replacing its contents) as
    /// tightly packed YUV 4:2:0; returns its tag, or `None` if nothing is in flight.
    pub fn pop(
        &mut self,
        compositor: &Compositor,
        out: &mut Vec<u8>,
    ) -> Result<Option<u64>, CompositorError> {
        let Some(index) = self.flight.pop_front() else {
            return Ok(None);
        };
        let (w, h) = (self.width, self.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let len = self.frame_len();
        let slot = &mut self.slots[index];
        let Some((submission, mapped, tag)) = slot.pending.take() else {
            return Ok(None);
        };
        let error = |e: &dyn std::fmt::Display| CompositorError::Readback(e.to_string());
        compositor
            .device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|e| error(&e))?;
        mapped
            .recv()
            .map_err(|e| error(&e))?
            .map_err(|e| error(&e))?;
        out.clear();
        out.reserve(len);
        {
            let data = slot.buffer.get_mapped_range(..).map_err(|e| error(&e))?;
            let mut offset = 0usize;
            for (pw, ph) in [(w, h), (cw, ch), (cw, ch)] {
                let stride = padded(pw) as usize;
                for row in 0..ph as usize {
                    let start = offset + row * stride;
                    out.extend_from_slice(&data[start..start + pw as usize]);
                }
                offset += stride * ph as usize;
            }
        }
        slot.buffer.unmap();
        Ok(Some(tag))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `bgra` into slot `index`'s output frame, as rendering would.
    fn fill(r: &YuvReadback, c: &Compositor, index: usize, bgra: &[u8]) {
        c.queue().write_texture(
            r.slots[index].rgb_texture.as_image_copy(),
            bgra,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(r.width * 4),
                rows_per_image: Some(r.height),
            },
            extent(r.width, r.height, 1),
        );
    }

    /// What `to_yuv.wgsl` computes, in double precision: luma per pixel, chroma left-sited.
    fn reference(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
        let rows = rgb_to_yuv(YuvMatrix::Bt709, false);
        let rgb = |x: usize, y: usize| {
            let p = &bgra[(y * w + x) * 4..];
            [p[2], p[1], p[0]].map(|v| f64::from(v) / 255.0)
        };
        let sample = |row: [f32; 4], c: [f64; 3]| {
            let v = f64::from(row[0]) * c[0]
                + f64::from(row[1]) * c[1]
                + f64::from(row[2]) * c[2]
                + f64::from(row[3]);
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        let mut out: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| sample(rows[0], rgb(x, y)))
            .collect();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut cb = Vec::new();
        let mut cr = Vec::new();
        for j in 0..ch {
            for i in 0..cw {
                let mut sum = [0.0; 3];
                for dy in 0..2 {
                    let y = (j * 2 + dy).min(h - 1);
                    let cx = i * 2;
                    for (x, weight) in [
                        (cx.saturating_sub(1), 1.0),
                        (cx.min(w - 1), 2.0),
                        ((cx + 1).min(w - 1), 1.0),
                    ] {
                        let c = rgb(x, y);
                        for k in 0..3 {
                            sum[k] += c[k] * weight;
                        }
                    }
                }
                let avg = sum.map(|s| s / 8.0);
                cb.push(sample(rows[1], avg));
                cr.push(sample(rows[2], avg));
            }
        }
        out.extend(cb);
        out.extend(cr);
        out
    }

    #[test]
    fn frames_come_back_as_yuv_in_order() {
        let Ok(c) = Compositor::new_headless() else {
            return;
        };
        // Odd height and a width that pads its rows, with colour edges and gradients.
        let (w, h) = (70usize, 37usize);
        let mut r = YuvReadback::new(&c, w as u32, h as u32, 2, YuvMatrix::Bt709, false);
        let frame = |seed: usize| -> Vec<u8> {
            (0..w * h)
                .flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    [
                        (x * 3 + seed) as u8,
                        (y * 7) as u8,
                        ((x ^ y) * 5) as u8,
                        255,
                    ]
                })
                .collect()
        };
        let mut out = Vec::new();
        let push = |r: &mut YuvReadback, tag: u64, seed: usize| {
            let index = r.claim();
            fill(r, &c, index, &frame(seed));
            r.read(&c, index, tag);
        };
        push(&mut r, 10, 0);
        push(&mut r, 11, 40);
        // Two in flight fill the ring: the oldest comes out first.
        assert!(r.is_full());
        assert_eq!(r.pop(&c, &mut out).unwrap(), Some(10));
        check(&out, &frame(0), w, h);
        push(&mut r, 12, 90);
        assert_eq!(r.pop(&c, &mut out).unwrap(), Some(11));
        check(&out, &frame(40), w, h);
        assert_eq!(r.pop(&c, &mut out).unwrap(), Some(12));
        check(&out, &frame(90), w, h);
        assert_eq!(r.pop(&c, &mut out).unwrap(), None);
        assert_eq!(r.frame_len(), w * h + 2 * 35 * 19);
    }

    fn check(got: &[u8], bgra: &[u8], w: usize, h: usize) {
        let want = reference(bgra, w, h);
        assert_eq!(got.len(), want.len());
        for (i, (g, e)) in got.iter().zip(&want).enumerate() {
            assert!(g.abs_diff(*e) <= 1, "sample {i}: got {g}, expected {e}");
        }
    }

    #[test]
    fn video_range_bt709_primaries() {
        let rows = rgb_to_yuv(YuvMatrix::Bt709, false);
        let yuv = |rgb: [f32; 3]| {
            rows.map(|r| ((r[0] * rgb[0] + r[1] * rgb[1] + r[2] * rgb[2] + r[3]) * 255.0).round())
        };
        assert_eq!(yuv([0.0; 3]), [16.0, 128.0, 128.0]);
        assert_eq!(yuv([1.0; 3]), [235.0, 128.0, 128.0]);
        assert_eq!(yuv([1.0, 0.0, 0.0]), [63.0, 102.0, 240.0]);
        assert_eq!(yuv([0.0, 0.0, 1.0]), [32.0, 240.0, 118.0]);
    }
}
