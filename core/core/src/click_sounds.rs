//! Mouse-click sounds (recordings of real mice, in `core/core/sounds`) and their placement on
//! the output timeline.

use crate::pointer::{Click, MouseButton};
use crate::timeline::Timeline;

/// Sample rate of all click audio (Hz).
pub const SAMPLE_RATE: f64 = 48000.0;

/// Which click sound to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SoundSet {
    /// A plain mouse: a bright snap over a hollow knock, much like an MX Master.
    #[default]
    Mouse,
    /// A clicky mouse: a sharp double tick.
    Clicky,
    /// An Apple Magic Mouse: short and dry.
    MagicMouse,
}

/// The three sounds of a set.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickSounds {
    /// Button press.
    pub down: Vec<f32>,
    /// Button release.
    pub up: Vec<f32>,
    /// A quick press and release.
    pub click: Vec<f32>,
}

impl SoundSet {
    pub const ALL: [SoundSet; 3] = [SoundSet::Mouse, SoundSet::Clicky, SoundSet::MagicMouse];

    /// The set's press, release and whole-click recordings (16-bit mono WAV at 48 kHz).
    fn files(self) -> [&'static [u8]; 3] {
        macro_rules! set {
            ($dir:literal) => {
                [
                    include_bytes!(concat!("../sounds/", $dir, "/down.wav")).as_slice(),
                    include_bytes!(concat!("../sounds/", $dir, "/up.wav")).as_slice(),
                    include_bytes!(concat!("../sounds/", $dir, "/click.wav")).as_slice(),
                ]
            };
        }
        match self {
            SoundSet::Mouse => set!("mouse"),
            SoundSet::Clicky => set!("clicky"),
            SoundSet::MagicMouse => set!("magic-mouse"),
        }
    }

    /// The set's sounds.
    pub fn sounds(self) -> ClickSounds {
        let [down, up, click] = self.files().map(wav_samples);
        ClickSounds { down, up, click }
    }
}

/// The samples of a 16-bit PCM WAV (the first channel), as ±1 floats; empty if it isn't one.
fn wav_samples(bytes: &[u8]) -> Vec<f32> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Vec::new();
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let mut channels = 1usize;
    let mut bits = 0u16;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]]) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if id == b"fmt " && body.len() >= 16 {
            channels = usize::from(u16_at(at + 10)).max(1);
            bits = u16_at(at + 22);
        } else if id == b"data" && bits == 16 {
            return body
                .chunks_exact(2 * channels)
                .map(|f| f32::from(i16::from_le_bytes([f[0], f[1]])) / 32768.0)
                .collect();
        }
        // Chunks are padded to an even length.
        at += 8 + len + (len & 1);
    }
    Vec::new()
}

/// Kind of a placed click sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Down,
    Up,
    Click,
}

/// A click sound at an output time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    /// Output seconds.
    pub time: f64,
    pub kind: HitKind,
}

/// Places left-click sounds on the output timeline, skipping cut or fast parts.
pub fn hits(clicks: &[Click], timeline: &Timeline) -> Vec<Hit> {
    let audible = |s: f64| {
        let out = timeline.output_time(s)?;
        let speed = timeline
            .segment_at_output(out)
            .map_or(1.0, |seg| seg.clip.speed);
        (speed <= 2.0).then_some(out)
    };
    let mut out = Vec::new();
    for c in clicks.iter().filter(|c| c.button == MouseButton::Left) {
        let mut push = |s: f64, kind| {
            if let Some(time) = audible(s) {
                out.push(Hit { time, kind });
            }
        };
        match c.up_t {
            Some(up) if up - c.t < 0.25 => push(c.t, HitKind::Click),
            up => {
                push(c.t, HitKind::Down);
                if let Some(up) = up {
                    push(up, HitKind::Up);
                }
            }
        }
    }
    out.sort_by(|a, b| {
        a.time
            .partial_cmp(&b.time)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Mixes the hits into a mono track of `(duration + 0.2) s`.
pub fn render(hits: &[Hit], duration: f64, sounds: &ClickSounds, volume: f64) -> Vec<f32> {
    let frames = ((duration + 0.2) * SAMPLE_RATE) as usize;
    let mut track = vec![0.0_f32; frames];
    let gain = volume as f32;
    for hit in hits {
        let sound = match hit.kind {
            HitKind::Down => &sounds.down,
            HitKind::Up => &sounds.up,
            HitKind::Click => &sounds.click,
        };
        let start = (hit.time * SAMPLE_RATE) as usize;
        for (i, s) in sound.iter().enumerate() {
            let Some(slot) = track.get_mut(start + i) else {
                break;
            };
            *slot += s * gain;
        }
    }
    track
}

#[cfg(test)]
mod tests {
    #[test]
    fn sets_load() {
        for set in SoundSet::ALL {
            let s = set.sounds();
            for (part, x) in [("down", &s.down), ("up", &s.up), ("click", &s.click)] {
                // 30–250 ms of sound, loud enough to hear and never clipping.
                let ms = x.len() as f64 / SAMPLE_RATE * 1000.0;
                assert!((30.0..250.0).contains(&ms), "{set:?} {part}: {ms} ms");
                let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.3 && peak < 0.9, "{set:?} {part}: {peak}");
            }
            assert!(s.click.len() > s.down.len());
        }
    }

    use super::*;

    #[test]
    fn render_places_and_scales_sounds() {
        let sounds = ClickSounds {
            down: vec![1.0, 2.0],
            up: vec![3.0],
            click: vec![4.0, 5.0, 6.0],
        };
        let hits = [
            Hit {
                time: 0.0,
                kind: HitKind::Down,
            },
            Hit {
                time: 0.0,
                kind: HitKind::Up,
            },
            Hit {
                time: 0.1,
                kind: HitKind::Click,
            },
        ];
        let track = render(&hits, 0.0, &sounds, 0.5);
        assert_eq!(track.len(), 9600);
        assert_eq!(track[0], 0.5 + 1.5);
        assert_eq!(track[1], 1.0);
        let c = (0.1 * SAMPLE_RATE) as usize;
        assert_eq!(&track[c..c + 3], &[2.0, 2.5, 3.0]);
        assert_eq!(track.iter().filter(|v| **v != 0.0).count(), 5);
    }

    #[test]
    fn render_truncates_at_track_end() {
        let sounds = SoundSet::Mouse.sounds();
        let hits = [Hit {
            time: 0.19,
            kind: HitKind::Click,
        }];
        let track = render(&hits, 0.0, &sounds, 1.0);
        assert_eq!(track.len(), 9600);
        let start = (0.19 * SAMPLE_RATE) as usize;
        assert_eq!(track[start + 5], sounds.click[5]);
    }
}
