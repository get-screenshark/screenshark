//! The editor's preview, frame after frame as playback asks for it: `cargo run --release -p
//! screenshark-media-ffmpeg --example preview_bench -- <project> [frames] [--bgra]
//! [--height N]`. Times composing (decoding and uploading the screen), rendering and reading
//! the frame back. `--bgra` converts decoded frames on the CPU, as before the GPU path.

use std::time::{Duration, Instant};

use screenshark_core::ProjectPackage;
use screenshark_media::{
    Assets, ExportSettings, Frame, FrameComposer, MediaError, OwnedFrames, PackageAssets,
    VideoDecoder, scene_from_package,
};
use screenshark_media_ffmpeg::FfmpegDecoder;
use screenshark_raster::text::TextRenderer;
use screenshark_render::Compositor;

/// A decoder that only hands over BGRA frames (the CPU conversion).
struct BgraOnly(FfmpegDecoder);

impl VideoDecoder for BgraOnly {
    fn size(&self) -> (u32, u32) {
        self.0.size()
    }

    fn frame_at(&mut self, t: f64) -> Result<Option<Frame<'_>>, MediaError> {
        self.0.frame_at(t)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().expect("a project folder (.studiorec)");
    let frames: usize = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(180);
    let bgra = args.iter().any(|a| a == "--bgra");
    let height: u32 = args
        .iter()
        .position(|a| a == "--height")
        .and_then(|i| args.get(i + 1)?.parse().ok())
        .unwrap_or(720);

    let package = ProjectPackage::new(path);
    let project = package.load_project().expect("project");
    let ms = |since: Instant| since.elapsed().as_secs_f64() * 1000.0;
    // What the preview does on each edit: the scene, the assets, the compositor's inputs. The
    // first time is opening the project; the second, an edit.
    for round in ["open", "edit"] {
        let a = Instant::now();
        let mut text = TextRenderer::new();
        let fonts = ms(a);
        let (scene, meta) = scene_from_package(&package, &project, &mut text).expect("scene");
        let cursors = package.load_cursors(&meta).unwrap_or_default();
        let a = Instant::now();
        let mut assets = PackageAssets::new(
            &package,
            &meta,
            &cursors,
            &project,
            scene.stage_size(),
            None,
        );
        let made_assets = ms(a);
        let mut compositor = Compositor::new_headless().expect("GPU");
        let (w, h) = ExportSettings {
            resolution: height,
            ..ExportSettings::default()
        }
        .output_size(&scene);
        let a = Instant::now();
        FrameComposer::new(&mut assets as &mut dyn Assets, &mut compositor, w, h)
            .expect("composer");
        println!(
            "{round}: fonts {fonts:.0} ms, assets {made_assets:.0} ms, background + inputs {:.0} ms",
            ms(a)
        );
    }
    let a = Instant::now();
    let mut text = TextRenderer::new();
    let fonts = ms(a);
    let a = Instant::now();
    let (scene, meta) = scene_from_package(&package, &project, &mut text).expect("scene");
    let built = ms(a);
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let a = Instant::now();
    let mut assets = PackageAssets::new(
        &package,
        &meta,
        &cursors,
        &project,
        scene.stage_size(),
        None,
    );
    let made_assets = ms(a);
    let mut compositor = Compositor::new_headless().expect("GPU");
    let (w, h) = ExportSettings {
        resolution: height,
        ..ExportSettings::default()
    }
    .output_size(&scene);
    let a = Instant::now();
    let mut composer = FrameComposer::new(&mut assets as &mut dyn Assets, &mut compositor, w, h)
        .expect("composer");
    let set_up = ms(a);
    println!(
        "per edit: fonts {fonts:.0} ms, scene {built:.0} ms, assets {made_assets:.0} ms, \
         background + inputs {set_up:.0} ms"
    );
    let file = package.recording_folder().join(&meta.screen_file);
    let decoder = FfmpegDecoder::open(&file).expect("decoder");
    let (sw, sh) = decoder.size();
    let mut screen = if bgra {
        OwnedFrames::new(Box::new(BgraOnly(decoder)))
    } else {
        OwnedFrames::new(Box::new(decoder))
    };
    let effect = scene.inputs().project.style.cursor.click_effect;
    println!(
        "screen {sw}×{sh} → preview {w}×{h}, {} path, {frames} frames at 60 fps",
        if bgra { "CPU BGRA" } else { "GPU YUV" }
    );

    let (mut compose, mut render, mut read) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let start = Instant::now();
    for i in 0..frames {
        let t = (i as f64 / 60.0).min(scene.duration());
        let a = Instant::now();
        let d = composer
            .compose(&scene, t, &mut screen, None, &mut assets, &mut compositor)
            .expect("compose");
        let b = Instant::now();
        let texture = compositor.render(&d, effect, w, h);
        let c = Instant::now();
        compositor.read_bgra(&texture).expect("read back");
        let e = Instant::now();
        compose += b - a;
        render += c - b;
        read += e - c;
    }
    let total = start.elapsed();
    let per = |d: Duration| d.as_secs_f64() * 1000.0 / frames as f64;
    println!("compose (decode + upload): {:6.2} ms/frame", per(compose));
    println!("render:                    {:6.2} ms/frame", per(render));
    println!("read back (waits for GPU): {:6.2} ms/frame", per(read));
    println!(
        "total:                     {:6.2} ms/frame = {:.0} fps",
        per(total),
        frames as f64 / total.as_secs_f64()
    );
}
