//! Captions, subtitle files and transcript editing.

use std::sync::Arc;

use screenshark_core as core;

use crate::types::*;

#[derive(uniffi::Record, Clone)]
pub struct CoreTimedText {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(uniffi::Record, Clone)]
pub struct CoreTranscriptWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub is_deleted: bool,
    pub is_hidden: bool,
}

#[derive(uniffi::Record)]
pub struct CoreCaptionLine {
    pub start: f64,
    pub end: f64,
    pub words: Vec<CoreTimedText>,
}

/// Maps source time to output time; `None` when the moment was cut.
#[uniffi::export(with_foreign)]
pub trait TimeMap: Send + Sync {
    fn output_time(&self, source_time: f64) -> Option<f64>;
}

/// Measures the rendered width of caption text.
#[uniffi::export(with_foreign)]
pub trait TextMeasure: Send + Sync {
    fn width(&self, text: String) -> f64;
}

fn segments_in(s: &[CoreTimedText]) -> Vec<core::CaptionSegment> {
    s.iter()
        .map(|s| core::CaptionSegment {
            start: s.start,
            end: s.end,
            text: s.text.clone(),
        })
        .collect()
}

fn words_in(w: &[CoreTranscriptWord]) -> Vec<core::TranscriptWord> {
    w.iter()
        .map(|w| core::TranscriptWord {
            start: w.start,
            end: w.end,
            text: w.text.clone(),
            is_deleted: w.is_deleted,
            is_hidden: w.is_hidden,
        })
        .collect()
}

fn lines_out(lines: Vec<core::CaptionLine>) -> Vec<CoreCaptionLine> {
    lines
        .into_iter()
        .map(|l| CoreCaptionLine {
            start: l.start,
            end: l.end,
            words: l
                .words
                .into_iter()
                .map(|w| CoreTimedText {
                    start: w.start,
                    end: w.end,
                    text: w.text,
                })
                .collect(),
        })
        .collect()
}

fn mapper(map: &Option<Arc<dyn TimeMap>>) -> impl Fn(f64) -> Option<f64> + '_ {
    move |s| match map {
        Some(m) => m.output_time(s),
        None => Some(s),
    }
}

/// Groups recognized words into caption segments.
#[uniffi::export]
pub fn caption_segments(
    words: Vec<CoreTimedText>,
    max_chars: u32,
    max_gap: f64,
    max_duration: f64,
) -> Vec<CoreTimedText> {
    let words: Vec<core::RecognizedWord> = words
        .iter()
        .map(|w| core::RecognizedWord {
            start: w.start,
            end: w.end,
            text: w.text.clone(),
        })
        .collect();
    let limits = core::captions::SegmentLimits {
        max_chars: max_chars as usize,
        max_gap,
        max_duration,
    };
    core::captions::caption_segments(&words, &limits)
        .into_iter()
        .map(|s| CoreTimedText {
            start: s.start,
            end: s.end,
            text: s.text,
        })
        .collect()
}

/// SRT text in output time; no map = identity.
#[uniffi::export]
pub fn srt(segments: Vec<CoreTimedText>, map: Option<Arc<dyn TimeMap>>) -> String {
    core::captions::srt(&segments_in(&segments), mapper(&map))
}

/// WebVTT text in output time; no map = identity.
#[uniffi::export]
pub fn webvtt(segments: Vec<CoreTimedText>, map: Option<Arc<dyn TimeMap>>) -> String {
    core::captions::webvtt(&segments_in(&segments), mapper(&map))
}

/// `hh:mm:ss<sep>fff`.
#[uniffi::export]
pub fn subtitle_timestamp(seconds: f64, separator: String) -> String {
    core::captions::timestamp(seconds, separator.chars().next().unwrap_or(','))
}

/// Index of the segment showing at `t`.
#[uniffi::export]
pub fn active_segment(t: f64, segments: Vec<CoreTimedText>) -> Option<u32> {
    core::captions::active_segment(t, &segments_in(&segments)).map(|i| i as u32)
}

/// Word-reveal progress 0…1.
#[uniffi::export]
pub fn reveal_progress(t: f64, segment: CoreTimedText) -> f64 {
    core::captions::reveal(t, &segments_in(&[segment])[0])
}

/// Recognized words with over-early starts corrected.
#[uniffi::export]
pub fn transcript_words(recognized: Vec<CoreTimedText>) -> Vec<CoreTranscriptWord> {
    let words: Vec<core::RecognizedWord> = recognized
        .iter()
        .map(|w| core::RecognizedWord {
            start: w.start,
            end: w.end,
            text: w.text.clone(),
        })
        .collect();
    core::captions::transcript_words(&words)
        .into_iter()
        .map(|w| CoreTranscriptWord {
            start: w.start,
            end: w.end,
            text: w.text,
            is_deleted: w.is_deleted,
            is_hidden: w.is_hidden,
        })
        .collect()
}

/// Caption lines from a transcript.
#[uniffi::export]
pub fn caption_lines(
    words: Vec<CoreTranscriptWord>,
    show_sound_labels: bool,
    measure: Option<Arc<dyn TextMeasure>>,
    max_width: f64,
) -> Vec<CoreCaptionLine> {
    let measure_fn = measure.map(|m| move |s: &str| m.width(s.to_string()));
    let options = core::captions::LineOptions {
        show_sound_labels,
        measure: measure_fn.as_ref().map(|f| f as &dyn Fn(&str) -> f64),
        max_width,
    };
    lines_out(core::captions::lines_from_transcript(
        &words_in(&words),
        &options,
    ))
}

/// Caption lines from plain caption segments.
#[uniffi::export]
pub fn caption_lines_from_segments(segments: Vec<CoreTimedText>) -> Vec<CoreCaptionLine> {
    lines_out(core::captions::lines_from_segments(&segments_in(&segments)))
}

/// Word indices grouped into paragraphs.
#[uniffi::export]
pub fn paragraphs(words: Vec<CoreTranscriptWord>) -> Vec<Vec<u32>> {
    core::captions::paragraphs(&words_in(&words))
        .into_iter()
        .map(|p| p.into_iter().map(|i| i as u32).collect())
        .collect()
}

/// Source ranges to cut for deleted words.
#[uniffi::export]
pub fn cut_ranges(words: Vec<CoreTranscriptWord>) -> Vec<CoreRange> {
    ranges_out(core::captions::cut_ranges(&words_in(&words), "en"))
}

/// Removes source ranges from clips.
#[uniffi::export]
pub fn remove_ranges(ranges: Vec<CoreRange>, clips: Vec<CoreClip>) -> Vec<CoreClip> {
    clips_out(&core::captions::remove_ranges(
        &ranges_in(&ranges),
        &clips_in(&clips),
    ))
}

/// Puts a source range back into clips.
#[uniffi::export]
pub fn restore_range(range: CoreRange, clips: Vec<CoreClip>) -> Vec<CoreClip> {
    clips_out(&core::captions::restore_range(
        range.into(),
        &clips_in(&clips),
    ))
}

/// Whether a word is a filler such as "um".
#[uniffi::export]
pub fn is_filler(text: String) -> bool {
    core::captions::is_filler(&text, "en")
}

/// Source ranges that tighten long pauses.
#[uniffi::export]
pub fn pause_cuts(words: Vec<CoreTranscriptWord>, threshold: f64, keep: f64) -> Vec<CoreRange> {
    ranges_out(core::captions::pause_cuts(
        &words_in(&words),
        threshold,
        keep,
    ))
}
