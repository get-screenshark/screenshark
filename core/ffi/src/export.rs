//! Exporting a project with the shared Rust pipeline: the frame loop, audio mix and every image
//! besides the video run here; the host supplies decoding and encoding through the foreign
//! traits below, passing video frames as GPU textures (`MTLTexture` pointers on Apple
//! platforms) so they never leave the GPU.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use screenshark_core::package::Project;
use screenshark_core::{ClickEffect, FrameDescription, ProjectPackage};
use screenshark_media::audio::AudioDecoder;
use screenshark_media::{
    AudioMix, Codec, EncoderSettings, ExportSettings, FrameSink, FrameSource, MediaError,
    PackageAssets, Quality, Slot, export_frames, scene_from_package,
};
use screenshark_raster::text::TextRenderer;
use screenshark_render::Compositor;

use crate::compositor::{CoreCompositor, import_texture};

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreExportError {
    #[error("{message}")]
    Failed { message: String },
    #[error("export cancelled")]
    Cancelled,
}

impl From<uniffi::UnexpectedUniFFICallbackError> for CoreExportError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        CoreExportError::Failed { message: e.reason }
    }
}

impl From<MediaError> for CoreExportError {
    fn from(e: MediaError) -> Self {
        match e {
            MediaError::Cancelled => CoreExportError::Cancelled,
            e => CoreExportError::Failed {
                message: e.to_string(),
            },
        }
    }
}

fn host_err(e: CoreExportError) -> MediaError {
    match e {
        CoreExportError::Cancelled => MediaError::Cancelled,
        CoreExportError::Failed { message } => MediaError::Io(message),
    }
}

/// A GPU texture from the host: a `MTLTexture` pointer on Apple platforms (BGRA8, 2D, one
/// sample), its size, and a serial that changes whenever it holds a different frame.
#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreTexture {
    pub texture: u64,
    pub width: u32,
    pub height: u32,
    pub serial: u64,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCodec {
    H264,
    Hevc,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreQuality {
    Studio,
    Social,
    Web,
    WebLow,
}

/// What to export.
#[derive(uniffi::Record)]
pub struct CoreExportSettings {
    /// Output height in pixels (the shorter side for portrait output).
    pub resolution: u32,
    pub frame_rate: u32,
    pub quality: CoreQuality,
    pub codec: CoreCodec,
}

/// What the sink writes.
#[derive(uniffi::Record)]
pub struct CoreEncoderSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: u32,
    pub codec: CoreCodec,
    /// Average video bitrate, bits per second.
    pub bitrate: u64,
    /// Whether audio follows (48 kHz stereo `f32`, interleaved).
    pub audio: bool,
}

/// Decoded video for the export.
#[uniffi::export(with_foreign)]
pub trait CoreVideoSource: Send + Sync {
    /// The frame presented at or before `t` seconds of the file (the first frame for earlier
    /// times), or `None` if the file has none. Return the same serial for the same frame. The
    /// texture, and whatever backs it, must stay alive until the next call.
    fn frame_at(&self, t: f64) -> Result<Option<CoreTexture>, CoreExportError>;
}

/// The encoder the export renders into.
#[uniffi::export(with_foreign)]
pub trait CoreVideoSink: Send + Sync {
    /// Called once, before any frame.
    fn begin(&self, settings: CoreEncoderSettings) -> Result<(), CoreExportError>;
    /// A render target (BGRA8, usable as a render target, output size) for frame `index` at
    /// `time` seconds. Keep it alive until `commit`.
    fn target(&self, index: u64, time: f64) -> Result<CoreTexture, CoreExportError>;
    /// The target of frame `index` has been rendered and the GPU is done with it: append it.
    fn commit(&self, index: u64, time: f64) -> Result<(), CoreExportError>;
    /// Appends 48 kHz stereo `f32` audio, interleaved, after what came before.
    fn push_audio(&self, samples: Vec<f32>) -> Result<(), CoreExportError>;
    /// Completes the file.
    fn finish(&self) -> Result<(), CoreExportError>;
}

/// Audio files for the mix, opened by path and read by handle.
#[uniffi::export(with_foreign)]
pub trait CoreAudioFiles: Send + Sync {
    /// Opens a file; returns a handle for `duration` and `read`.
    fn open_file(&self, path: String) -> Result<u64, CoreExportError>;
    /// Length of the file in seconds.
    fn duration(&self, handle: u64) -> f64;
    /// `frames` frames of 48 kHz stereo `f32`, interleaved, from `t` seconds (file time 0 is
    /// the first audible sample); silence where the file has none.
    fn read(&self, handle: u64, t: f64, frames: u32) -> Result<Vec<f32>, CoreExportError>;
}

/// Export progress.
#[uniffi::export(with_foreign)]
pub trait CoreExportProgress: Send + Sync {
    /// The fraction done; return `false` to cancel.
    fn report(&self, fraction: f64) -> bool;
}

/// A host video source as a frame source.
struct HostFrames {
    source: Arc<dyn CoreVideoSource>,
    serial: Option<u64>,
}

impl FrameSource for HostFrames {
    fn show(&mut self, t: f64, compositor: &mut Compositor, slot: Slot) -> Result<(), MediaError> {
        let Some(frame) = self.source.frame_at(t).map_err(host_err)? else {
            return Ok(());
        };
        if self.serial == Some(frame.serial) {
            return Ok(());
        }
        let usage = match slot {
            Slot::Screen => wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            Slot::Camera => wgpu::TextureUsages::TEXTURE_BINDING,
        };
        // SAFETY: the host keeps the texture alive until the next `frame_at` call; the export
        // loop renders (and waits for the GPU) before calling it again.
        let texture =
            unsafe { import_texture(compositor, frame.texture, frame.width, frame.height, usage) }
                .map_err(|e| MediaError::Decode(e.to_string()))?;
        let view = texture.create_view(&Default::default());
        match slot {
            Slot::Screen => compositor.set_screen_view(&view, frame.width, frame.height),
            Slot::Camera => compositor.set_camera_view(view, frame.width, frame.height),
        }
        self.serial = Some(frame.serial);
        Ok(())
    }
}

fn codec_out(codec: Codec) -> CoreCodec {
    match codec {
        Codec::H264 => CoreCodec::H264,
        Codec::Hevc => CoreCodec::Hevc,
    }
}

/// A host video sink as a frame sink.
struct HostSink {
    sink: Arc<dyn CoreVideoSink>,
}

impl FrameSink for HostSink {
    fn begin(&mut self, s: &EncoderSettings) -> Result<(), MediaError> {
        self.sink
            .begin(CoreEncoderSettings {
                width: s.width,
                height: s.height,
                frame_rate: s.frame_rate,
                codec: codec_out(s.codec),
                bitrate: s.bitrate,
                audio: s.audio,
            })
            .map_err(host_err)
    }

    fn write(
        &mut self,
        compositor: &mut Compositor,
        description: &FrameDescription,
        effect: ClickEffect,
        index: u64,
        time: f64,
    ) -> Result<(), MediaError> {
        let target = self.sink.target(index, time).map_err(host_err)?;
        // SAFETY: the host keeps the target alive until `commit`, which follows the GPU wait.
        let texture = unsafe {
            import_texture(
                compositor,
                target.texture,
                target.width,
                target.height,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
        }
        .map_err(|e| MediaError::Encode(e.to_string()))?;
        let view = texture.create_view(&Default::default());
        compositor.render_into(description, effect, &view, target.width, target.height);
        compositor
            .device()
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| MediaError::Render(e.to_string()))?;
        self.sink.commit(index, time).map_err(host_err)
    }

    fn push_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        if samples.is_empty() {
            return Ok(());
        }
        self.sink.push_audio(samples.to_vec()).map_err(host_err)
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        self.sink.finish().map_err(host_err)
    }
}

/// One file of the host's audio files.
struct HostAudio {
    files: Arc<dyn CoreAudioFiles>,
    handle: u64,
}

impl AudioDecoder for HostAudio {
    fn duration(&self) -> f64 {
        self.files.duration(self.handle)
    }

    fn read(&mut self, t: f64, out: &mut [f32]) -> Result<(), MediaError> {
        let frames =
            u32::try_from(out.len() / 2).map_err(|_| MediaError::Decode("read too long".into()))?;
        let samples = self.files.read(self.handle, t, frames).map_err(host_err)?;
        out.fill(0.0);
        let n = samples.len().min(out.len());
        out[..n].copy_from_slice(&samples[..n]);
        Ok(())
    }
}

fn failed(message: impl Into<String>) -> CoreExportError {
    CoreExportError::Failed {
        message: message.into(),
    }
}

/// Exports `project_json` (a `project.json` document, possibly with unsaved edits) of the
/// package at `package`: renders every frame with `compositor` into `sink`, mixing the
/// soundtrack from `audio` (or none without it). Music named without a path is looked up in
/// `music_folder`; `system_wallpaper` is the desktop picture for projects that use it.
#[allow(clippy::too_many_arguments)]
#[uniffi::export]
pub fn export_project(
    compositor: Arc<CoreCompositor>,
    package: String,
    project_json: String,
    settings: CoreExportSettings,
    screen: Arc<dyn CoreVideoSource>,
    camera: Option<Arc<dyn CoreVideoSource>>,
    audio: Option<Arc<dyn CoreAudioFiles>>,
    sink: Arc<dyn CoreVideoSink>,
    progress: Arc<dyn CoreExportProgress>,
    music_folder: Option<String>,
    system_wallpaper: Option<String>,
) -> Result<(), CoreExportError> {
    let package = ProjectPackage::new(PathBuf::from(package));
    let project: Project =
        serde_json::from_str(&project_json).map_err(|e| failed(format!("project: {e}")))?;
    let (scene, meta) = scene_from_package(&package, &project, &mut TextRenderer::new())
        .map_err(|e| failed(e.to_string()))?;
    let cursors = package.load_cursors(&meta).unwrap_or_default();
    let events = package.load_events(&meta).unwrap_or_default();
    let mut assets = PackageAssets::new(
        &package,
        &meta,
        &cursors,
        &project,
        scene.stage_size(),
        system_wallpaper.map(PathBuf::from),
    );

    let mut mix = match audio {
        Some(files) => {
            let mut open = |path: &Path| -> Result<Box<dyn AudioDecoder>, MediaError> {
                let handle = files
                    .open_file(path.to_string_lossy().into_owned())
                    .map_err(host_err)?;
                Ok(Box::new(HostAudio {
                    files: files.clone(),
                    handle,
                }))
            };
            let mix = AudioMix::new(
                &package,
                &project,
                &meta,
                &events,
                &mut open,
                music_folder.as_deref().map(Path::new),
            )?;
            (!mix.is_silent()).then_some(mix)
        }
        None => None,
    };

    let settings = ExportSettings {
        resolution: settings.resolution,
        frame_rate: settings.frame_rate,
        quality: match settings.quality {
            CoreQuality::Studio => Quality::Studio,
            CoreQuality::Social => Quality::Social,
            CoreQuality::Web => Quality::Web,
            CoreQuality::WebLow => Quality::WebLow,
        },
        codec: match settings.codec {
            CoreCodec::H264 => Codec::H264,
            CoreCodec::Hevc => Codec::Hevc,
        },
        fragmented: false,
    };
    let mut screen = HostFrames {
        source: screen,
        serial: None,
    };
    let mut camera = camera.map(|source| HostFrames {
        source,
        serial: None,
    });
    let mut sink = HostSink { sink };
    let mut c = compositor.lock();
    export_frames(
        &scene,
        &mut screen,
        camera.as_mut().map(|c| c as &mut dyn FrameSource),
        mix.as_mut(),
        &mut assets,
        &mut c,
        &mut sink,
        &settings,
        &mut |f| progress.report(f),
    )?;
    Ok(())
}
