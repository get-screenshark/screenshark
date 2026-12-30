//! The export's soundtrack, mixed the way the Mac app's composition mixes it:
//!
//! - **Microphone** and **system audio** follow the clips, played at each clip's speed with the
//!   pitch kept, at each clip's microphone or system audio volume (0–1, as Screen Studio has
//!   no project-wide volumes); the microphone falls silent under voiceovers that mute it.
//! - **Voiceovers** play from their output time (independent) or from where the recording they
//!   were spoken over now plays (synchronized), at their volume.
//! - **Music** loops to the end at its volume, without a fade (cut off at the end, as Screen
//!   Studio plays it).
//! - **Click sounds** (recordings of real mice) are placed at the clicks' output times.
//!
//! Everything is 48 kHz stereo, `f32` interleaved, rendered block by block so long recordings
//! never sit in memory whole.

use std::path::{Path, PathBuf};

use screenshark_core::ProjectPackage;
use screenshark_core::click_sounds;
use screenshark_core::package::project::VoiceoverAttachment;
use screenshark_core::package::style::MicPreset;
use screenshark_core::package::{InputEvents, Project, RecordingMetadata};
use screenshark_core::timeline::Timeline;
use signalsmith_stretch::Stretch;

use crate::MediaError;

/// Output sample rate.
pub const SAMPLE_RATE: u32 = 48_000;
const RATE: f64 = SAMPLE_RATE as f64;
/// Frames per block when stretching.
const BLOCK: usize = 4096;

/// Reads an audio file as 48 kHz stereo `f32`, interleaved.
pub trait AudioDecoder {
    /// Length of the file in seconds.
    fn duration(&self) -> f64;

    /// Fills `out` with the `out.len() / 2` frames starting at `t` seconds of file time;
    /// silence where the file has no audio. Sequential reads are fastest.
    fn read(&mut self, t: f64, out: &mut [f32]) -> Result<(), MediaError>;
}

/// Opens audio files for the mix.
pub type AudioOpener<'a> = dyn FnMut(&Path) -> Result<Box<dyn AudioDecoder>, MediaError> + 'a;

fn frame_at(seconds: f64) -> u64 {
    (seconds.max(0.0) * RATE).round() as u64
}

/// The microphone file to use: the processed one for the preset if it exists, else the raw one.
pub fn microphone_file(
    package: &ProjectPackage,
    meta: &RecordingMetadata,
    preset: MicPreset,
) -> Option<PathBuf> {
    let raw = package.file(meta.microphone_file.as_deref())?;
    let name = match preset {
        MicPreset::Off => return Some(raw),
        MicPreset::Standard => "standard",
        MicPreset::Loud => "loud",
        MicPreset::NoiseReduction => "noiseReduction",
        MicPreset::Podcast => "podcast",
    };
    let processed = package
        .recording_folder()
        .join(format!("microphone-{name}.m4a"));
    Some(if processed.exists() { processed } else { raw })
}

/// The music file: an absolute path, `assets/…` inside the package, or a name in
/// `music_folder`.
pub fn music_file(
    name: &str,
    package: &ProjectPackage,
    music_folder: Option<&Path>,
) -> Option<PathBuf> {
    let path = if Path::new(name).is_absolute() {
        PathBuf::from(name)
    } else if name.starts_with("assets/") {
        package.path.join(name)
    } else {
        music_folder?.join(name)
    };
    path.exists().then_some(path)
}

/// One input to the mix.
trait Track {
    /// Adds this track's output frames `[start, start + out.len() / 2)` into `out`.
    fn add(&mut self, start: u64, out: &mut [f32]) -> Result<(), MediaError>;
}

fn add_scaled(out: &mut [f32], src: &[f32], gain: f32) {
    for (o, s) in out.iter_mut().zip(src) {
        *o += s * gain;
    }
}

/// A piece of a clip-following track: output frames `[out_start, out_end)` play source time
/// from `src_start` at `speed`.
#[derive(Debug, Clone, Copy)]
struct Segment {
    out_start: u64,
    out_end: u64,
    src_start: f64,
    speed: f64,
    gain: f32,
}

/// Pitch-preserving playback of one sped-up segment, rendered in order.
struct Stretcher {
    segment: usize,
    stretch: Stretch,
    /// Source frames read so far, counted from the segment's start.
    read: u64,
    /// Output frames produced so far, pre-roll included.
    produced: u64,
    /// Pre-roll frames still to drop.
    discard: usize,
    /// The next output frame (relative to the segment) this will produce.
    next: u64,
}

/// Microphone or system audio, following the clips.
struct ClipTrack {
    decoder: Box<dyn AudioDecoder>,
    segments: Vec<Segment>,
    /// Output frame ranges where this track is silent.
    muted: Vec<(u64, u64)>,
    stretcher: Option<Stretcher>,
}

impl ClipTrack {
    /// Source audio of `segment` from `offset` source frames into it; silence past its end.
    fn read_source(
        decoder: &mut dyn AudioDecoder,
        seg: &Segment,
        offset: u64,
        out: &mut [f32],
    ) -> Result<(), MediaError> {
        decoder.read(seg.src_start + offset as f64 / RATE, out)?;
        let length = ((seg.out_end - seg.out_start) as f64 * seg.speed).round() as u64;
        let keep = length.saturating_sub(offset) as usize * 2;
        if keep < out.len() {
            out[keep..].fill(0.0);
        }
        Ok(())
    }

    /// `out.len() / 2` stretched frames of segment `index`, starting `offset` frames into it.
    fn stretched(&mut self, index: usize, offset: u64, out: &mut [f32]) -> Result<(), MediaError> {
        let seg = self.segments[index];
        let fresh = !self
            .stretcher
            .as_ref()
            .is_some_and(|s| s.segment == index && s.next == offset);
        if fresh {
            let mut stretch = Stretch::preset_default(2, SAMPLE_RATE);
            // Pre-roll so the processing time starts at the segment's first sample.
            let latency = stretch.input_latency();
            let source = (offset as f64 * seg.speed).round() as u64;
            let mut input = vec![0.0; latency * 2];
            Self::read_source(self.decoder.as_mut(), &seg, source, &mut input)?;
            stretch.seek(&input, seg.speed);
            self.stretcher = Some(Stretcher {
                segment: index,
                read: source + latency as u64,
                produced: offset,
                discard: stretch.output_latency(),
                stretch,
                next: offset,
            });
        }
        let s = self.stretcher.as_mut().expect("set above");
        let mut written = 0;
        let mut block = Vec::new();
        let mut input = Vec::new();
        while written < out.len() / 2 {
            let n = (out.len() / 2 - written + s.discard).min(BLOCK);
            // Feed input in step with output so the two never drift apart.
            let target = ((s.produced + n as u64) as f64 * seg.speed).round() as u64
                + s.stretch.input_latency() as u64;
            let take = target.saturating_sub(s.read) as usize;
            input.resize(take * 2, 0.0);
            Self::read_source(self.decoder.as_mut(), &seg, s.read, &mut input)?;
            s.read += take as u64;
            block.resize(n * 2, 0.0);
            s.stretch.process(&input, &mut block);
            s.produced += n as u64;
            let skip = s.discard.min(n);
            s.discard -= skip;
            let usable = &block[skip * 2..];
            out[written * 2..written * 2 + usable.len()].copy_from_slice(usable);
            written += usable.len() / 2;
        }
        s.next = offset + (out.len() / 2) as u64;
        Ok(())
    }
}

impl Track for ClipTrack {
    fn add(&mut self, start: u64, out: &mut [f32]) -> Result<(), MediaError> {
        let end = start + (out.len() / 2) as u64;
        for index in 0..self.segments.len() {
            let seg = self.segments[index];
            let (a, b) = (start.max(seg.out_start), end.min(seg.out_end));
            if a >= b {
                continue;
            }
            let mut buf = vec![0.0; (b - a) as usize * 2];
            let offset = a - seg.out_start;
            if seg.speed == 1.0 {
                Self::read_source(self.decoder.as_mut(), &seg, offset, &mut buf)?;
            } else {
                self.stretched(index, offset, &mut buf)?;
            }
            for (i, frame) in buf.as_chunks::<2>().0.iter().enumerate() {
                let f = a + i as u64;
                if self.muted.iter().any(|&(lo, hi)| lo <= f && f < hi) {
                    continue;
                }
                let o = (f - start) as usize * 2;
                out[o] += frame[0] * seg.gain;
                out[o + 1] += frame[1] * seg.gain;
            }
        }
        Ok(())
    }
}

/// A file played once from an output frame (voiceovers).
struct PlacedTrack {
    decoder: Box<dyn AudioDecoder>,
    out_start: u64,
    out_end: u64,
    gain: f32,
}

impl Track for PlacedTrack {
    fn add(&mut self, start: u64, out: &mut [f32]) -> Result<(), MediaError> {
        let end = start + (out.len() / 2) as u64;
        let (a, b) = (start.max(self.out_start), end.min(self.out_end));
        if a >= b {
            return Ok(());
        }
        let mut buf = vec![0.0; (b - a) as usize * 2];
        self.decoder
            .read((a - self.out_start) as f64 / RATE, &mut buf)?;
        let o = (a - start) as usize * 2;
        add_scaled(&mut out[o..o + buf.len()], &buf, self.gain);
        Ok(())
    }
}

/// Music looped to the end at a constant volume.
struct MusicTrack {
    decoder: Box<dyn AudioDecoder>,
    length: u64,
    gain: f32,
}

impl Track for MusicTrack {
    fn add(&mut self, start: u64, out: &mut [f32]) -> Result<(), MediaError> {
        let n = (out.len() / 2) as u64;
        let mut f = start;
        while f < start + n {
            let within = f % self.length;
            let run = (self.length - within).min(start + n - f);
            let mut buf = vec![0.0; run as usize * 2];
            self.decoder.read(within as f64 / RATE, &mut buf)?;
            let o = (f - start) as usize * 2;
            add_scaled(&mut out[o..o + buf.len()], &buf, self.gain);
            f += run;
        }
        Ok(())
    }
}

/// A mono track already laid out in output time (click sounds).
struct BufferTrack {
    samples: Vec<f32>,
}

impl Track for BufferTrack {
    fn add(&mut self, start: u64, out: &mut [f32]) -> Result<(), MediaError> {
        for (i, frame) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if let Some(&s) = self.samples.get(start as usize + i) {
                frame[0] += s;
                frame[1] += s;
            }
        }
        Ok(())
    }
}

/// The soundtrack of an export, rendered in order.
pub struct AudioMix {
    tracks: Vec<Box<dyn Track>>,
    position: u64,
    total: u64,
}

impl AudioMix {
    /// Sets up the mix for `project`. Files that are missing or muted are left out; `open`
    /// opens the ones that play. Music named without a path is looked up in `music_folder`.
    pub fn new(
        package: &ProjectPackage,
        project: &Project,
        meta: &RecordingMetadata,
        events: &InputEvents,
        open: &mut AudioOpener<'_>,
        music_folder: Option<&Path>,
    ) -> Result<Self, MediaError> {
        let clips: Vec<_> = project.clips.iter().map(|c| c.to_model()).collect();
        let timeline = Timeline::new(&clips);
        let total = frame_at(timeline.duration);
        let audio = &project.style.audio;
        // A clip that plays a run of typing faster (split out and resolved at its start).
        let is_typing_speed_up = |c: &screenshark_core::timeline::Clip| {
            c.speed != 1.0
                && project
                    .resolved_typing
                    .contains(&screenshark_core::editor::typing_key(c.start))
        };
        let mut tracks: Vec<Box<dyn Track>> = Vec::new();

        // Voiceovers first: the microphone needs their ranges.
        let mut muting = Vec::new();
        for vo in &project.voiceovers {
            let path = package.path.join(&vo.file);
            if !path.exists() {
                continue;
            }
            let at = match vo.attachment {
                VoiceoverAttachment::Independent => vo.output_start,
                VoiceoverAttachment::Synchronized => timeline.nearest_output_time(vo.start),
            };
            if at >= timeline.duration {
                continue;
            }
            let decoder = open(&path)?;
            let length = decoder.duration().min(timeline.duration - at);
            let (out_start, out_end) = (frame_at(at), frame_at(at + length));
            if vo.mute_original {
                muting.push((out_start, out_end));
            }
            tracks.push(Box::new(PlacedTrack {
                decoder,
                out_start,
                out_end,
                gain: vo.volume as f32,
            }));
        }

        let sources = [
            (
                microphone_file(package, meta, audio.mic_preset),
                audio.mute_microphone,
                true,
            ),
            (
                package.file(meta.system_audio_file.as_deref()),
                audio.mute_system,
                false,
            ),
        ];
        for (path, muted, is_mic) in sources {
            let Some(path) = path.filter(|p| !muted && p.exists()) else {
                continue;
            };
            let segments = timeline
                .segments
                .iter()
                .map(|seg| Segment {
                    out_start: frame_at(seg.output_start),
                    out_end: frame_at(seg.output_end),
                    src_start: seg.clip.start,
                    speed: seg.clip.speed,
                    gain: if is_mic && audio.mute_typing && is_typing_speed_up(&seg.clip) {
                        0.0
                    } else if is_mic {
                        seg.clip.volume
                    } else {
                        seg.clip.system_volume
                    } as f32,
                })
                .collect();
            tracks.push(Box::new(ClipTrack {
                decoder: open(&path)?,
                segments,
                muted: if is_mic { muting.clone() } else { Vec::new() },
                stretcher: None,
            }));
        }

        if let Some(name) = audio.music.as_deref().filter(|_| !audio.mute_music)
            && let Some(path) = music_file(name, package, music_folder)
        {
            let decoder = open(&path)?;
            let length = frame_at(decoder.duration());
            if length > 0 {
                tracks.push(Box::new(MusicTrack {
                    decoder,
                    length,
                    gain: audio.music_volume as f32,
                }));
            }
        }

        if let Some(set) = project.style.cursor.click_sound.set() {
            let hits = click_sounds::hits(&events.scene_clicks(), &timeline);
            if !hits.is_empty() {
                let samples = click_sounds::render(
                    &hits,
                    timeline.duration,
                    &set.sounds(),
                    project.style.cursor.click_volume,
                );
                tracks.push(Box::new(BufferTrack { samples }));
            }
        }

        Ok(Self {
            tracks,
            position: 0,
            total,
        })
    }

    /// Whether anything plays.
    pub fn is_silent(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Length of the soundtrack in frames.
    pub fn total_frames(&self) -> u64 {
        self.total
    }

    /// Frames rendered so far.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Continues rendering from `frame` (playing from a point, as a preview does).
    pub fn seek(&mut self, frame: u64) {
        self.position = frame.min(self.total);
    }

    /// Renders the frames from the current position up to `frame` (at most the end).
    pub fn render_until(&mut self, frame: u64) -> Result<Vec<f32>, MediaError> {
        let end = frame.min(self.total);
        let n = end.saturating_sub(self.position) as usize;
        let mut out = vec![0.0; n * 2];
        if n > 0 {
            for track in &mut self.tracks {
                track.add(self.position, &mut out)?;
            }
            self.position = end;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a test file contains.
    enum Signal {
        /// Its own time in seconds.
        Ramp,
        /// A sine wave: frequency (Hz) and amplitude.
        Sine(f64, f32),
    }

    struct Tone {
        signal: Signal,
        seconds: f64,
    }

    impl AudioDecoder for Tone {
        fn duration(&self) -> f64 {
            self.seconds
        }
        fn read(&mut self, t: f64, out: &mut [f32]) -> Result<(), MediaError> {
            for (i, frame) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let time = t + i as f64 / RATE;
                let v = if (0.0..self.seconds).contains(&time) {
                    match self.signal {
                        Signal::Ramp => time as f32,
                        Signal::Sine(f, a) => a * (std::f64::consts::TAU * f * time).sin() as f32,
                    }
                } else {
                    0.0
                };
                frame.fill(v);
            }
            Ok(())
        }
    }

    fn segment(out: (f64, f64), src: f64, speed: f64, gain: f32) -> Segment {
        Segment {
            out_start: frame_at(out.0),
            out_end: frame_at(out.1),
            src_start: src,
            speed,
            gain,
        }
    }

    #[test]
    fn clips_map_source_time_with_gain_and_muting() {
        // Output 0–1 s plays source 2–3 s at gain 0.5, then 1–2 s plays source 0–1 s.
        let mut track = ClipTrack {
            decoder: Box::new(Tone {
                signal: Signal::Ramp,
                seconds: 10.0,
            }),
            segments: vec![
                segment((0.0, 1.0), 2.0, 1.0, 0.5),
                segment((1.0, 2.0), 0.0, 1.0, 1.0),
            ],
            muted: vec![(frame_at(1.5), frame_at(1.6))],
            stretcher: None,
        };
        let mut out = vec![0.0; 2 * 2 * SAMPLE_RATE as usize];
        track.add(0, &mut out).unwrap();
        let at = |s: f64| out[frame_at(s) as usize * 2];
        assert!((at(0.25) - 2.25 * 0.5).abs() < 1e-4);
        assert!((at(1.25) - 0.25).abs() < 1e-4);
        assert_eq!(at(1.55), 0.0);
        assert!((at(1.75) - 0.75).abs() < 1e-4);
    }

    #[test]
    fn sped_up_clips_keep_level_and_pitch() {
        // Two seconds of a 440 Hz tone at 2× fill one second of output, still at 440 Hz.
        let mut track = ClipTrack {
            decoder: Box::new(Tone {
                signal: Signal::Sine(440.0, 0.5),
                seconds: 2.0,
            }),
            segments: vec![segment((0.0, 1.0), 0.0, 2.0, 1.0)],
            muted: Vec::new(),
            stretcher: None,
        };
        let total = SAMPLE_RATE as usize;
        let mut out = vec![0.0; total * 2];
        // Rendered in uneven blocks, as the export does.
        let mut start = 0;
        for n in [800, 1601, 30_000, total - 32_401] {
            track
                .add(start as u64, &mut out[start * 2..(start + n) * 2])
                .unwrap();
            start += n;
        }
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let middle = &left[total / 4..total * 3 / 4];
        let rms = (middle.iter().map(|v| v * v).sum::<f32>() / middle.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.04, "rms {rms}");
        // Upward zero crossings over half a second: 220 for 440 Hz (an octave up would be 440).
        let crossings = middle
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        assert!((215..=225).contains(&crossings), "{crossings} crossings");
    }

    #[test]
    fn music_loops_at_constant_volume() {
        let total = frame_at(5.0);
        let mut track = MusicTrack {
            decoder: Box::new(Tone {
                signal: Signal::Ramp,
                seconds: 2.0,
            }),
            length: frame_at(2.0),
            gain: 1.0,
        };
        let mut out = vec![0.0; total as usize * 2];
        track.add(0, &mut out).unwrap();
        let at = |s: f64| out[frame_at(s) as usize * 2];
        // Second loop: file time 0.5 at output 2.5.
        assert!((at(2.5) - 0.5).abs() < 1e-4);
        // No fade-out: full volume right up to the end.
        assert!((at(4.0) - 0.0).abs() < 1e-4);
        assert!((at(4.5) - 0.5).abs() < 1e-3);
        assert!((at(4.99) - 0.99).abs() < 1e-3);
    }

    #[test]
    fn rendering_stops_at_the_end() {
        let mut mix = AudioMix {
            tracks: vec![Box::new(BufferTrack {
                samples: vec![0.25; 100],
            })],
            position: 0,
            total: 150,
        };
        assert_eq!(mix.render_until(60).unwrap().len(), 120);
        let rest = mix.render_until(1000).unwrap();
        assert_eq!(rest.len(), 180);
        assert_eq!((rest[0], rest[80]), (0.25, 0.0));
        assert!(mix.render_until(2000).unwrap().is_empty());
    }
}
