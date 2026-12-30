//! Frames of a project drawn by the shared compositor, without a window: what the editor's
//! preview builds on, and what the command line renders to look at an edit.

use std::path::Path;

use screenshark_core::FrameDescription;
use screenshark_core::ProjectPackage;
use screenshark_core::model::ClickEffect;
use screenshark_core::package::Project;
use screenshark_core::scene::Scene;
use screenshark_media::{
    Assets, ExportSettings, FrameComposer, FrameSource, OwnedFrames, PackageAssets, VideoDecoder,
    scene_from_package,
};
use screenshark_media_ffmpeg::FfmpegDecoder;
use screenshark_raster::text::TextRenderer;
use screenshark_render::Compositor;

/// Preview height in pixels.
pub const PREVIEW_HEIGHT: u32 = 720;

/// The recordings a project's frames are drawn from (decoded on the GPU where it can).
pub struct Sources {
    pub screen: OwnedFrames,
    pub camera: Option<OwnedFrames>,
    /// The screen recording's size in pixels.
    pub screen_size: (u32, u32),
}

/// Opens the package's screen and camera recordings.
pub fn open_sources(package: &ProjectPackage) -> Result<Sources, String> {
    let meta = package.load_metadata().map_err(|e| e.to_string())?;
    let screen = FfmpegDecoder::open_on_gpu(&package.recording_folder().join(&meta.screen_file))
        .map_err(|e| e.to_string())?;
    let camera = match package.file(meta.camera_file.as_deref()) {
        Some(p) if p.exists() => Some(OwnedFrames::new(Box::new(
            FfmpegDecoder::open_on_gpu(&p).map_err(|e| e.to_string())?,
        ))),
        _ => None,
    };
    let screen_size = screen.size();
    Ok(Sources {
        screen: OwnedFrames::new(Box::new(screen)),
        camera,
        screen_size,
    })
}

/// Everything that depends on the project's edits.
pub struct Prepared {
    pub scene: Scene,
    pub assets: PackageAssets,
    pub composer: FrameComposer,
}

impl Prepared {
    /// The frame at output time `t`, described for the compositor.
    pub fn compose(
        &mut self,
        t: f64,
        sources: &mut Sources,
        compositor: &mut Compositor,
    ) -> Result<FrameDescription, String> {
        self.composer
            .compose(
                &self.scene,
                t,
                &mut sources.screen,
                sources.camera.as_mut().map(|c| c as &mut dyn FrameSource),
                &mut self.assets,
                compositor,
            )
            .map_err(|e| e.to_string())
    }

    /// The stage's aspect ratio.
    pub fn ratio(&self) -> f64 {
        let stage = self.scene.stage_size();
        stage.w / stage.h.max(1.0)
    }
}

/// Prepares `project` for drawing [`PREVIEW_HEIGHT`] pixels tall with `compositor`.
pub fn prepare(
    package: &ProjectPackage,
    project: &Project,
    text: &mut TextRenderer,
    compositor: &mut Compositor,
) -> Result<Prepared, String> {
    let (scene, meta) = scene_from_package(package, project, text).map_err(|e| e.to_string())?;
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let mut assets =
        PackageAssets::new(package, &meta, &cursors, project, scene.stage_size(), None);
    let (w, h) = ExportSettings {
        resolution: PREVIEW_HEIGHT,
        ..ExportSettings::default()
    }
    .output_size(&scene);
    let composer = FrameComposer::new(&mut assets as &mut dyn Assets, compositor, w, h)
        .map_err(|e| e.to_string())?;
    Ok(Prepared {
        scene,
        assets,
        composer,
    })
}

/// Draws `description` `w`×`h` and reads it back as RGBA.
pub fn read_rgba(
    compositor: &mut Compositor,
    description: &FrameDescription,
    effect: ClickEffect,
    w: u32,
    h: u32,
) -> Result<Vec<u8>, String> {
    let texture = compositor.render(description, effect, w, h);
    let mut bytes = compositor.read_bgra(&texture).map_err(|e| e.to_string())?;
    for px in bytes.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Ok(bytes)
}

/// A rendered frame: width, height and RGBA pixels.
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Renders the package's saved project at output times `times` (seconds, clamped to the
/// video), [`PREVIEW_HEIGHT`] pixels tall, without a window; also returns the video's
/// duration. Blocks (for the command line and agents).
pub fn render_frames(path: &Path, times: &[f64]) -> Result<(Vec<RgbaFrame>, f64), String> {
    let package = ProjectPackage::new(path);
    let project = package.load_project().map_err(|e| e.to_string())?;
    let mut sources = open_sources(&package)?;
    let mut compositor = Compositor::new_headless().map_err(|e| e.to_string())?;
    let mut prepared = prepare(
        &package,
        &project,
        &mut TextRenderer::new(),
        &mut compositor,
    )?;
    let duration = prepared.scene.duration();
    let last = (duration - 1.0 / 60.0).max(0.0);
    let effect = project.style.cursor.click_effect;
    let (width, height) = prepared.composer.size();
    let mut frames = Vec::with_capacity(times.len());
    for &t in times {
        let description = prepared.compose(t.clamp(0.0, last), &mut sources, &mut compositor)?;
        let pixels = read_rgba(&mut compositor, &description, effect, width, height)?;
        frames.push(RgbaFrame {
            width,
            height,
            pixels,
        });
    }
    Ok((frames, duration))
}
