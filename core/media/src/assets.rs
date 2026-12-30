//! Compositor images drawn from a project package, as the Mac app draws them.

use std::collections::HashMap;
use std::path::PathBuf;

use screenshark_core::FrameDescription;
use screenshark_core::devices;
use screenshark_core::model::CaptionTheme;
use screenshark_core::package::style::{Background, CameraStyle, CaptionFont};
use screenshark_core::package::{CursorImageInfo, Project, RecordingMetadata};
use screenshark_core::scene::Overlay;
use screenshark_core::scene::{self, CURSOR_ARROW};
use screenshark_core::{ProjectPackage, Size};
use screenshark_raster::background::{self, Sources};
use screenshark_raster::text::TextRenderer;
use screenshark_raster::{cursor, device, load_image, looks};

use crate::{Assets, Image};

/// Assets for one project: its background and the cursor images recorded with it.
pub struct PackageAssets {
    background: Background,
    /// Blur of the background at rest, 0…1.
    blur: f64,
    /// Blur blended in while zoomed, 0…1.
    zoom_blur: f64,
    sources: Sources,
    cursor_files: HashMap<i32, PathBuf>,
    cursors: HashMap<i32, Option<Image>>,
    text: TextRenderer,
    caption_font: CaptionFont,
    caption_theme: CaptionTheme,
    /// The overlays last drawn, and the output size they were drawn at.
    shown: Option<(Vec<Overlay>, u32, u32)>,
    camera: CameraStyle,
    package: PathBuf,
    device: Option<(devices::DeviceModel, Option<devices::Finish>)>,
}

impl PackageAssets {
    /// Assets for `project`, whose scene has a stage of `stage` units. `system_wallpaper` is
    /// the desktop picture, for projects that use it.
    pub fn new(
        package: &ProjectPackage,
        meta: &RecordingMetadata,
        cursors: &[CursorImageInfo],
        project: &Project,
        stage: Size,
        system_wallpaper: Option<PathBuf>,
    ) -> Self {
        let folder = package.cursors_folder(meta);
        let blur = project.style.background_blur;
        // An unblurred background blurs by 8 stage units per zoom level while zoomed, up to
        // the deepest zoom (the scene blends it in by zoom level), as a fraction of 5% of the
        // width. A background blurred by the user keeps just that blur.
        let peak = scene::zoom_blur_peak(
            project
                .zooms
                .iter()
                .filter(|z| z.is_enabled)
                .map(|z| z.scale),
        );
        let zoom_blur = if blur > 0.0 {
            blur
        } else {
            scene::ZOOM_BLUR_PER_LEVEL * peak / (0.05 * stage.w.max(1.0))
        };
        Self {
            background: project.style.background.clone(),
            blur,
            zoom_blur,
            sources: Sources {
                base_dir: Some(package.path.clone()),
                system_wallpaper,
                fallback_color: Some(project.style.background_choices.color),
            },
            cursor_files: cursors
                .iter()
                .map(|c| (c.id, folder.join(&c.file)))
                .collect(),
            cursors: HashMap::new(),
            text: TextRenderer::new(),
            caption_font: project.style.captions.font,
            caption_theme: project.style.captions.theme,
            shown: None,
            camera: project.style.camera.clone(),
            package: package.path.clone(),
            device: devices::resolve(
                &project.style.device,
                Size::new(meta.capture_rect.w, meta.capture_rect.h),
            ),
        }
    }
}

/// Whether two overlay lists draw indistinguishably: same text and layout, with opacities
/// within 1/1000 and offsets within 1/100 pixel (caption fades approach their end value
/// without ever reaching it).
fn looks_same(a: &[Overlay], b: &[Overlay]) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() < 0.001;
    a.len() == b.len()
        && a.iter().zip(b).all(|(o, p)| {
            o.kind == p.kind
                && o.text == p.text
                && o.center == p.center
                && o.font_size == p.font_size
                && o.color == p.color
                && o.shows_background == p.shows_background
                && o.growth == p.growth
                && o.unit == p.unit
                && o.area == p.area
                && o.anchor == p.anchor
                && close(o.opacity, p.opacity)
                && o.keys.len() == p.keys.len()
                && o.keys.iter().zip(&p.keys).all(|(k, l)| {
                    k.label == l.label
                        && k.width == l.width
                        && close(k.opacity, l.opacity)
                        && (k.offset_y - l.offset_y).abs() < 0.01
                })
                && o.words.len() == p.words.len()
                && o.words.iter().zip(&p.words).all(|(w, v)| {
                    w.text == v.text
                        && w.shown == v.shown
                        && close(w.opacity, v.opacity)
                        && (w.offset_y - v.offset_y).abs() < 0.01
                        && (w.offset_x - v.offset_x).abs() < 0.01
                })
        })
}

impl Assets for PackageAssets {
    fn background(&mut self, width: u32, height: u32) -> (Option<Image>, Option<Image>) {
        let render =
            |blur| background::render(&self.background, width, height, blur, &self.sources);
        (Some(render(self.blur)), Some(render(self.zoom_blur)))
    }

    fn device(&mut self) -> Option<(Image, Image)> {
        let (model, finish) = self.device.as_ref()?;
        device::art_and_silhouette(model, finish.as_ref())
    }

    fn lut(&mut self) -> Option<(u32, Vec<u8>)> {
        looks::lut(&self.camera, Some(&self.package))
    }

    fn overlay(&mut self, frame: &FrameDescription, width: u32, height: u32) -> Option<Image> {
        if let Some((shown, w, h)) = &self.shown
            && (*w, *h) == (width, height)
            && looks_same(shown, &frame.overlays)
        {
            return None;
        }
        let image = self
            .text
            .render(
                &frame.overlays,
                self.caption_font,
                self.caption_theme,
                width,
                height,
            )
            .unwrap_or_else(|| Image {
                width,
                height,
                bytes: vec![0; width as usize * height as usize * 4],
            });
        self.shown = Some((frame.overlays.clone(), width, height));
        Some(image)
    }

    /// The recorded image or built-in cursor with this id; the arrow if it can't be loaded.
    fn cursor(&mut self, id: i32) -> Option<Image> {
        let files = &self.cursor_files;
        self.cursors
            .entry(id)
            .or_insert_with(|| {
                files
                    .get(&id)
                    .and_then(|p| load_image(p))
                    .or_else(|| cursor::built_in(id))
                    .or_else(|| cursor::built_in(CURSOR_ARROW))
            })
            .clone()
    }
}
