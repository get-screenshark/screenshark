//! Exporting a project on a background thread, reporting progress: MP4 (H.264, HEVC or both),
//! GIF with one palette for the whole clip (as the Mac app makes them), and captions as .srt.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use screenshark_core::FrameDescription;
use screenshark_core::ProjectPackage;
use screenshark_core::captions;
use screenshark_core::gif::{BgraFrame, GifEncoder, Histogram, median_cut_palette};
use screenshark_core::model::ClickEffect;
use screenshark_core::timeline::Timeline;
use screenshark_media::audio::AudioDecoder;
use screenshark_media::{
    AudioMix, Codec, DecodedFrames, EncoderSettings, ExportSettings, FrameComposer, FrameSink,
    FrameSource, MediaError, PackageAssets, Quality, VideoDecoder, export_frames, export_video,
    scene_from_package,
};
use screenshark_media_ffmpeg::{FfmpegAudioDecoder, FfmpegDecoder, FfmpegEncoder};
use screenshark_raster::text::TextRenderer;
use screenshark_render::Compositor;
use sipper::{Straw, sipper};
use tokio::sync::mpsc;

use crate::paths;
use crate::prefs::{self, ExportPrefs, Format};

/// Exports the package at `package` (with the project as saved). Yields progress 0…1 and
/// returns the files written.
pub fn export(
    package: PathBuf,
    settings: ExportPrefs,
    cancel: Arc<AtomicBool>,
) -> impl Straw<Vec<PathBuf>, f32, String> {
    export_to(package, settings, cancel, None)
}

/// [`export`] to `destination` (a file the user chose) instead of the exports folder. With
/// both codecs, the HEVC file goes next to it.
pub fn export_to(
    package: PathBuf,
    settings: ExportPrefs,
    cancel: Arc<AtomicBool>,
    destination: Option<PathBuf>,
) -> impl Straw<Vec<PathBuf>, f32, String> {
    sipper(async move |mut progress| {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let job = tokio::task::spawn_blocking(move || {
            run(&package, &settings, destination.as_deref(), &cancel, &tx)
        });
        while let Some(fraction) = rx.recv().await {
            progress.send(fraction).await;
        }
        job.await.map_err(|e| e.to_string())?
    })
}

/// A free name in the exports folder (which it makes, if need be).
pub(crate) fn new_output(name: &str, ext: &str) -> PathBuf {
    let _ = std::fs::create_dir_all(paths::exports());
    output_path(name, ext)
}

/// Exports `project` as an MP4 to `out`, with `settings` (the share engine's way in).
pub(crate) fn mp4_file(
    package: &ProjectPackage,
    project: &screenshark_core::package::project::Project,
    settings: &ExportSettings,
    out: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    mp4(package, project, settings, out, cancel, progress).inspect_err(|_| {
        let _ = std::fs::remove_file(out);
    })
}

/// A free name in the exports folder.
fn output_path(name: &str, ext: &str) -> PathBuf {
    let dir = paths::exports();
    let mut path = dir.join(format!("{name}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{name} {n}.{ext}"));
        n += 1;
    }
    path
}

fn media_settings(p: &ExportPrefs, codec: Codec) -> ExportSettings {
    ExportSettings {
        resolution: p.resolution,
        frame_rate: p.frame_rate,
        quality: match p.quality {
            prefs::Quality::Studio => Quality::Studio,
            prefs::Quality::Social => Quality::Social,
            prefs::Quality::Web => Quality::Web,
            prefs::Quality::WebLow => Quality::WebLow,
        },
        codec,
        fragmented: false,
    }
}

/// `destination` with `suffix` added to its name and the extension set to `ext`.
fn chosen_path(destination: &Path, suffix: &str, ext: &str) -> PathBuf {
    // Only an export's own extension comes off ("v1.2 demo" keeps its dot).
    let named = destination
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("gif"));
    let stem = if named {
        destination.file_stem()
    } else {
        destination.file_name()
    }
    .map_or_else(|| "Recording".into(), |s| s.to_string_lossy().into_owned());
    destination.with_file_name(format!("{stem}{suffix}.{ext}"))
}

/// A scratch folder for an export started before its destination is chosen (beside the
/// exports, so moving the files out is a rename).
pub fn scratch_folder() -> std::io::Result<PathBuf> {
    let dir = paths::exports()
        .join(".exporting")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Moves files exported to `from` (and its companions: the HEVC copy, the captions) to the
/// destination chosen afterwards, `to`, named after it as an export straight there would be.
/// A file already there is replaced (the save panel asked).
pub fn move_exported(files: &[PathBuf], from: &Path, to: &Path) -> Result<Vec<PathBuf>, String> {
    let ext = from.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
    let from_stem = from.file_stem().map(|s| s.to_string_lossy().into_owned());
    let to_main = chosen_path(to, "", ext);
    let (Some(from_stem), Some(to_stem), Some(dir)) = (
        from_stem,
        to_main
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned()),
        to_main.parent(),
    ) else {
        return Err(format!("Can't save to {}", to.display()));
    };
    files
        .iter()
        .map(|file| {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().replacen(&from_stem, &to_stem, 1))
                .ok_or_else(|| format!("No file name in {}", file.display()))?;
            let target = dir.join(name);
            if target.exists() {
                std::fs::remove_file(&target).map_err(|e| e.to_string())?;
            }
            // Another volume: copy, then remove the scratch copy.
            if std::fs::rename(file, &target).is_err() {
                std::fs::copy(file, &target).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(file);
            }
            Ok(target)
        })
        .collect()
}

fn run(
    package: &Path,
    settings: &ExportPrefs,
    destination: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mpsc::UnboundedSender<f32>,
) -> Result<Vec<PathBuf>, String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let package = ProjectPackage::new(package);
    let project = package.load_project().map_err(|e| s(&e))?;
    let name = package.name();
    std::fs::create_dir_all(paths::exports()).map_err(|e| s(&e))?;
    let mut written = Vec::new();
    // About 200 updates in all: each one redraws the window.
    let mut last = -1.0f32;
    let mut report = |f: f32| {
        if f - last >= 0.005 || f >= 1.0 {
            last = f;
            let _ = progress.send(f);
        }
    };

    match settings.format {
        Format::Gif => {
            let out = destination
                .map_or_else(|| output_path(&name, "gif"), |d| chosen_path(d, "", "gif"));
            gif(&package, &project, settings, &out, cancel, &mut |f| {
                report(f);
            })?;
            written.push(out);
        }
        Format::Mp4 => {
            let codecs: Vec<(Codec, &str)> = match settings.codec {
                prefs::Codec::H264 => vec![(Codec::H264, "")],
                prefs::Codec::Hevc => vec![(Codec::Hevc, "")],
                prefs::Codec::Both => vec![(Codec::H264, ""), (Codec::Hevc, " (HEVC)")],
            };
            let n = codecs.len() as f32;
            for (i, (codec, suffix)) in codecs.into_iter().enumerate() {
                let out = destination.map_or_else(
                    || output_path(&format!("{name}{suffix}"), "mp4"),
                    |d| chosen_path(d, suffix, "mp4"),
                );
                mp4(
                    &package,
                    &project,
                    &media_settings(settings, codec),
                    &out,
                    cancel,
                    &mut |f| {
                        report((i as f32 + f) / n);
                    },
                )
                .inspect_err(|_| {
                    let _ = std::fs::remove_file(&out);
                })?;
                written.push(out);
            }
            if settings.captions && !project.captions.is_empty() && !settings.clipboard {
                let segments: Vec<_> = project.captions.iter().map(|c| c.to_core()).collect();
                let clips: Vec<_> = project.clips.iter().map(|c| c.to_model()).collect();
                let timeline = Timeline::new(&clips);
                let text = captions::srt(&segments, |t| timeline.output_time(t));
                let srt = written[0].with_extension("srt");
                std::fs::write(&srt, text).map_err(|e| s(&e))?;
                written.push(srt);
            }
        }
    }
    if settings.clipboard {
        crate::clipboard::copy_file(&written[0])?;
    }
    Ok(written)
}

fn mp4(
    package: &ProjectPackage,
    project: &screenshark_core::package::project::Project,
    settings: &ExportSettings,
    out: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let (scene, meta) =
        scene_from_package(package, project, &mut TextRenderer::new()).map_err(|e| s(&e))?;
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let events = package.load_events(&meta).unwrap_or_default();
    let mut assets =
        PackageAssets::new(package, &meta, &cursors, project, scene.stage_size(), None);
    let mut screen = FfmpegDecoder::open(&package.recording_folder().join(&meta.screen_file))
        .map_err(|e| s(&e))?;
    let mut camera = match package.file(meta.camera_file.as_deref()) {
        Some(p) if p.exists() => Some(FfmpegDecoder::open(&p).map_err(|e| s(&e))?),
        _ => None,
    };
    let mut audio = AudioMix::new(
        package,
        project,
        &meta,
        &events,
        &mut |p| Ok(Box::new(FfmpegAudioDecoder::open(p)?) as Box<dyn AudioDecoder>),
        Some(&paths::music()),
    )
    .map_err(|e| s(&e))?;
    let has_audio = !audio.is_silent();
    let mut encoder = FfmpegEncoder::create(out, &settings.encoder_settings(&scene, has_audio))
        .map_err(|e| s(&e))?;
    let mut compositor = Compositor::new_headless().map_err(|e| s(&e))?;
    export_video(
        &scene,
        &mut screen,
        camera.as_mut().map(|c| c as &mut dyn VideoDecoder),
        has_audio.then_some(&mut audio),
        &mut assets,
        &mut compositor,
        &mut encoder,
        settings,
        &mut |f| {
            progress(f as f32);
            !cancel.load(Ordering::Relaxed)
        },
    )
    .map_err(|e| match e {
        MediaError::Cancelled => "Export cancelled.".to_string(),
        e => s(&e),
    })
}

/// Writes rendered frames into a GIF.
struct GifSink {
    encoder: Option<GifEncoder>,
    palette: Vec<[u8; 3]>,
    loops: bool,
    dither: bool,
    frame_duration: f64,
    size: (u32, u32),
    out: PathBuf,
}

impl FrameSink for GifSink {
    fn begin(&mut self, settings: &EncoderSettings) -> Result<(), MediaError> {
        self.size = (settings.width, settings.height);
        self.encoder = Some(GifEncoder::new(
            settings.width as usize,
            settings.height as usize,
            &self.palette,
            self.loops,
            self.dither,
        ));
        Ok(())
    }

    fn write(
        &mut self,
        compositor: &mut Compositor,
        description: &FrameDescription,
        effect: ClickEffect,
        _index: u64,
        _time: f64,
    ) -> Result<(), MediaError> {
        let (w, h) = self.size;
        let texture = compositor.render(description, effect, w, h);
        let bytes = compositor
            .read_bgra(&texture)
            .map_err(|e| MediaError::Encode(e.to_string()))?;
        let frame = BgraFrame {
            data: &bytes,
            width: w as usize,
            height: h as usize,
            bytes_per_row: w as usize * 4,
        };
        if let Some(enc) = self.encoder.as_mut() {
            enc.add_frame(&frame, self.frame_duration);
        }
        Ok(())
    }

    fn push_audio(&mut self, _samples: &[f32]) -> Result<(), MediaError> {
        Ok(())
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        let bytes = self
            .encoder
            .take()
            .map(GifEncoder::finish)
            .unwrap_or_default();
        std::fs::write(&self.out, bytes).map_err(|e| MediaError::Encode(e.to_string()))
    }
}

fn gif(
    package: &ProjectPackage,
    project: &screenshark_core::package::project::Project,
    prefs: &ExportPrefs,
    out: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let settings = media_settings(prefs, Codec::H264);
    let (scene, meta) =
        scene_from_package(package, project, &mut TextRenderer::new()).map_err(|e| s(&e))?;
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let mut assets =
        PackageAssets::new(package, &meta, &cursors, project, scene.stage_size(), None);
    let mut screen = FfmpegDecoder::open(&package.recording_folder().join(&meta.screen_file))
        .map_err(|e| s(&e))?;
    // The webcam's in GIFs too, as in every format.
    let mut camera = match package.file(meta.camera_file.as_deref()) {
        Some(p) if p.exists() => Some(FfmpegDecoder::open(&p).map_err(|e| s(&e))?),
        _ => None,
    };
    let mut compositor = Compositor::new_headless().map_err(|e| s(&e))?;
    let (w, h) = settings.output_size(&scene);

    // One palette for the whole clip, from 48 frames spread over it.
    let mut histogram = Histogram::new();
    {
        let mut source = DecodedFrames::new(&mut screen);
        let mut camera_source = camera.as_mut().map(|c| DecodedFrames::new(c));
        let mut composer =
            FrameComposer::new(&mut assets, &mut compositor, w, h).map_err(|e| s(&e))?;
        let effect = project.style.cursor.click_effect;
        let samples = 48;
        for k in 0..samples {
            let t = scene.duration() * (f64::from(k) + 0.5) / f64::from(samples);
            let description = composer
                .compose(
                    &scene,
                    t,
                    &mut source as &mut dyn FrameSource,
                    camera_source.as_mut().map(|c| c as &mut dyn FrameSource),
                    &mut assets,
                    &mut compositor,
                )
                .map_err(|e| s(&e))?;
            let texture = compositor.render(&description, effect, w, h);
            let bytes = compositor.read_bgra(&texture).map_err(|e| s(&e))?;
            histogram.accumulate(&BgraFrame {
                data: &bytes,
                width: w as usize,
                height: h as usize,
                bytes_per_row: w as usize * 4,
            });
            progress(0.15 * (k + 1) as f32 / samples as f32);
            if cancel.load(Ordering::Relaxed) {
                return Err("Export cancelled.".into());
            }
        }
    }
    let mut sink = GifSink {
        encoder: None,
        palette: median_cut_palette(&histogram),
        loops: prefs.gif_loops,
        dither: prefs.quality == prefs::Quality::Studio,
        frame_duration: 1.0 / f64::from(settings.frame_rate.max(1)),
        size: (w, h),
        out: out.to_path_buf(),
    };
    let mut source = DecodedFrames::new(&mut screen);
    let mut camera_source = camera.as_mut().map(|c| DecodedFrames::new(c));
    export_frames(
        &scene,
        &mut source,
        camera_source.as_mut().map(|c| c as &mut dyn FrameSource),
        None,
        &mut assets,
        &mut compositor,
        &mut sink,
        &settings,
        &mut |f| {
            progress(0.15 + 0.85 * f as f32);
            !cancel.load(Ordering::Relaxed)
        },
    )
    .map_err(|e| match e {
        MediaError::Cancelled => "Export cancelled.".to_string(),
        e => s(&e),
    })
}

#[cfg(test)]
mod tests {
    use super::{chosen_path, move_exported};
    use std::path::Path;

    #[test]
    fn exported_files_move_to_the_chosen_name() {
        let root = std::env::temp_dir().join(format!("osc-move-{}", std::process::id()));
        let (scratch, out) = (root.join("scratch"), root.join("out"));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let from = scratch.join("Demo.mp4");
        let files: Vec<_> = ["Demo.mp4", "Demo (HEVC).mp4", "Demo.srt"]
            .iter()
            .map(|n| {
                let f = scratch.join(n);
                std::fs::write(&f, n).unwrap();
                f
            })
            .collect();
        // One already there is replaced.
        std::fs::write(out.join("Final.mp4"), "old").unwrap();
        let moved = move_exported(&files, &from, &out.join("Final.mp4")).unwrap();
        let names: Vec<_> = moved
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Final.mp4", "Final (HEVC).mp4", "Final.srt"]);
        assert_eq!(
            std::fs::read_to_string(out.join("Final.mp4")).unwrap(),
            "Demo.mp4"
        );
        assert!(!from.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn chosen_path_sets_the_extension() {
        let at = |p: &str, suffix: &str, ext: &str| chosen_path(Path::new(p), suffix, ext);
        assert_eq!(at("/v/Demo.mp4", "", "mp4"), Path::new("/v/Demo.mp4"));
        assert_eq!(at("/v/Demo", "", "mp4"), Path::new("/v/Demo.mp4"));
        assert_eq!(
            at("/v/Demo.MP4", " (HEVC)", "mp4"),
            Path::new("/v/Demo (HEVC).mp4")
        );
        assert_eq!(at("/v/v1.2 demo", "", "gif"), Path::new("/v/v1.2 demo.gif"));
    }
}

/// [`export_to`] without an async runtime: blocks, calling `progress` with 0…1 (for the
/// command line and agents).
pub fn export_blocking(
    package: &Path,
    settings: &ExportPrefs,
    destination: Option<&Path>,
    mut progress: impl FnMut(f32),
) -> Result<Vec<PathBuf>, String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let job = scope.spawn(|| run(package, settings, destination, &cancel, &tx));
        // `run` keeps `tx`'s clone alive only while it runs: the channel closes when it's done.
        loop {
            match rx.try_recv() {
                Ok(f) => progress(f),
                Err(mpsc::error::TryRecvError::Empty) if !job.is_finished() => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
        while let Ok(f) = rx.try_recv() {
            progress(f);
        }
        job.join().map_err(|_| "the export crashed".to_string())?
    })
}
