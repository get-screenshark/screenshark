//! Frame-time benchmark: a 3840×2160 screen composited into a 1920×1080 output.
//!
//! `cargo run --release -p screenshark-render --example bench`
//!
//! Measures the host-texture path (`set_screen_view` + `render`) and the byte-upload path
//! (`set_screen` + `render`), each with and without blur masks. Every frame waits for the GPU.

use std::time::Instant;

use screenshark_core::{
    CameraDescription, ClickEffect, Color, CursorDescription, FrameDescription, Point, Rect, Size,
};
use screenshark_render::{Compositor, ImageData};

const SCREEN: (u32, u32) = (3840, 2160);
const OUTPUT: (u32, u32) = (1920, 1080);
const FRAMES: usize = 60;

fn pattern(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let c = ((x / 37 + y / 23 + seed) % 2) as u8;
            v.extend_from_slice(&[
                (x * 255 / w) as u8,
                if c == 1 { 200 } else { 40 },
                (y * 255 / h) as u8,
                255,
            ]);
        }
    }
    v
}

fn description(blur: bool, frame: usize) -> FrameDescription {
    // A slow pan: half a pixel per frame, so one motion-blur sample. With `BENCH_FAST_PAN` the
    // screen instead drifts away from a fixed previous rect, so most frames take many samples.
    let (x, previous_x) = if std::env::var_os("BENCH_FAST_PAN").is_some() {
        (96.0 + frame as f64 * 0.5, 95.0)
    } else {
        let x = 96.0 + (frame % 20) as f64 * 0.5;
        (x, x - 0.5)
    };
    let screen = Rect::new(x, 54.0, 1728.0, 972.0);
    FrameDescription {
        screen_rect: screen,
        previous_screen_rect: Rect::new(previous_x, 54.0, 1728.0, 972.0),
        background_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        previous_background_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        background_blur_mix: 0.0,
        corner_radius: 12.0,
        screen_opacity: 1.0,
        shadow_opacity: 0.3,
        shadow_blur: 160.0,
        shadow_offset: Point::new(12.0, 12.0),
        shadow_directional: true,
        shadow_direction: Point::new(0.7071, 0.7071),
        border_width: 0.0,
        border_offset: Point::new(0.0, 0.0),
        border_color: Color::new(1.0, 1.0, 1.0, 0.25),
        screen_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
        clicks: Vec::new(),
        blur_masks: if blur {
            vec![Rect::new(0.1, 0.1, 0.3, 0.2)]
        } else {
            Vec::new()
        },
        blur_opacity: vec![1.0],
        mask_radius: 16.0,
        highlight: None,
        highlight_opacity: 0.0,
        loupe_center: Point::new(960.0, 540.0),
        loupe_radius: 189.0,
        loupe_magnification: 2.0,
        loupe_amount: 0.0,
        device_insets: None,
        device_radius: 0.0,
        cursor: Some(CursorDescription {
            image_id: 0,
            hotspot: Point::new(0.5, 0.5),
            previous_hotspot: Point::new(0.5, 0.5),
            size: Size::new(0.01, 0.02),
            anchor: Point::new(0.1, 0.1),
            rotation: 0.0,
            opacity: 1.0,
            blur: 0.0,
            previous_scale: 1.0,
            previous_rotation: 0.0,
        }),
        camera: Some(CameraDescription {
            rect: Rect::new(1600.0, 760.0, 280.0, 280.0),
            corner_radius: 140.0,
            opacity: 1.0,
            mirror: false,
            shadow: 0.5,
            shadow_blur: 40.0,
            shadow_offset: Point::new(0.0, 10.0),
            cutout: 0.0,
            cutout_softness: 0.2,
            edge_inset: 0.0,
            focus: Point::new(0.5, 0.33),
            lut_intensity: 0.0,
            sharpen: 0.0,
            crop: Rect::new(0.0, 0.0, 1.0, 1.0),
        }),
        overlays: Vec::new(),
    }
}

fn main() {
    let mut c = Compositor::new_headless().expect("GPU adapter");
    let (ow, oh) = OUTPUT;
    let bg = pattern(ow, oh, 1);
    let overlay = vec![0u8; (ow * oh * 4) as usize];
    let image = |w, h, bytes| ImageData {
        width: w,
        height: h,
        bytes,
    };
    c.set_background(Some(image(ow, oh, &bg)), Some(image(ow, oh, &bg)));
    let cursor = pattern(36, 48, 2);
    c.set_cursor(Some(image(36, 48, &cursor)));
    let camera = pattern(1280, 720, 3);
    c.set_camera(Some(image(1280, 720, &camera)));

    let (sw, sh) = SCREEN;
    let frames: Vec<Vec<u8>> = (0..2).map(|i| pattern(sw, sh, i)).collect();
    let host: Vec<wgpu::TextureView> = frames
        .iter()
        .map(|bytes| {
            let t = c.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("host screen"),
                size: wgpu::Extent3d {
                    width: sw,
                    height: sh,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | if std::env::var_os("BENCH_NO_COPY_SRC").is_some() {
                        wgpu::TextureUsages::empty()
                    } else {
                        wgpu::TextureUsages::COPY_SRC
                    },
                view_formats: &[],
            });
            c.queue().write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &t,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(sw * 4),
                    rows_per_image: Some(sh),
                },
                wgpu::Extent3d {
                    width: sw,
                    height: sh,
                    depth_or_array_layers: 1,
                },
            );
            t.create_view(&Default::default())
        })
        .collect();
    let target = c.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("host target"),
        size: wgpu::Extent3d {
            width: ow,
            height: oh,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());

    let wait = |c: &Compositor| {
        c.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
    };
    for (path, blur) in [
        ("screen", false),
        ("overlay", false),
        ("render", false),
        ("view", false),
        ("view", true),
        ("view+into", false),
        ("view+into", true),
        ("bytes", false),
        ("bytes", true),
    ] {
        let run = |i: usize, c: &mut Compositor| {
            let d = description(blur, i);
            match path {
                "screen" => {
                    c.set_screen_view(&host[i % 2], sw, sh);
                    wait(c);
                    return;
                }
                "overlay" => {
                    c.set_overlay(Some(image(ow, oh, &overlay)));
                    wait(c);
                    return;
                }
                "render" => {
                    c.render_into(&d, ClickEffect::None, &target_view, ow, oh);
                    wait(c);
                    return;
                }
                _ => {}
            }
            match path {
                "bytes" => c.set_screen(Some(image(sw, sh, &frames[i % 2]))),
                _ => c.set_screen_view(&host[i % 2], sw, sh),
            }
            c.set_overlay(Some(image(ow, oh, &overlay)));
            if path == "view+into" {
                c.render_into(&d, ClickEffect::None, &target_view, ow, oh);
            } else {
                let _ = c.render(&d, ClickEffect::None, ow, oh);
            }
            wait(c);
        };
        for i in 0..5 {
            run(i, &mut c);
        }
        let start = Instant::now();
        for i in 0..FRAMES {
            run(i, &mut c);
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        println!(
            "{path:<10} blur_masks={blur:<5} {ms:7.2} ms/frame  ({}x{} screen -> {}x{})",
            sw, sh, ow, oh
        );
    }
}
