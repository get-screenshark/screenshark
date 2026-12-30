//! Speech recognition for captions and transcripts, the same on every platform: Whisper
//! (through whisper.cpp) on the recording's audio, with word timings from DTW alignment, so
//! deleting a word in the transcript cuts close to where it was said. A voice activity detector
//! keeps it from finding words in silence.
//!
//! Models aren't bundled: [`download`] fetches one (and the detector) into a folder the app
//! chooses the first time it's needed.

mod vad;
mod words;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use screenshark_core::RecognizedWord;
use screenshark_media::audio::{AudioDecoder, SAMPLE_RATE};
use screenshark_media_ffmpeg::FfmpegAudioDecoder;
use whisper_rs::{
    DtwMode, DtwModelPreset, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
};

/// The sample rate Whisper listens at.
pub(crate) const WHISPER_RATE: u32 = 16_000;

/// A Whisper model (the multilingual ones, so any language can be recognized).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Model {
    /// About 150 MB; quick, good for clear speech.
    #[default]
    Base,
    /// About 490 MB; more accurate, about three times slower.
    Small,
}

impl Model {
    pub const ALL: [Model; 2] = [Model::Base, Model::Small];

    pub fn title(self) -> &'static str {
        match self {
            Model::Base => "Base",
            Model::Small => "Small",
        }
    }

    /// Download size in bytes, roughly (for showing before the download starts).
    pub fn approximate_size(self) -> u64 {
        match self {
            Model::Base => 148_000_000,
            Model::Small => 488_000_000,
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Model::Base => "ggml-base.bin",
            Model::Small => "ggml-small.bin",
        }
    }

    fn url(self) -> String {
        format!(
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
            self.file_name()
        )
    }

    fn dtw_preset(self) -> DtwModelPreset {
        match self {
            Model::Base => DtwModelPreset::Base,
            Model::Small => DtwModelPreset::Small,
        }
    }

    /// Where the model is kept in `dir`.
    pub fn path(self, dir: &Path) -> PathBuf {
        dir.join(self.file_name())
    }

    /// Whether the model, and the speech detector it's used with, are in `dir`.
    pub fn is_downloaded(self, dir: &Path) -> bool {
        self.download_size(dir) == 0
    }

    /// Roughly how many bytes [`download`] still has to fetch into `dir`.
    pub fn download_size(self, dir: &Path) -> u64 {
        let model = if self.path(dir).is_file() {
            0
        } else {
            self.approximate_size()
        };
        let detector = if dir.join(vad::FILE_NAME).is_file() {
            0
        } else {
            vad::APPROXIMATE_SIZE
        };
        model + detector
    }
}

/// Whisper's language code for a locale such as `"en-US"` or `"pt_BR"`; `None` (detect the
/// language) for `"auto"`, an empty locale or one Whisper doesn't know.
pub fn language_for_locale(locale: &str) -> Option<String> {
    let code = locale
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    (code != "auto" && whisper_rs::get_lang_id(&code).is_some()).then_some(code)
}

/// Downloads `model`, and the speech detector, into `dir` if they aren't there yet, reporting
/// progress 0…1. Returns the model's path.
pub fn download(
    model: Model,
    dir: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let files = [
        (model.url(), model.path(dir), model.approximate_size()),
        (
            vad::URL.to_string(),
            dir.join(vad::FILE_NAME),
            vad::APPROXIMATE_SIZE,
        ),
    ];
    let missing: Vec<_> = files
        .iter()
        .filter(|(_, path, _)| !path.is_file())
        .collect();
    let total = missing.iter().map(|(.., size)| size).sum::<u64>() as f64;
    let mut before = 0u64;
    for (url, path, size) in missing {
        fetch(url, path, *size, cancel, |f| {
            progress(((before as f64 + f * *size as f64) / total) as f32)
        })?;
        before += size;
    }
    Ok(model.path(dir))
}

/// Downloads `url` to `target` through a `.part` file, so an interrupted download is never
/// taken for a model. Reports progress 0…1.
fn fetch(
    url: &str,
    target: &Path,
    approximate_size: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<(), String> {
    let partial = target.with_extension("bin.part");
    let result = (|| {
        let response = ureq::get(url)
            .call()
            .map_err(|e| format!("Couldn't download the speech model: {e}"))?;
        let total = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(approximate_size);
        let mut body = response.into_body().into_reader();
        let mut file = std::fs::File::create(&partial).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 1 << 16];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".to_string());
            }
            let n = body
                .read(&mut buf)
                .map_err(|e| format!("The speech model download failed: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            progress((done as f64 / total as f64).min(1.0));
        }
        if done < total {
            return Err("The speech model download was cut short".to_string());
        }
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&partial, target).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// The words spoken in `audio` (any file FFmpeg reads), in file time. `language` is a Whisper
/// code (see [`language_for_locale`]); `None` detects it. The speech detector is expected next
/// to the model, where [`download`] puts it. Reports progress 0…1.
pub fn transcribe(
    model: Model,
    model_path: &Path,
    audio: &Path,
    language: Option<&str>,
    cancel: Arc<AtomicBool>,
    progress: impl FnMut(f32) + 'static,
) -> Result<Vec<RecognizedWord>, String> {
    let mut samples = load_audio(audio, &cancel)?;
    if samples.is_empty() {
        return Ok(Vec::new());
    }

    // Keeps whisper.cpp's model-loading chatter off stderr.
    whisper_rs::install_logging_hooks();
    let vad_path = model_path.with_file_name(vad::FILE_NAME);
    let vad_path = vad_path
        .to_str()
        .ok_or("The speech detector's path isn't valid text")?;
    let speech = vad::speech(vad_path, &samples)?;
    if speech.is_empty() {
        return Ok(Vec::new());
    }
    vad::mute_outside(&mut samples, &speech);
    let mut context_params = WhisperContextParameters::default();
    context_params.dtw_parameters.mode = DtwMode::ModelPreset {
        model_preset: model.dtw_preset(),
    };
    let path = model_path
        .to_str()
        .ok_or("The speech model's path isn't valid text")?;
    let context = WhisperContext::new_with_params(path, context_params)
        .map_err(|e| format!("Couldn't load the speech model: {e}"))?;
    let mut state = context
        .create_state()
        .map_err(|e| format!("Couldn't start speech recognition: {e}"))?;

    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    params.set_n_threads(threads as i32);
    params.set_language(Some(language.unwrap_or("auto")));
    params.set_token_timestamps(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    let mut progress = progress;
    params.set_progress_callback_safe(move |percent: i32| progress(percent as f32 / 100.0));
    // Not `set_abort_callback_safe`: in whisper-rs 0.16 its trampoline reads the closure as
    // the wrong type. The flag outlives the run: `cancel` is held until it returns.
    unsafe extern "C" fn should_abort(flag: *mut std::ffi::c_void) -> bool {
        unsafe { (*(flag as *const AtomicBool)).load(Ordering::Relaxed) }
    }
    unsafe {
        params.set_abort_callback(Some(should_abort));
        params.set_abort_callback_user_data(Arc::as_ptr(&cancel) as *mut std::ffi::c_void);
    }
    // Whisper leaves out "um" and "uh" unless the prompt has them; the transcript needs them
    // to offer removing filler words.
    if language == Some("en") {
        params.set_initial_prompt("Um, so, uh, I mean, like, you know, we're, um, ready.");
    }

    let result = state.full(params, &samples);
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".to_string());
    }
    result.map_err(|e| format!("Speech recognition failed: {e}"))?;
    Ok(vad::keep_spoken(
        words::from_state(&context, &state),
        &speech,
    ))
}

/// The file's audio as 16 kHz mono, the way Whisper takes it.
fn load_audio(path: &Path, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    let mut decoder = FfmpegAudioDecoder::open(path).map_err(|e| e.to_string())?;
    let total = (decoder.duration() * f64::from(SAMPLE_RATE)).round() as usize;
    // The decoder gives 48 kHz stereo: average each 3 frames' channels (a box filter, enough
    // ahead of a model that listens below 8 kHz).
    let step = (SAMPLE_RATE / WHISPER_RATE) as usize;
    let chunk = SAMPLE_RATE as usize;
    let mut buf = vec![0.0f32; chunk * 2];
    let mut out = Vec::with_capacity(total / step + 1);
    let mut position = 0usize;
    while position < total {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".to_string());
        }
        let n = (chunk.min(total - position) / step * step).max(step);
        decoder
            .read(position as f64 / f64::from(SAMPLE_RATE), &mut buf[..n * 2])
            .map_err(|e| e.to_string())?;
        for group in buf[..n * 2].chunks_exact(step * 2) {
            out.push(group.iter().sum::<f32>() / (step * 2) as f32);
        }
        position += n;
    }
    // Whisper tends to drop words said right at the end; a second of silence keeps them.
    if !out.is_empty() {
        out.resize(out.len() + WHISPER_RATE as usize, 0.0);
    }
    Ok(out)
}
