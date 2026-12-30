//! Exports a project package to MP4.
//!
//! ```sh
//! cargo run --release -p screenshark-media-ffmpeg --example export -- \
//!     "Name.studiorec" out.mp4 [--height 720] [--fps 60] [--quality social|studio|web|web-low] [--hevc] [--serial]
//! ```
//!
//! `--serial` exports frame by frame with BGRA readback, as before the pipelined export.

use std::path::PathBuf;
use std::time::Instant;

use screenshark_core::ProjectPackage;
use screenshark_media::{
    AudioDecoder, AudioMix, Codec, ExportSettings, Image, MediaError, PackageAssets, Quality,
    VideoDecoder, VideoEncoder, export_video, scene_from_package,
};

/// An encoder that only takes BGRA, so the export runs the serial path.
struct Serial(FfmpegEncoder);

impl VideoEncoder for Serial {
    fn push(&mut self, image: &Image, index: u64) -> Result<(), MediaError> {
        self.0.push(image, index)
    }

    fn push_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        self.0.push_audio(samples)
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        self.0.finish()
    }
}
use screenshark_media_ffmpeg::{FfmpegAudioDecoder, FfmpegDecoder, FfmpegEncoder};
use screenshark_raster::text::TextRenderer;
use screenshark_render::Compositor;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(package), Some(out)) = (args.next(), args.next()) else {
        eprintln!(
            "usage: export <package.studiorec> <out.mp4> [--height N] [--fps N] [--quality Q] [--hevc]"
        );
        std::process::exit(2);
    };
    let mut settings = ExportSettings::default();
    let mut serial = false;
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--height" => settings.resolution = value()?.parse()?,
            "--fps" => settings.frame_rate = value()?.parse()?,
            "--quality" => {
                settings.quality = match value()?.as_str() {
                    "studio" => Quality::Studio,
                    "social" => Quality::Social,
                    "web" => Quality::Web,
                    "web-low" => Quality::WebLow,
                    q => return Err(format!("unknown quality {q}").into()),
                }
            }
            "--hevc" => settings.codec = Codec::Hevc,
            "--serial" => serial = true,
            f => return Err(format!("unknown option {f}").into()),
        }
    }

    let package = ProjectPackage::new(PathBuf::from(package));
    let project = package.load_project()?;
    let (scene, meta) = scene_from_package(&package, &project, &mut TextRenderer::new())?;
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let mut assets = PackageAssets::new(
        &package,
        &meta,
        &cursors,
        &project,
        scene.stage_size(),
        None,
    );

    let screen_path = package.recording_folder().join(&meta.screen_file);
    let mut screen = FfmpegDecoder::open(&screen_path)?;
    let mut camera = match package.file(meta.camera_file.as_deref()) {
        Some(p) if p.exists() => Some(FfmpegDecoder::open(&p)?),
        _ => None,
    };
    let events = package.load_events(&meta).unwrap_or_default();
    let mut audio = AudioMix::new(
        &package,
        &project,
        &meta,
        &events,
        &mut |p| Ok(Box::new(FfmpegAudioDecoder::open(p)?) as Box<dyn AudioDecoder>),
        None,
    )?;
    let has_audio = !audio.is_silent();
    let encoder_settings = settings.encoder_settings(&scene, has_audio);
    let encoder = FfmpegEncoder::create(&PathBuf::from(&out), &encoder_settings)?;
    let mut encoder: Box<dyn VideoEncoder + Send> = if serial {
        Box::new(Serial(encoder))
    } else {
        Box::new(encoder)
    };
    let mut compositor = Compositor::new_headless()?;

    println!(
        "{}: {:.1}s → {}×{} @ {} fps, {:.1} Mbit/s{}",
        package.name(),
        scene.duration(),
        encoder_settings.width,
        encoder_settings.height,
        encoder_settings.frame_rate,
        encoder_settings.bitrate as f64 / 1e6,
        if has_audio { ", with audio" } else { "" }
    );
    let started = Instant::now();
    let mut last = 0;
    export_video(
        &scene,
        &mut screen,
        camera.as_mut().map(|c| c as &mut dyn VideoDecoder),
        has_audio.then_some(&mut audio),
        &mut assets,
        &mut compositor,
        encoder.as_mut(),
        &settings,
        &mut |p| {
            let pct = (p * 100.0) as u32;
            if pct >= last + 10 {
                last = pct;
                println!("{pct}%");
            }
            true
        },
    )?;
    let secs = started.elapsed().as_secs_f64();
    println!(
        "wrote {out} in {secs:.1}s ({:.1}× real time)",
        scene.duration() / secs
    );
    Ok(())
}
