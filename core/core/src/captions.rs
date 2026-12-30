//! Captions, subtitle files and transcript editing.

use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_segmentation::UnicodeSegmentation;

use crate::geometry::clamp;
use crate::timeline::{Clip, TimeRange};

// ---------------------------------------------------------------------------------------------
// Text conventions

/// Number of user-perceived characters (extended grapheme clusters).
pub fn char_count(s: &str) -> usize {
    s.graphemes(true).count()
}

/// Unicode `Zs` or TAB.
pub fn is_blank(c: char) -> bool {
    c == '\t' || get_general_category(c) == GeneralCategory::SpaceSeparator
}

/// U+000A–U+000D, U+0085, U+2028, U+2029.
pub fn is_line_break(c: char) -> bool {
    matches!(c, '\u{0A}'..='\u{0D}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Unicode punctuation categories `Pc, Pd, Ps, Pe, Pi, Pf, Po`.
pub fn is_punctuation(c: char) -> bool {
    use GeneralCategory as G;
    matches!(
        get_general_category(c),
        G::ConnectorPunctuation
            | G::DashPunctuation
            | G::OpenPunctuation
            | G::ClosePunctuation
            | G::InitialPunctuation
            | G::FinalPunctuation
            | G::OtherPunctuation
    )
}

/// Removes characters (grapheme clusters made only of scalars matching `pred`) from both ends.
fn trim_graphemes(s: &str, pred: impl Fn(char) -> bool) -> &str {
    let matches = |g: &str| g.chars().all(&pred);
    let mut start = s.len();
    for (i, g) in s.grapheme_indices(true) {
        if !matches(g) {
            start = i;
            break;
        }
    }
    let rest = &s[start..];
    let mut end = 0;
    for (i, g) in rest.grapheme_indices(true).rev() {
        if !matches(g) {
            end = i + g.len();
            break;
        }
    }
    &rest[..end]
}

/// Removes blank characters from both ends.
pub fn trim_blank(s: &str) -> &str {
    trim_graphemes(s, is_blank)
}

/// Removes blank characters and line breaks from both ends.
pub fn trim_space(s: &str) -> &str {
    trim_graphemes(s, |c| is_blank(c) || is_line_break(c))
}

fn stable_sort_by_start<T>(items: &mut [T], start: impl Fn(&T) -> f64) {
    items.sort_by(|a, b| {
        start(a)
            .partial_cmp(&start(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

// ---------------------------------------------------------------------------------------------
// Recognized words and caption segments

/// A word from speech recognition, in source seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct RecognizedWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// A caption shown over a time span.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptionSegment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Limits for [`caption_segments`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentLimits {
    pub max_chars: usize,
    pub max_gap: f64,
    pub max_duration: f64,
}

impl Default for SegmentLimits {
    fn default() -> Self {
        Self {
            max_chars: 42,
            max_gap: 0.7,
            max_duration: 4.0,
        }
    }
}

/// Groups recognized words into caption segments.
pub fn caption_segments(words: &[RecognizedWord], limits: &SegmentLimits) -> Vec<CaptionSegment> {
    let mut sorted: Vec<&RecognizedWord> = words.iter().collect();
    stable_sort_by_start(&mut sorted, |w| w.start);

    struct Group<'a> {
        first_start: f64,
        last_end: f64,
        texts: Vec<&'a str>,
    }
    let mut out = Vec::new();
    let close = |g: &mut Option<Group>, out: &mut Vec<CaptionSegment>| {
        if let Some(g) = g.take() {
            out.push(CaptionSegment {
                start: g.first_start,
                end: g.last_end.max(g.first_start),
                text: g.texts.join(" "),
            });
        }
    };
    let mut group: Option<Group> = None;
    let mut length = 0usize;
    for w in sorted {
        let text = trim_space(&w.text);
        if text.is_empty() {
            continue;
        }
        let n = char_count(text);
        if let Some(g) = &group
            && (w.start - g.last_end > limits.max_gap
                || length + 1 + n > limits.max_chars
                || w.end - g.first_start > limits.max_duration)
        {
            close(&mut group, &mut out);
            length = 0;
        }
        match &mut group {
            Some(g) => {
                length += 1 + n;
                g.last_end = w.end;
                g.texts.push(text);
            }
            None => {
                length += n;
                group = Some(Group {
                    first_start: w.start,
                    last_end: w.end,
                    texts: vec![text],
                });
            }
        }
    }
    close(&mut group, &mut out);
    out
}

// ---------------------------------------------------------------------------------------------
// Subtitle files

/// Formats seconds as `hh:mm:ss<sep>fff`.
pub fn timestamp(seconds: f64, sep: char) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let hh = ms / 3_600_000;
    let mm = (ms / 60_000) % 60;
    let ss = (ms / 1000) % 60;
    let fff = ms % 1000;
    format!("{hh:02}:{mm:02}:{ss:02}{sep}{fff:03}")
}

/// Maps caption segments to output time; `map` returns `None` for cut moments.
pub fn mapped_segments(
    segments: &[CaptionSegment],
    map: impl Fn(f64) -> Option<f64>,
) -> Vec<CaptionSegment> {
    let mut sorted: Vec<&CaptionSegment> = segments.iter().collect();
    stable_sort_by_start(&mut sorted, |s| s.start);
    let mut out = Vec::new();
    for seg in sorted {
        if seg.end <= seg.start {
            continue;
        }
        let text = trim_space(&seg.text);
        if text.is_empty() {
            continue;
        }
        let (start, end) = (seg.start, seg.end);
        let steps = (((end - start) / 0.05).ceil() as u64).max(2);
        let mut first: Option<f64> = None;
        let mut latest: Option<f64> = None;
        for i in 0..=steps {
            let s = if i == steps {
                end - 1e-6
            } else {
                start + (end - start) * i as f64 / steps as f64
            };
            if let Some(v) = map(s) {
                first.get_or_insert(v);
                latest = Some(v);
            }
        }
        let (Some(a), Some(mut b)) = (first, latest) else {
            continue;
        };
        if let Some(v) = map(end) {
            b = v;
        }
        if b - a < 0.05 {
            continue;
        }
        out.push(CaptionSegment {
            start: a,
            end: b,
            text: text.to_string(),
        });
    }
    out
}

/// SubRip text for segments mapped through `map`.
pub fn srt(segments: &[CaptionSegment], map: impl Fn(f64) -> Option<f64>) -> String {
    let entries = mapped_segments(segments, map);
    if entries.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(entries.len() * 4);
    for (n, e) in entries.iter().enumerate() {
        lines.push((n + 1).to_string());
        lines.push(format!(
            "{} --> {}",
            timestamp(e.start, ','),
            timestamp(e.end, ',')
        ));
        lines.push(e.text.clone());
        lines.push(String::new());
    }
    lines.join("\n")
}

/// WebVTT text for segments mapped through `map`.
pub fn webvtt(segments: &[CaptionSegment], map: impl Fn(f64) -> Option<f64>) -> String {
    let mut lines = vec!["WEBVTT".to_string(), String::new()];
    for e in mapped_segments(segments, map) {
        lines.push(format!(
            "{} --> {}",
            timestamp(e.start, '.'),
            timestamp(e.end, '.')
        ));
        lines.push(e.text);
        lines.push(String::new());
    }
    lines.join("\n")
}

/// Index of the first segment with `start <= t < end`.
pub fn active_segment(t: f64, segments: &[CaptionSegment]) -> Option<usize> {
    segments.iter().position(|s| s.start <= t && t < s.end)
}

/// How much of a segment has been revealed at `t`, 0…1.
pub fn reveal(t: f64, segment: &CaptionSegment) -> f64 {
    if segment.end <= segment.start {
        return if t >= segment.start { 1.0 } else { 0.0 };
    }
    clamp(
        (t - segment.start) / (segment.end - segment.start),
        0.0,
        1.0,
    )
}

// ---------------------------------------------------------------------------------------------
// Transcript words

/// A word of an editable transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Its time is cut from the video.
    pub is_deleted: bool,
    /// Kept in the video, left out of captions.
    pub is_hidden: bool,
}

impl TranscriptWord {
    /// A visible, kept word.
    pub fn new(start: f64, end: f64, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            text: text.into(),
            is_deleted: false,
            is_hidden: false,
        }
    }

    /// Whether the word is a sound label such as `[music]` or `(laughs)`.
    pub fn is_sound_label(&self) -> bool {
        is_sound_label(&self.text)
    }
}

/// `[…]` or `(…)` after trimming blanks.
pub fn is_sound_label(text: &str) -> bool {
    let t = trim_blank(text);
    (t.starts_with('[') && t.ends_with(']')) || (t.starts_with('(') && t.ends_with(')'))
}

/// Number of vowel runs (`aeiouy`, either case), at least 1.
pub fn syllables(text: &str) -> usize {
    let is_vowel = |c: char| matches!(c.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y');
    let mut runs = 0;
    let mut in_run = false;
    for g in text.graphemes(true) {
        let vowel = g.chars().count() == 1 && g.chars().all(is_vowel);
        if vowel && !in_run {
            runs += 1;
        }
        in_run = vowel;
    }
    runs.max(1)
}

/// Transcript words from recognized words, with over-long starts pulled in.
pub fn transcript_words(recognized: &[RecognizedWord]) -> Vec<TranscriptWord> {
    recognized
        .iter()
        .map(|w| {
            let max_dur = syllables(&w.text).max(1) as f64 / 3.0;
            TranscriptWord::new(w.start.max(w.end - max_dur), w.end, w.text.clone())
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Caption lines

/// A word placed on a caption line.
#[derive(Debug, Clone, PartialEq)]
pub struct LineWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// One caption line.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptionLine {
    pub start: f64,
    pub end: f64,
    pub words: Vec<LineWord>,
}

impl CaptionLine {
    /// The words joined with single spaces.
    pub fn text(&self) -> String {
        self.words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Most characters on a caption line (spaces not counted).
pub const LINE_MAX_CHARS: usize = 42;
/// Longest time a caption line may span (s).
pub const LINE_MAX_SPAN: f64 = 7.0;
/// Longest gap after a line's first word before a new line starts (s).
pub const LINE_MAX_GAP: f64 = 1.0;
/// How long a line lingers after its last word (s).
pub const LINE_TAIL: f64 = 0.3;

/// Options for [`lines_from_transcript`].
pub struct LineOptions<'a> {
    pub show_sound_labels: bool,
    /// Text width measure; `None` = no width limit applies.
    pub measure: Option<&'a dyn Fn(&str) -> f64>,
    pub max_width: f64,
}

impl Default for LineOptions<'_> {
    fn default() -> Self {
        Self {
            show_sound_labels: true,
            measure: None,
            max_width: f64::INFINITY,
        }
    }
}

fn apply_tails(lines: &mut [CaptionLine]) {
    for i in 0..lines.len() {
        let next = lines.get(i + 1).map_or(f64::INFINITY, |l| l.start);
        lines[i].end = (lines[i].end + LINE_TAIL).min(next);
    }
}

fn finish_line(words: Vec<LineWord>) -> CaptionLine {
    CaptionLine {
        start: words[0].start,
        end: words[words.len() - 1].end,
        words,
    }
}

/// Breaks a transcript into caption lines.
pub fn lines_from_transcript(words: &[TranscriptWord], options: &LineOptions) -> Vec<CaptionLine> {
    let mut visible: Vec<&TranscriptWord> = words
        .iter()
        .filter(|w| {
            !w.is_deleted && !w.is_hidden && (options.show_sound_labels || !w.is_sound_label())
        })
        .collect();
    stable_sort_by_start(&mut visible, |w| w.start);

    let measure = |s: &str| options.measure.map_or(0.0, |m| m(s));
    let space = measure(" ");
    let mut lines = Vec::new();
    let mut line: Vec<LineWord> = Vec::new();
    let mut chars = 0usize;
    let mut width = 0.0;
    for w in visible {
        let text = trim_blank(&w.text);
        let n = char_count(text);
        let ww = measure(text);
        let has_line = !line.is_empty();
        let breaks = chars + n > LINE_MAX_CHARS
            || width + if has_line { space } else { 0.0 } + ww > options.max_width
            || (has_line && w.end - line[0].start > LINE_MAX_SPAN)
            || (has_line && w.start - line[0].end > LINE_MAX_GAP);
        let word = LineWord {
            start: w.start,
            end: w.end,
            text: text.to_string(),
        };
        if breaks {
            if !has_line {
                continue;
            }
            lines.push(finish_line(std::mem::replace(&mut line, vec![word])));
            chars = n;
            width = ww;
        } else {
            line.push(word);
            chars += n;
            width += if has_line { space } else { 0.0 } + ww;
        }
    }
    if !line.is_empty() {
        lines.push(finish_line(line));
    }
    apply_tails(&mut lines);
    lines
}

/// Caption lines from caption segments when there is no transcript.
pub fn lines_from_segments(segments: &[CaptionSegment]) -> Vec<CaptionLine> {
    let mut sorted: Vec<&CaptionSegment> = segments.iter().collect();
    stable_sort_by_start(&mut sorted, |s| s.start);
    sorted
        .into_iter()
        .map(|seg| {
            let pieces: Vec<&str> = seg.text.split(' ').filter(|p| !p.is_empty()).collect();
            let step = (seg.end - seg.start) / pieces.len().max(1) as f64;
            let words = pieces
                .iter()
                .enumerate()
                .map(|(j, p)| LineWord {
                    start: seg.start + j as f64 * step,
                    end: seg.start + (j + 1) as f64 * step,
                    text: (*p).to_string(),
                })
                .collect();
            CaptionLine {
                start: seg.start,
                end: seg.end,
                words,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Paragraphs

/// Groups word indices into paragraphs at long pauses and sentence ends.
pub fn paragraphs(words: &[TranscriptWord]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut sentences = 0usize;
    for (i, w) in words.iter().enumerate() {
        if let Some(&p) = current.last() {
            let gap = w.start - words[p].end;
            let ends = matches!(
                words[p].text.graphemes(true).next_back(),
                Some("." | "?" | "!")
            );
            if ends {
                sentences += 1;
            }
            if gap >= 2.0 || (ends && (gap >= 1.2 || sentences >= 4)) {
                out.push(std::mem::take(&mut current));
                sentences = 0;
            }
        }
        current.push(i);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Cutting deleted words

/// Extra time cut around a deleted word (s).
pub const CUT_PADDING: f64 = 0.04;
/// Distance kept from neighbouring kept words (s).
pub const CUT_NEIGHBOUR_GUARD: f64 = 0.03;
/// Cuts closer than this merge (s).
pub const CUT_MERGE_GAP: f64 = 0.06;

/// Source ranges to cut for the deleted words, as Screen Studio cuts them. Each run of
/// consecutive deleted words is cut with [`CUT_PADDING`] around it, kept [`CUT_NEIGHBOUR_GUARD`]
/// from the kept words on either side (or split halfway when they are closer than
/// [`CUT_MERGE_GAP`]); a run made only of filler words (in `locale`'s language) also swallows
/// the silence around it, up to the guard. Cuts closer than [`CUT_MERGE_GAP`] merge.
pub fn cut_ranges(words: &[TranscriptWord], locale: &str) -> Vec<TimeRange> {
    let mut sorted: Vec<&TranscriptWord> = words.iter().collect();
    stable_sort_by_start(&mut sorted, |w| w.start);
    let mut cuts: Vec<TimeRange> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        if !sorted[i].is_deleted {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < sorted.len() && sorted[j + 1].is_deleted {
            j += 1;
        }
        let (start, end) = (sorted[i].start, sorted[j].end);
        let prev = i.checked_sub(1).map(|p| sorted[p].end);
        let next = sorted.get(j + 1).map(|n| n.start);
        let fillers = sorted[i..=j].iter().all(|w| is_filler(&w.text, locale));
        let a = match prev {
            // Nothing kept before it: the silence leading in goes too.
            None => 0.0,
            Some(p) if start - p < CUT_MERGE_GAP => p + (start - p) / 2.0,
            Some(p) if fillers => p + CUT_NEIGHBOUR_GUARD,
            Some(p) => (start - CUT_PADDING).max(p + CUT_NEIGHBOUR_GUARD),
        };
        let b = match next {
            None => end + CUT_PADDING,
            Some(n) if n - end < CUT_MERGE_GAP => end + (n - end) / 2.0,
            Some(n) if fillers => n - CUT_NEIGHBOUR_GUARD,
            Some(n) => (end + CUT_PADDING).min(n - CUT_NEIGHBOUR_GUARD),
        };
        let a = a.max(0.0);
        if b > a {
            cuts.push(TimeRange::new(a, b.max(a)));
        }
        i = j + 1;
    }
    let mut out: Vec<TimeRange> = Vec::new();
    for c in cuts {
        match out.last_mut() {
            Some(prev) if c.lo <= prev.hi + CUT_MERGE_GAP => prev.hi = prev.hi.max(c.hi),
            _ => out.push(c),
        }
    }
    out
}

/// Clip remnants shorter than this are dropped when cutting (s).
pub const MIN_REMNANT: f64 = 0.1;
/// A restored range this close to a clip edge snaps to it (s).
pub const RESTORE_SNAP: f64 = 0.1;

/// Removes each range from the clips, splitting clips as needed.
pub fn remove_ranges(ranges: &[TimeRange], clips: &[Clip]) -> Vec<Clip> {
    let mut current = clips.to_vec();
    for r in ranges {
        let mut next = Vec::with_capacity(current.len() + 1);
        for c in current {
            if !c.overlaps(r.lo, r.hi) {
                next.push(c);
                continue;
            }
            if r.lo - c.start >= MIN_REMNANT {
                next.push(Clip {
                    end: r.lo,
                    trimmed_end: 0.0,
                    ..c.clone()
                });
            }
            if c.end - r.hi >= MIN_REMNANT {
                next.push(Clip {
                    start: r.hi,
                    trimmed_start: 0.0,
                    ..c.with_new_id()
                });
            }
        }
        current = next;
    }
    current
}

/// Puts a previously cut range back into the clips.
pub fn restore_range(range: TimeRange, clips: &[Clip]) -> Vec<Clip> {
    if clips.is_empty() {
        return vec![Clip::new(range.lo, range.hi)];
    }
    let mut sorted = clips.to_vec();
    stable_sort_by_start(&mut sorted, |c| c.start);
    // Edges of neighbouring clips close by are joined rather than leaving a sliver.
    let mut range = range;
    for c in &sorted {
        if range.lo > c.end && range.lo - c.end <= RESTORE_SNAP {
            range.lo = c.end;
        }
        if c.start > range.hi && c.start - range.hi <= RESTORE_SNAP {
            range.hi = c.start;
        }
    }
    if let Some(c) = sorted.iter_mut().rev().find(|c| c.end <= range.lo + 0.001) {
        c.end = c.end.max(range.hi);
    } else {
        sorted[0].start = sorted[0].start.min(range.lo);
    }
    let mut joined: Vec<Clip> = Vec::with_capacity(sorted.len());
    for c in sorted {
        if let Some(last) = joined.last_mut()
            && ((c.start - last.end).abs() < 0.002 || c.start < last.end)
            && c.speed == last.speed
        {
            last.end = last.end.max(c.end);
            continue;
        }
        joined.push(c);
    }
    joined
}

// ---------------------------------------------------------------------------------------------
// Fillers and pauses

/// Filler words ("tier 1" in Screen Studio) per language; other languages use English.
const FILLERS: [(&str, &[&str]); 8] = [
    (
        "en",
        &[
            "um", "uh", "er", "ah", "hmm", "mhmm", "mm", "mmm", "huh", "uh-huh", "erm", "umm",
            "uhh",
        ],
    ),
    ("de", &["äh", "ähm", "hm", "mhm", "öh", "öhm"]),
    ("fr", &["euh", "hein", "ben", "bah"]),
    ("es", &["eh", "em", "este", "mmm"]),
    ("pt", &["é", "hã", "ãh", "hum"]),
    ("it", &["ehm", "eh", "mah"]),
    ("pl", &["yyy", "eee", "hmm", "yhm"]),
    ("nl", &["uh", "uhm", "eh", "ehm"]),
];

/// The filler words of `locale`'s language (e.g. `"de-DE"`), English when not listed.
pub fn filler_words(locale: &str) -> &'static [&'static str] {
    let lang = locale.get(..2).unwrap_or("en").to_lowercase();
    FILLERS
        .iter()
        .find(|(l, _)| *l == lang)
        .unwrap_or(&FILLERS[0])
        .1
}

/// Whether `text` is a filler word in `locale`'s language: lowercased, with everything but
/// letters, digits, spaces and hyphens removed.
pub fn is_filler(text: &str, locale: &str) -> bool {
    let lower = text.to_lowercase();
    let core: String = lower
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '-')
        .collect();
    let core = core.trim();
    !core.is_empty() && filler_words(locale).contains(&core)
}

/// Shortest pause worth cutting (s).
pub const PAUSE_THRESHOLD: f64 = 1.0;
/// Default time kept on each side of a cut pause (s).
pub const PAUSE_KEEP: f64 = 0.1;

/// Ranges to cut for long pauses between kept words.
pub fn pause_cuts(words: &[TranscriptWord], threshold: f64, keep: f64) -> Vec<TimeRange> {
    let mut kept: Vec<&TranscriptWord> = words.iter().filter(|w| !w.is_deleted).collect();
    stable_sort_by_start(&mut kept, |w| w.start);
    kept.windows(2)
        .filter(|p| p[1].start - p[0].end >= threshold)
        .filter_map(|p| {
            let (lo, hi) = (p[0].end + keep, p[1].start - keep);
            (hi > lo).then_some(TimeRange::new(lo, hi))
        })
        .collect()
}
