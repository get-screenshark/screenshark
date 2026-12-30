//! Voice activity detection (Silero, through whisper.cpp), so Whisper doesn't make up words
//! in silence or noise: audio outside speech is muted before recognition, and any word it
//! still finds there is dropped.
//!
//! Not whisper.cpp's own VAD option: that cuts the silences out before recognizing, and maps
//! segment times back but not the token times the words are built from.

use screenshark_core::RecognizedWord;
use whisper_rs::{WhisperVadContext, WhisperVadContextParams, WhisperVadParams};

use crate::WHISPER_RATE;

/// Kept on each side of detected speech (seconds), so word edges aren't clipped.
const PAD: f64 = 0.3;

pub(crate) const FILE_NAME: &str = "ggml-silero-v5.1.2.bin";
pub(crate) const URL: &str =
    "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin";
pub(crate) const APPROXIMATE_SIZE: u64 = 885_000;

/// Spans of speech in 16 kHz audio (seconds), padded and merged where they meet.
pub(crate) fn speech(model_path: &str, samples: &[f32]) -> Result<Vec<(f64, f64)>, String> {
    let mut params = WhisperVadContextParams::new();
    params.set_n_threads(std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as i32);
    let mut context = WhisperVadContext::new(model_path, params)
        .map_err(|e| format!("Couldn't load the speech detector: {e}"))?;
    let segments = context
        .segments_from_samples(WhisperVadParams::new(), samples)
        .map_err(|e| format!("Speech detection failed: {e}"))?;
    // Segment times are in centiseconds.
    let spans = segments
        .into_iter()
        .map(|s| (f64::from(s.start) / 100.0, f64::from(s.end) / 100.0));
    Ok(padded(spans))
}

fn padded(spans: impl IntoIterator<Item = (f64, f64)>) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (start, end) in spans {
        let (start, end) = ((start - PAD).max(0.0), end + PAD);
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Silences everything outside `speech`.
pub(crate) fn mute_outside(samples: &mut [f32], speech: &[(f64, f64)]) {
    let len = samples.len();
    let index = |t: f64| ((t * f64::from(WHISPER_RATE)) as usize).min(len);
    let mut from = 0;
    for &(start, end) in speech {
        samples[from..index(start).max(from)].fill(0.0);
        from = from.max(index(end));
    }
    samples[from..].fill(0.0);
}

/// The words that overlap `speech`. Overlapping, not inside: alignment can put a sentence's
/// last word a little late, while made-up words come in whole stretches of silence.
pub(crate) fn keep_spoken(
    words: Vec<RecognizedWord>,
    speech: &[(f64, f64)],
) -> Vec<RecognizedWord> {
    words
        .into_iter()
        .filter(|w| speech.iter().any(|&(a, b)| w.start < b && a < w.end))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_and_merges_spans() {
        assert_eq!(
            padded([(0.1, 1.0), (1.4, 2.0), (5.0, 6.0)]),
            [(0.0, 2.3), (4.7, 6.3)]
        );
    }

    #[test]
    fn mutes_only_outside_speech() {
        let rate = WHISPER_RATE as usize;
        let mut samples = vec![1.0f32; rate * 4];
        mute_outside(&mut samples, &[(1.0, 2.0)]);
        assert!(samples[..rate].iter().all(|&s| s == 0.0));
        assert!(samples[rate..rate * 2].iter().all(|&s| s == 1.0));
        assert!(samples[rate * 2..].iter().all(|&s| s == 0.0));

        let mut none = vec![1.0f32; rate];
        mute_outside(&mut none, &[]);
        assert!(none.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn drops_words_said_in_silence() {
        let word = |start, end, text: &str| RecognizedWord {
            start,
            end,
            text: text.into(),
        };
        let kept = keep_spoken(
            vec![
                word(0.5, 0.9, "Hello"),
                word(1.0, 1.6, "there."),
                word(3.0, 3.4, "Thank"),
                word(3.4, 3.8, "you."),
            ],
            &[(0.2, 1.2)],
        );
        let texts: Vec<_> = kept.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["Hello", "there."]);
    }
}
