//! Rendering a project's frames and handing them to an encoder.

use std::cell::RefCell;
use std::sync::mpsc;

use screenshark_core::captions::{self, LineOptions};
use screenshark_core::devices;
use screenshark_core::layout::output_size;
use screenshark_core::package::{PackageError, Project, RecordingMetadata};
use screenshark_core::scene::{Scene, SceneInputs};
use screenshark_core::{ClickEffect, FrameDescription, ProjectPackage, Size};
use screenshark_raster::text::TextRenderer;
use screenshark_render::{Compositor, CompositorError};

use crate::audio::SAMPLE_RATE;
use crate::{
    Assets, AudioMix, Codec, EncoderSettings, Image, ImageExt, MediaError, VideoDecoder,
    VideoEncoder, YuvImage, YuvMatrix, YuvReadback,
};

/// Bitrate presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    Studio,
    #[default]
    Social,
    Web,
    WebLow,
}

impl Quality {
    /// Constant quality on x264's CRF scale, as Screen Studio's presets have it.
    pub fn crf(self) -> u8 {
        match self {
            Quality::Studio => 14,
            Quality::Social => 24,
            Quality::Web => 30,
            Quality::WebLow => 42,
        }
    }

    /// Bits per pixel per frame.
    pub fn bits_per_pixel(self) -> f64 {
        match self {
            Quality::Studio => 0.3,
            Quality::Social => 0.05,
            Quality::Web => 0.0175,
            Quality::WebLow => 0.0075,
        }
    }
}

/// What to export.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportSettings {
    /// Output height in pixels (the shorter side for portrait output).
    pub resolution: u32,
    pub frame_rate: u32,
    pub quality: Quality,
    pub codec: Codec,
    /// A fragmented MP4 (see [`EncoderSettings::fragmented`]): for shared links.
    pub fragmented: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            resolution: 720,
            frame_rate: 60,
            quality: Quality::Social,
            codec: Codec::H264,
            fragmented: false,
        }
    }
}

impl ExportSettings {
    /// Output size in pixels for `scene`'s aspect ratio.
    pub fn output_size(&self, scene: &Scene) -> (u32, u32) {
        let stage = scene.stage_size();
        output_size(stage.w / stage.h, f64::from(self.resolution))
    }

    /// Target video bitrate: pixels × fps × bits per pixel.
    pub fn bitrate(&self, width: u32, height: u32) -> u64 {
        let bits = f64::from(width)
            * f64::from(height)
            * f64::from(self.frame_rate)
            * self.quality.bits_per_pixel();
        bits.floor() as u64
    }

    /// The encoder settings for exporting `scene`, with an audio track if `audio`.
    pub fn encoder_settings(&self, scene: &Scene, audio: bool) -> EncoderSettings {
        let (width, height) = self.output_size(scene);
        EncoderSettings {
            width,
            height,
            frame_rate: self.frame_rate,
            codec: self.codec,
            bitrate: self.bitrate(width, height),
            quality: Some(self.quality.crf()),
            audio,
            realtime: false,
            fragmented: self.fragmented,
        }
    }
}

/// Builds the scene for `project` from its package: the recording's facts, input events,
/// cursor images, cached face track and silences, and caption lines.
///
/// Transcript captions are broken into lines where the text, measured with `text`, would pass
/// 80% of the stage width (as on the Mac).
pub fn scene_from_package(
    package: &ProjectPackage,
    project: &Project,
    text: &mut TextRenderer,
) -> Result<(Scene, RecordingMetadata), PackageError> {
    let meta = package.load_metadata()?;
    let events = package.load_events(&meta).unwrap_or_default();
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let exists = |name: Option<&str>| package.file(name).is_some_and(|p| p.exists());
    let has_camera = exists(meta.camera_file.as_deref());
    let faces = if has_camera {
        package.cached_faces().unwrap_or_default()
    } else {
        Vec::new()
    };
    let silences = if exists(meta.microphone_file.as_deref()) {
        package.cached_silences().unwrap_or_default()
    } else {
        Vec::new()
    };

    let model = project.to_model();
    let caption_lines = if project.transcript.is_empty() {
        let segments: Vec<_> = project.captions.iter().map(|c| c.to_core()).collect();
        captions::lines_from_segments(&segments)
    } else {
        let stage =
            Scene::new(scene_inputs(&meta, &events, &cursors, &model, has_camera)).stage_size();
        let style = &project.style.captions;
        let size = style.size * stage.w.min(stage.h);
        let text = RefCell::new(text);
        let measure = |s: &str| text.borrow_mut().measure_caption(s, style.font, size);
        let words: Vec<_> = project.transcript.iter().map(|w| w.to_core()).collect();
        captions::lines_from_transcript(
            &words,
            &LineOptions {
                show_sound_labels: style.show_sound_labels,
                measure: Some(&measure),
                max_width: stage.w * 0.8,
            },
        )
    };

    let mut inputs = scene_inputs(&meta, &events, &cursors, &model, has_camera);
    inputs.caption_lines = caption_lines;
    let capture = Size::new(meta.capture_rect.w, meta.capture_rect.h);
    inputs.device = devices::resolve(&project.style.device, capture).map(|(d, _)| d.frame());
    inputs.faces = faces;
    inputs.silences = silences;
    inputs.hovers = package.cached_hovers().unwrap_or_default();
    // A cursor set stands in for each recorded cursor by what it shows: worked out from its
    // picture.
    if matches!(
        model.style.cursor.theme,
        screenshark_core::model::CursorTheme::Set | screenshark_core::model::CursorTheme::SetLight
    ) {
        let folder = package.cursors_folder(&meta);
        for (image, info) in inputs.cursor_images.iter_mut().zip(&cursors) {
            if let Some(png) = screenshark_raster::load_image(&folder.join(&info.file)) {
                let k = f64::from(png.width) / info.size.w.max(1.0);
                let hot = (info.hotspot.x * k, info.hotspot.y * k);
                image.kind = Some(screenshark_raster::cursor::classify(&png, hot));
            }
        }
    }
    inputs.camera_aspect = package
        .cached_camera_size()
        .filter(|s| has_camera && s.h > 0.0)
        .map(|s| s.w / s.h);
    Ok((Scene::new(inputs), meta))
}

fn scene_inputs(
    meta: &RecordingMetadata,
    events: &screenshark_core::package::InputEvents,
    cursors: &[screenshark_core::package::CursorImageInfo],
    model: &screenshark_core::model::Project,
    has_camera: bool,
) -> SceneInputs {
    SceneInputs {
        recording: meta.to_scene(),
        mouse: events.mouse_samples(),
        clicks: events.scene_clicks(),
        keys: events.key_presses(),
        cursor_images: cursors.iter().map(|c| c.to_scene()).collect(),
        built_in_visible_heights: screenshark_raster::cursor::built_in_visible_heights(),
        project: model.clone(),
        caption_lines: Vec::new(),
        has_camera,
        faces: Vec::new(),
        silences: Vec::new(),
        device: None,
        camera_aspect: None,
        hovers: Vec::new(),
    }
}

fn render_err(e: CompositorError) -> MediaError {
    MediaError::Render(e.to_string())
}

/// A checked image for the compositor.
fn check<'a>(c: &Compositor, what: &str, image: &'a Image) -> Result<&'a Image, MediaError> {
    c.check_image(what, &image.data()).map_err(render_err)?;
    Ok(image)
}

/// Which video the compositor shows a frame as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Screen,
    Camera,
}

/// Puts recorded video into the compositor. Implemented over [`VideoDecoder`] (frames as
/// bytes) and by hosts that hand the compositor GPU textures directly.
pub trait FrameSource {
    /// Shows the frame presented at or before source time `t` in `slot`, if it differs from
    /// the one shown last.
    fn show(&mut self, t: f64, compositor: &mut Compositor, slot: Slot) -> Result<(), MediaError>;
}

/// Renders output frames and writes them, with the soundtrack.
pub trait FrameSink {
    /// Called once before any frame with what will be written.
    fn begin(&mut self, settings: &EncoderSettings) -> Result<(), MediaError>;

    /// Renders `description` (output frame `index`, at `time` seconds) with `compositor` and
    /// writes it.
    fn write(
        &mut self,
        compositor: &mut Compositor,
        description: &FrameDescription,
        effect: ClickEffect,
        index: u64,
        time: f64,
    ) -> Result<(), MediaError>;

    /// Appends 48 kHz stereo audio (`f32`, interleaved).
    fn push_audio(&mut self, samples: &[f32]) -> Result<(), MediaError>;

    /// Completes the file.
    fn finish(&mut self) -> Result<(), MediaError>;
}

/// A [`VideoDecoder`] as a [`FrameSource`]: frames uploaded as bytes.
pub struct DecodedFrames<'a> {
    decoder: &'a mut dyn VideoDecoder,
    serial: Option<u64>,
}

impl<'a> DecodedFrames<'a> {
    pub fn new(decoder: &'a mut dyn VideoDecoder) -> Self {
        Self {
            decoder,
            serial: None,
        }
    }
}

/// Shows `decoder`'s frame at `t` in `slot` unless it is the one with serial `shown`.
fn show_decoded(
    decoder: &mut dyn VideoDecoder,
    shown: &mut Option<u64>,
    t: f64,
    compositor: &mut Compositor,
    slot: Slot,
) -> Result<(), MediaError> {
    // The screen as decoded, converted on the GPU, when the decoder can hand it over.
    if slot == Slot::Screen
        && let Some(frame) = decoder.yuv_frame_at(t)?
    {
        if *shown != Some(frame.serial) {
            compositor
                .check_yuv("screen", &frame.planes)
                .map_err(render_err)?;
            compositor.set_screen_yuv(&frame.planes);
            *shown = Some(frame.serial);
        }
        return Ok(());
    }
    let Some(frame) = decoder.frame_at(t)? else {
        return Ok(());
    };
    if *shown == Some(frame.serial) {
        return Ok(());
    }
    *shown = Some(frame.serial);
    match slot {
        Slot::Screen => {
            compositor.set_screen(Some(check(compositor, "screen", frame.image)?.data()))
        }
        Slot::Camera => {
            compositor.set_camera(Some(check(compositor, "camera", frame.image)?.data()))
        }
    }
    Ok(())
}

impl FrameSource for DecodedFrames<'_> {
    fn show(&mut self, t: f64, compositor: &mut Compositor, slot: Slot) -> Result<(), MediaError> {
        show_decoded(self.decoder, &mut self.serial, t, compositor, slot)
    }
}

/// Like [`DecodedFrames`], owning its decoder (for a preview that lives on).
pub struct OwnedFrames {
    decoder: Box<dyn VideoDecoder>,
    serial: Option<u64>,
}

impl OwnedFrames {
    pub fn new(decoder: Box<dyn VideoDecoder>) -> Self {
        Self {
            decoder,
            serial: None,
        }
    }

    /// Forgets which frame is shown, so the next one is uploaded again.
    pub fn reset(&mut self) {
        self.serial = None;
    }
}

impl FrameSource for OwnedFrames {
    fn show(&mut self, t: f64, compositor: &mut Compositor, slot: Slot) -> Result<(), MediaError> {
        show_decoded(self.decoder.as_mut(), &mut self.serial, t, compositor, slot)
    }
}

/// A [`VideoEncoder`] as a [`FrameSink`]: frames read back from the GPU as bytes.
pub struct EncodedFrames<'a> {
    encoder: &'a mut dyn VideoEncoder,
    size: (u32, u32),
}

impl<'a> EncodedFrames<'a> {
    pub fn new(encoder: &'a mut dyn VideoEncoder) -> Self {
        Self {
            encoder,
            size: (0, 0),
        }
    }
}

impl FrameSink for EncodedFrames<'_> {
    fn begin(&mut self, settings: &EncoderSettings) -> Result<(), MediaError> {
        self.size = (settings.width, settings.height);
        Ok(())
    }

    fn write(
        &mut self,
        compositor: &mut Compositor,
        description: &FrameDescription,
        effect: ClickEffect,
        index: u64,
        _time: f64,
    ) -> Result<(), MediaError> {
        let (width, height) = self.size;
        let texture = compositor.render(description, effect, width, height);
        let bytes = compositor.read_bgra(&texture).map_err(render_err)?;
        self.encoder.push(
            &Image {
                width,
                height,
                bytes,
            },
            index,
        )
    }

    fn push_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        self.encoder.push_audio(samples)
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        self.encoder.finish()
    }
}

/// Keeps the compositor's inputs current for successive frames of one scene at one output size:
/// the export loop and the editor's preview both draw through it.
pub struct FrameComposer {
    width: u32,
    height: u32,
    cursor_id: Option<Option<i32>>,
}

impl FrameComposer {
    /// Sets up `compositor` for `width × height` output: background, camera look, device art.
    pub fn new(
        assets: &mut dyn Assets,
        compositor: &mut Compositor,
        width: u32,
        height: u32,
    ) -> Result<Self, MediaError> {
        compositor
            .check_size("output", width, height)
            .map_err(render_err)?;
        let (sharp, blurred) = assets.background(width, height);
        compositor.set_background(
            sharp
                .as_ref()
                .map(|i| check(compositor, "background", i))
                .transpose()?
                .map(Image::data),
            blurred
                .as_ref()
                .map(|i| check(compositor, "blurred background", i))
                .transpose()?
                .map(Image::data),
        );
        let lut = assets.lut();
        match &lut {
            Some((size, rgba)) => {
                let lut = screenshark_render::LutData { size: *size, rgba };
                compositor.check_lut(&lut).map_err(render_err)?;
                compositor.set_lut(Some(lut));
            }
            None => compositor.set_lut(None),
        }
        match assets.device() {
            Some((art, silhouette)) => {
                check(compositor, "device art", &art)?;
                check(compositor, "device silhouette", &silhouette)?;
                compositor.set_device(Some((art.data(), silhouette.data())));
            }
            None => compositor.set_device(None),
        }
        Ok(Self {
            width,
            height,
            cursor_id: None,
        })
    }

    /// The output size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Shows output time `t` of `scene`: puts the screen and camera frames, cursor and overlays
    /// into `compositor` and returns the description to render.
    pub fn compose(
        &mut self,
        scene: &Scene,
        t: f64,
        screen: &mut (dyn FrameSource + '_),
        camera: Option<&mut (dyn FrameSource + '_)>,
        assets: &mut dyn Assets,
        compositor: &mut Compositor,
    ) -> Result<FrameDescription, MediaError> {
        let s = scene.source_time(t);
        screen.show(s, compositor, Slot::Screen)?;
        if let Some(camera) = camera {
            // The camera delay: a later (or earlier) frame of the webcam.
            let delay = scene.inputs().project.style.camera.delay;
            camera.show((s + delay).max(0.0), compositor, Slot::Camera)?;
        }
        let (width, height) = (self.width, self.height);
        let description = scene.describe(t, Size::new(f64::from(width), f64::from(height)));
        let id = description.cursor.map(|c| c.image_id);
        if self.cursor_id != Some(id) {
            let image = id.and_then(|id| assets.cursor(id));
            let image = image
                .as_ref()
                .map(|i| check(compositor, "cursor", i))
                .transpose()?;
            compositor.set_cursor(image.map(Image::data));
            self.cursor_id = Some(id);
        }
        if let Some(overlay) = assets.overlay(&description, width, height) {
            compositor.set_overlay(Some(check(compositor, "overlay", &overlay)?.data()));
        }
        Ok(description)
    }
}

/// Renders every output frame of `scene` and appends it to `encoder`, with the soundtrack from
/// `audio` if given, then finishes the file. See [`export_frames`].
///
/// An encoder that [takes YUV](VideoEncoder::takes_yuv) gets the pipeline HandBrake and OBS
/// use: frames converted to YUV on the GPU and read back a few frames behind, and encoding on a
/// thread of its own, so decoding and composing, the GPU and the encoder all work at once.
#[allow(clippy::too_many_arguments)]
pub fn export_video(
    scene: &Scene,
    screen: &mut dyn VideoDecoder,
    camera: Option<&mut dyn VideoDecoder>,
    audio: Option<&mut AudioMix>,
    assets: &mut dyn Assets,
    compositor: &mut Compositor,
    encoder: &mut (dyn VideoEncoder + Send),
    settings: &ExportSettings,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), MediaError> {
    let mut screen = DecodedFrames::new(screen);
    let mut camera = camera.map(DecodedFrames::new);
    if encoder.takes_yuv() {
        return export_pipelined(
            scene,
            &mut screen,
            camera.as_mut().map(|c| c as &mut dyn FrameSource),
            audio,
            assets,
            compositor,
            encoder,
            settings,
            progress,
        );
    }
    let mut sink = EncodedFrames::new(encoder);
    export_frames(
        scene,
        &mut screen,
        camera.as_mut().map(|c| c as &mut dyn FrameSource),
        audio,
        assets,
        compositor,
        &mut sink,
        settings,
        progress,
    )
}

/// Renders every output frame of `scene` into `sink`, with the soundtrack from `audio` if
/// given, then finishes the file.
///
/// Output frame `k` shows output time `k / frame_rate`; the screen and camera show the frames
/// presented at or before the matching source time. Audio is pushed in step with the video so
/// the file interleaves well. `progress` receives the fraction done after each frame and
/// returns `false` to cancel.
#[allow(clippy::too_many_arguments)]
pub fn export_frames(
    scene: &Scene,
    screen: &mut dyn FrameSource,
    mut camera: Option<&mut dyn FrameSource>,
    mut audio: Option<&mut AudioMix>,
    assets: &mut dyn Assets,
    compositor: &mut Compositor,
    sink: &mut dyn FrameSink,
    settings: &ExportSettings,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), MediaError> {
    let (width, height) = settings.output_size(scene);
    let fps = f64::from(settings.frame_rate.max(1));
    let count = ((scene.duration() * fps).ceil() as u64).max(1);
    let mut composer = FrameComposer::new(assets, compositor, width, height)?;
    let effect = scene.inputs().project.style.cursor.click_effect;
    sink.begin(&settings.encoder_settings(scene, audio.is_some()))?;

    for k in 0..count {
        let t = k as f64 / fps;
        let description =
            composer.compose(scene, t, screen, camera.as_deref_mut(), assets, compositor)?;
        sink.write(compositor, &description, effect, k, t)?;
        if let Some(mix) = audio.as_deref_mut() {
            let until = ((k + 1) as f64 / fps * f64::from(SAMPLE_RATE)).round() as u64;
            sink.push_audio(&mix.render_until(until)?)?;
        }
        if !progress((k + 1) as f64 / count as f64) {
            return Err(MediaError::Cancelled);
        }
    }
    if let Some(mix) = audio {
        sink.push_audio(&mix.render_until(u64::MAX)?)?;
    }
    sink.finish()
}

/// Frames on the GPU at once: drawn, converted and copied while the CPU composes the next ones.
const GPU_FRAMES: usize = 3;
/// Frames waiting for the encoder thread (HandBrake keeps a few frames between its stages).
const ENCODER_QUEUE: usize = 8;

/// Work for the encoder thread, in order.
enum Job {
    Video(YuvImage, u64),
    Audio(Vec<f32>),
    Finish,
}

/// [`export_frames`] for an encoder that takes YUV, pipelined (see [`export_video`]).
#[allow(clippy::too_many_arguments)]
fn export_pipelined(
    scene: &Scene,
    screen: &mut dyn FrameSource,
    mut camera: Option<&mut dyn FrameSource>,
    mut audio: Option<&mut AudioMix>,
    assets: &mut dyn Assets,
    compositor: &mut Compositor,
    encoder: &mut (dyn VideoEncoder + Send),
    settings: &ExportSettings,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), MediaError> {
    let (width, height) = settings.output_size(scene);
    let fps = f64::from(settings.frame_rate.max(1));
    let count = ((scene.duration() * fps).ceil() as u64).max(1);
    let mut composer = FrameComposer::new(assets, compositor, width, height)?;
    let effect = scene.inputs().project.style.cursor.click_effect;
    let mut readback = YuvReadback::new(
        compositor,
        width,
        height,
        GPU_FRAMES,
        YuvMatrix::Bt709,
        false,
    );

    std::thread::scope(|scope| {
        let (jobs, inbox) = mpsc::sync_channel::<Job>(ENCODER_QUEUE);
        // Frame buffers come back once encoded, so none is allocated per frame.
        let (spare_tx, spare) = mpsc::channel::<Vec<u8>>();
        let worker = std::thread::Builder::new()
            .name("export encoder".into())
            .spawn_scoped(scope, move || -> Result<(), MediaError> {
                for job in inbox {
                    match job {
                        Job::Video(image, index) => {
                            encoder.push_yuv(&image, index)?;
                            let _ = spare_tx.send(image.bytes);
                        }
                        Job::Audio(samples) => encoder.push_audio(&samples)?,
                        Job::Finish => return encoder.finish(),
                    }
                }
                // Cancelled, or rendering failed: there's no file to finish.
                Ok(())
            })
            .map_err(|e| MediaError::Encode(e.to_string()))?;

        let send = |job: Job| {
            jobs.send(job)
                .map_err(|_| MediaError::Encode("the encoder stopped".into()))
        };
        // The oldest frame on the GPU, to the encoder; `false` when none is left.
        let emit = |readback: &mut YuvReadback, compositor: &Compositor| {
            let mut bytes = spare.try_recv().unwrap_or_default();
            match readback.pop(compositor, &mut bytes).map_err(render_err)? {
                Some(index) => {
                    send(Job::Video(
                        YuvImage {
                            width,
                            height,
                            bytes,
                        },
                        index,
                    ))?;
                    Ok::<_, MediaError>(true)
                }
                None => Ok(false),
            }
        };
        let rendered = (|| {
            for k in 0..count {
                let t = k as f64 / fps;
                let description = composer.compose(
                    scene,
                    t,
                    screen,
                    camera.as_deref_mut(),
                    assets,
                    compositor,
                )?;
                if readback.is_full() {
                    emit(&mut readback, compositor)?;
                }
                readback.push(compositor, &description, effect, k);
                if let Some(mix) = audio.as_deref_mut() {
                    let until = ((k + 1) as f64 / fps * f64::from(SAMPLE_RATE)).round() as u64;
                    send(Job::Audio(mix.render_until(until)?))?;
                }
                if !progress((k + 1) as f64 / count as f64) {
                    return Err(MediaError::Cancelled);
                }
            }
            while emit(&mut readback, compositor)? {}
            if let Some(mix) = audio.as_deref_mut() {
                send(Job::Audio(mix.render_until(u64::MAX)?))?;
            }
            send(Job::Finish)
        })();
        // The encoder thread ends when the queue closes.
        drop(jobs);
        let encoded = worker
            .join()
            .map_err(|_| MediaError::Encode("the encoder thread panicked".into()))?;
        // When the encoder failed, that's the error to report (rendering then failed to send).
        encoded.and(rendered)
    })
}
