//! Writing a recorded audio track: samples placed on the recording clock, written as AAC like
//! the Mac app's audio tracks. Platform crates feed it from their capture APIs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use screenshark_media::MediaError;
use screenshark_media::audio::SAMPLE_RATE;
use screenshark_media_ffmpeg::FfmpegAudioWriter;

use crate::RecordingClock;

enum Message {
    Samples(f64, Vec<f32>),
    Finish(f64),
}

/// An audio track being written: samples are placed at their recording time, with silence
/// for gaps and overlaps trimmed, so the file lines up with the video from 0 to the end.
pub struct AudioWriter {
    tx: SyncSender<Message>,
    thread: Option<JoinHandle<Result<bool, MediaError>>>,
}

/// Small timing jitter between buffers is absorbed rather than padded or trimmed.
const JITTER: i64 = SAMPLE_RATE as i64 / 50;

impl AudioWriter {
    /// Writes `channels`-channel AAC to `path` on `clock`.
    pub fn new(path: PathBuf, channels: u16, clock: Arc<RecordingClock>) -> Self {
        let (tx, rx) = sync_channel(256);
        let thread = std::thread::Builder::new()
            .name("audio-writer".into())
            .spawn(move || write(rx, path, channels, clock))
            .expect("spawn audio writer");
        Self {
            tx,
            thread: Some(thread),
        }
    }

    /// Queues captured samples whose first one was captured at host time `host`.
    pub fn samples(&self, host: f64, samples: &[f32]) {
        if let Err(TrySendError::Full(_)) =
            self.tx.try_send(Message::Samples(host, samples.to_vec()))
        {
            // Dropped; the gap becomes silence.
        }
    }

    /// Pads to `end` and completes the file; `false` if nothing was recorded.
    pub fn finish(mut self, end: f64) -> Result<bool, MediaError> {
        let _ = self.tx.send(Message::Finish(end));
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            _ => Err(MediaError::Encode("the audio writer stopped".into())),
        }
    }
}

fn write(
    rx: Receiver<Message>,
    path: PathBuf,
    channels: u16,
    clock: Arc<RecordingClock>,
) -> Result<bool, MediaError> {
    let ch = usize::from(channels);
    let mut writer: Option<FfmpegAudioWriter> = None;
    // Frames written (file position).
    let mut written: i64 = 0;
    let mut heard = false;
    let open = |writer: &mut Option<FfmpegAudioWriter>| -> Result<(), MediaError> {
        if writer.is_none() {
            *writer = Some(FfmpegAudioWriter::create(&path, channels)?);
        }
        Ok(())
    };
    while let Ok(message) = rx.recv() {
        match message {
            Message::Samples(host, samples) => {
                let frames = (samples.len() / ch) as i64;
                // Samples before the start or while paused aren't recorded. A buffer that
                // straddles the start keeps its recorded part.
                let end_host = host + frames as f64 / f64::from(SAMPLE_RATE);
                let Some(t_end) = clock.recording_time(end_host) else {
                    continue;
                };
                let target =
                    ((t_end * f64::from(SAMPLE_RATE)).round() as i64 - frames).max(-frames);
                let mut skip = 0i64;
                open(&mut writer)?;
                let w = writer.as_mut().expect("opened");
                if target > written + JITTER {
                    // A gap: silence until this buffer's time.
                    let gap = (target - written) as usize;
                    w.push(&vec![0.0; gap * ch])?;
                    written += gap as i64;
                } else if target < written - JITTER {
                    // Overlaps what's written (or starts before 0): drop that part.
                    skip = (written - target).min(frames);
                }
                let rest = &samples[skip as usize * ch..];
                if !rest.is_empty() {
                    w.push(rest)?;
                    written += (rest.len() / ch) as i64;
                    heard = true;
                }
            }
            Message::Finish(end) => {
                let Some(mut w) = writer.take() else {
                    let _ = std::fs::remove_file(&path);
                    return Ok(false);
                };
                if !heard {
                    let _ = w.finish();
                    let _ = std::fs::remove_file(&path);
                    return Ok(false);
                }
                // Silence to the end, or trim past it.
                let end_frames = (end * f64::from(SAMPLE_RATE)).round() as i64;
                if end_frames > written {
                    w.push(&vec![0.0; (end_frames - written) as usize * ch])?;
                }
                w.finish()?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshark_media::audio::AudioDecoder;
    use screenshark_media_ffmpeg::FfmpegAudioDecoder;

    /// Buffers land at their recording time: silence before the first one and across a
    /// dropout, and the pause (when nothing is recorded) leaves no gap.
    #[test]
    fn places_audio_on_the_clock() {
        let path = std::env::temp_dir().join(format!("osc-audio-track-{}.m4a", std::process::id()));
        let clock = Arc::new(RecordingClock::new());
        let w = AudioWriter::new(path.clone(), 1, clock.clone());
        let rate = f64::from(SAMPLE_RATE);
        let buf = |v: f32| vec![v; 480]; // 10 ms
        clock.start(100.0);
        // Audio from 0.5 s to 1.0 s at level 0.5.
        for k in 0..50 {
            w.samples(100.5 + k as f64 * 0.01, &buf(0.5));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        // Paused for 2 s of host time; audio arriving meanwhile is dropped.
        clock.pause(101.0);
        w.samples(101.5, &buf(0.9));
        std::thread::sleep(std::time::Duration::from_millis(20));
        clock.resume(103.0);
        // Then 1.0 s → 1.5 s of recording time at level 0.25.
        for k in 0..50 {
            w.samples(103.0 + k as f64 * 0.01, &buf(0.25));
        }
        assert!(w.finish(2.0).unwrap());
        let mut d = FfmpegAudioDecoder::open(&path).unwrap();
        assert!((d.duration() - 2.0).abs() < 0.03, "{}", d.duration());
        let level = |d: &mut FfmpegAudioDecoder, t: f64| {
            let mut out = vec![0.0f32; 2 * 480];
            d.read(t, &mut out).unwrap();
            out.iter().map(|s| s.abs()).sum::<f32>() / out.len() as f32
        };
        assert!(level(&mut d, 0.2) < 0.02);
        assert!((level(&mut d, 0.7) - 0.5).abs() < 0.05);
        assert!((level(&mut d, 1.2) - 0.25).abs() < 0.05);
        assert!(level(&mut d, 1.8) < 0.02);
        let _ = rate;
        // Closed first: Windows can't delete an open file.
        drop(d);
        std::fs::remove_file(&path).unwrap();
    }
}
