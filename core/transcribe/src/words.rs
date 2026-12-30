//! Whisper's tokens to words: tokens are pieces of words, and one that starts with a space
//! starts a new word. Sound labels (`[Music]`, `(upbeat music)`) stay one word, as the caption
//! code expects. Segments Whisper is barely sure of are left out: on mumbling or muffled audio
//! it guesses at words in made-up languages.

use screenshark_core::RecognizedWord;
use screenshark_core::captions::syllables;
use whisper_rs::{WhisperContext, WhisperState};

/// One text token, with its times in seconds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub bytes: Vec<u8>,
    pub t0: f64,
    pub t1: f64,
    /// When DTW alignment places the token (seconds), if it ran.
    pub dtw: Option<f64>,
}

/// The recognized words of a finished run.
pub(crate) fn from_state(context: &WhisperContext, state: &WhisperState) -> Vec<RecognizedWord> {
    // Ids from end-of-text up are special: timestamps, language and task markers.
    let first_special = context.token_eot();
    let mut tokens = Vec::new();
    for segment in state.as_iter() {
        let mut segment_tokens = Vec::new();
        let mut probabilities = Vec::new();
        for i in 0..segment.n_tokens() {
            let Some(token) = segment.get_token(i) else {
                continue;
            };
            if token.token_id() >= first_special {
                continue;
            }
            let Ok(bytes) = token.to_bytes() else {
                continue;
            };
            let data = token.token_data();
            probabilities.push(token.token_probability());
            segment_tokens.push(Token {
                bytes: bytes.to_vec(),
                t0: data.t0 as f64 / 100.0,
                t1: data.t1 as f64 / 100.0,
                dtw: (data.t_dtw >= 0).then(|| data.t_dtw as f64 / 100.0),
            });
        }
        if is_confident(&probabilities) {
            tokens.extend(segment_tokens);
        }
    }
    group(&tokens)
}

/// Least average token probability a segment is kept with. Real speech, even quiet and
/// unclear, measured 0.5 and up; guesses at mumbling, 0.02 and less.
const MIN_CONFIDENCE: f32 = 0.2;

fn is_confident(probabilities: &[f32]) -> bool {
    !probabilities.is_empty()
        && probabilities.iter().sum::<f32>() / probabilities.len() as f32 >= MIN_CONFIDENCE
}

/// Shortest a word may be (seconds).
const MIN_WORD: f64 = 0.05;

pub(crate) fn group(tokens: &[Token]) -> Vec<RecognizedWord> {
    // Gather each word's bytes (a character can be split across tokens) and its tokens' times.
    struct Draft {
        bytes: Vec<u8>,
        start: f64,
        end: f64,
        aligned: bool,
    }
    let mut drafts: Vec<Draft> = Vec::new();
    for t in tokens {
        let starts_word = t.bytes.first() == Some(&b' ');
        let in_label = drafts.last().is_some_and(|d| is_open_label(&d.bytes));
        match drafts.last_mut() {
            Some(d) if !starts_word || in_label => {
                d.bytes.extend_from_slice(&t.bytes);
                d.end = d.end.max(t.t1);
            }
            _ => drafts.push(Draft {
                bytes: t.bytes.clone(),
                start: t.dtw.unwrap_or(t.t0),
                end: t.t1,
                aligned: t.dtw.is_some(),
            }),
        }
    }

    let drafts: Vec<(String, Draft)> = drafts
        .into_iter()
        .map(|d| (String::from_utf8_lossy(&d.bytes).trim().to_string(), d))
        // `[BLANK_AUDIO]` is whisper.cpp's "nothing said here", not a sound to label.
        .filter(|(text, _)| !text.is_empty() && !text.eq_ignore_ascii_case("[BLANK_AUDIO]"))
        .collect();
    (0..drafts.len())
        .map(|i| {
            let (text, d) = &drafts[i];
            let next = drafts.get(i + 1).map_or(f64::INFINITY, |(_, n)| n.start);
            // Aligned, a word runs until the next starts, but no longer than it takes to say
            // (a third of a second a syllable, as the caption code reckons): Whisper's own end
            // times are often off by more than a word. Unaligned, they're all there is.
            let latest = if d.aligned {
                d.start + syllables(text) as f64 / 3.0
            } else {
                d.end
            };
            // Aligned to the same moment as the next: as short as a word can be.
            let end = if next > d.start {
                latest.min(next)
            } else {
                d.start
            };
            RecognizedWord {
                start: d.start,
                end: end.max(d.start + MIN_WORD),
                text: text.clone(),
            }
        })
        .collect()
}

/// Whether the text opens a sound label it hasn't closed yet.
fn is_open_label(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    (text.starts_with('[') && !text.ends_with(']'))
        || (text.starts_with('(') && !text.ends_with(')'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str, t0: f64, t1: f64, dtw: Option<f64>) -> Token {
        Token {
            bytes: text.as_bytes().to_vec(),
            t0,
            t1,
            dtw,
        }
    }

    fn texts(words: &[RecognizedWord]) -> Vec<&str> {
        words.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn keeps_only_segments_it_is_sure_of() {
        assert!(is_confident(&[0.9, 0.3, 0.6]));
        assert!(!is_confident(&[0.02, 0.01, 0.4]));
        assert!(!is_confident(&[]));
    }

    #[test]
    fn joins_pieces_of_a_word() {
        let words = group(&[
            token(" Hel", 0.0, 0.2, None),
            token("lo", 0.2, 0.4, None),
            token(",", 0.4, 0.45, None),
            token(" world", 0.5, 0.9, None),
        ]);
        assert_eq!(texts(&words), ["Hello,", "world"]);
        assert_eq!((words[0].start, words[0].end), (0.0, 0.45));
        assert_eq!((words[1].start, words[1].end), (0.5, 0.9));
    }

    #[test]
    fn aligned_words_run_to_the_next_but_not_through_a_pause() {
        let words = group(&[
            token(" one", 0.0, 0.1, Some(0.3)),
            token(" two", 1.0, 1.6, Some(0.5)),
            token(" three", 1.0, 1.6, Some(4.0)),
        ]);
        assert_eq!((words[0].start, words[0].end), (0.3, 0.5));
        // One syllable: a third of a second, not the 3.5 s up to "three".
        assert_eq!(words[1].start, 0.5);
        assert!((words[1].end - (0.5 + 1.0 / 3.0)).abs() < 1e-9);
        assert!((words[2].end - (4.0 + 1.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn keeps_sound_labels_whole() {
        let words = group(&[
            token(" (", 0.0, 0.1, None),
            token("upbeat", 0.1, 0.5, None),
            token(" music", 0.5, 0.9, None),
            token(")", 0.9, 1.0, None),
            token(" Hi", 1.2, 1.4, None),
        ]);
        assert_eq!(texts(&words), ["(upbeat music)", "Hi"]);

        let blank = group(&[
            token(" [", 0.0, 0.1, None),
            token("BLANK", 0.1, 0.5, None),
            token("_AUDIO", 0.5, 0.9, None),
            token("]", 0.9, 1.0, None),
            token(" [Music]", 1.0, 2.0, None),
        ]);
        assert_eq!(texts(&blank), ["[Music]"]);
    }

    #[test]
    fn joins_a_character_split_across_tokens() {
        let e_acute = "é".as_bytes();
        let words = group(&[
            Token {
                bytes: [b" caf".as_slice(), &e_acute[..1]].concat(),
                t0: 0.0,
                t1: 0.3,
                dtw: None,
            },
            Token {
                bytes: e_acute[1..].to_vec(),
                t0: 0.3,
                t1: 0.4,
                dtw: None,
            },
        ]);
        assert_eq!(texts(&words), ["café"]);
    }

    #[test]
    fn never_gives_an_empty_or_backwards_word() {
        let words = group(&[
            token(" ", 0.0, 0.1, None),
            token(" a", 0.5, 0.5, Some(0.5)),
            token(" b", 0.4, 0.6, Some(0.4)),
            token(" c", 0.4, 0.6, Some(0.4)),
        ]);
        assert_eq!(texts(&words), ["a", "b", "c"]);
        assert_eq!(words[1].end, 0.4 + MIN_WORD);
        assert!(words.iter().all(|w| w.end >= w.start + MIN_WORD));
    }
}
