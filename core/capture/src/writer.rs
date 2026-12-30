//! Writes the screen video on its own thread, retiming frames onto the recording clock, as the
//! Mac app's track writer does: variable frame rate (a screen only sends frames when it
//! changes), the last frame repeated at the start and held to the end, and frames dropped
//! rather than stalling capture when the encoder falls behind.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use screenshark_media::{Codec, EncoderSettings, MediaError, VideoEncoder};
use screenshark_media_ffmpeg::FfmpegEncoder;
use screenshark_raster::Image;

use crate::RecordingClock;

enum Message {
    /// A captured frame and its host time.
    Frame(f64, Image),
    /// Recording started: show the current screen from time 0.
    Prime,
    /// Resumed at recording time `t`: show the current screen right away.
    Repeat(f64),
    /// Stop at recording time `t`.
    Finish(f64),
    /// Answers once everything sent before it is handled (tests).
    #[cfg(test)]
    Handled(std::sync::mpsc::Sender<()>),
}

/// What the writer produced.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Written {
    /// Pixel size of the video.
    pub size: (u32, u32),
    pub frames: u64,
}

/// The screen video being written.
pub struct VideoWriter {
    tx: SyncSender<Message>,
    thread: Option<JoinHandle<Result<Option<Written>, MediaError>>>,
}

impl VideoWriter {
    /// Writes to `path` (H.264, fragmented MOV) at up to `frame_rate` fps.
    pub fn new(path: PathBuf, frame_rate: u32, clock: Arc<RecordingClock>) -> Self {
        // A few frames of slack; beyond that, frames are dropped.
        let (tx, rx) = sync_channel(3);
        let thread = std::thread::Builder::new()
            .name("screen-writer".into())
            .spawn(move || write(rx, path, frame_rate, clock))
            .expect("spawn writer thread");
        Self {
            tx,
            thread: Some(thread),
        }
    }

    /// Queues a frame; drops it if the encoder is behind.
    pub fn frame(&self, host: f64, image: Image) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(Message::Frame(host, image)) {
            // Dropped, as a real-time writer must.
        }
    }

    pub fn prime(&self) {
        let _ = self.tx.send(Message::Prime);
    }

    pub fn repeat(&self, t: f64) {
        let _ = self.tx.send(Message::Repeat(t));
    }

    /// Waits until everything sent so far is handled (the encoder is open once a frame is).
    #[cfg(test)]
    fn handled(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self.tx.send(Message::Handled(tx));
        let _ = rx.recv();
    }

    /// Holds the last frame to `end` and completes the file; `None` if no frame was written.
    pub fn finish(mut self, end: f64) -> Result<Option<Written>, MediaError> {
        let _ = self.tx.send(Message::Finish(end));
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(MediaError::Encode("the screen writer stopped".into())),
        }
    }
}

/// Copies `image` into an image of `size`, top-left aligned (a window that changed size).
fn fit(image: Image, size: (u32, u32)) -> Image {
    if (image.width, image.height) == size {
        return image;
    }
    let (w, h) = size;
    let mut bytes = [0, 0, 0, 255].repeat(w as usize * h as usize);
    let cols = image.width.min(w) as usize * 4;
    for y in 0..image.height.min(h) as usize {
        let src = y * image.width as usize * 4;
        let dst = y * w as usize * 4;
        bytes[dst..dst + cols].copy_from_slice(&image.bytes[src..src + cols]);
    }
    Image {
        width: w,
        height: h,
        bytes,
    }
}

struct Track {
    encoder: Box<dyn VideoEncoder>,
    size: (u32, u32),
    last_t: Option<f64>,
    frames: u64,
}

impl Track {
    /// Writes `image` at recording time `t` if later than the last frame.
    fn write(&mut self, image: &Image, t: f64) -> Result<(), MediaError> {
        if self.last_t.is_some_and(|last| t <= last) {
            return Ok(());
        }
        self.encoder.push_at(&fit(image.clone(), self.size), t)?;
        self.last_t = Some(t);
        self.frames += 1;
        Ok(())
    }
}

fn write(
    rx: Receiver<Message>,
    path: PathBuf,
    frame_rate: u32,
    clock: Arc<RecordingClock>,
) -> Result<Option<Written>, MediaError> {
    let mut last: Option<Image> = None;
    let mut track: Option<Track> = None;
    // The encoder is made with the first frame, once its size is known.
    let open = |image: &Image| -> Result<Track, MediaError> {
        // Even dimensions keep video encoders happy.
        let size = (image.width & !1, image.height & !1);
        let (w, h) = (u64::from(size.0), u64::from(size.1));
        let encoder = FfmpegEncoder::create(
            &path,
            &EncoderSettings {
                width: size.0,
                height: size.1,
                frame_rate,
                codec: Codec::H264,
                // As the Mac app: 0.1 bits per pixel per frame for H.264.
                bitrate: (w * h * u64::from(frame_rate)) / 10,
                quality: None,
                audio: false,
                realtime: true,
                fragmented: false,
            },
        )?;
        Ok(Track {
            encoder: Box::new(encoder),
            size,
            last_t: None,
            frames: 0,
        })
    };

    while let Ok(message) = rx.recv() {
        match message {
            Message::Frame(host, image) => {
                if track.is_none() && image.width >= 2 && image.height >= 2 {
                    track = Some(open(&image)?);
                }
                if let (Some(t), Some(track)) = (clock.recording_time(host), track.as_mut()) {
                    // A source whose first frame comes after the start (a camera waking up)
                    // shows it from 0: the file's timeline begins at its first frame, so
                    // starting later would shift the whole track earlier.
                    if track.frames == 0 && t > 0.0 {
                        track.write(&image, 0.0)?;
                    }
                    track.write(&image, t)?;
                }
                last = Some(image);
            }
            Message::Prime => {
                if let (Some(track), Some(image)) = (track.as_mut(), &last)
                    && track.frames == 0
                {
                    track.write(image, 0.0)?;
                }
            }
            Message::Repeat(t) => {
                if let (Some(track), Some(image)) = (track.as_mut(), &last) {
                    track.write(image, t)?;
                }
            }
            #[cfg(test)]
            Message::Handled(tx) => {
                let _ = tx.send(());
            }
            Message::Finish(end) => {
                let Some(mut track) = track.take() else {
                    let _ = std::fs::remove_file(&path);
                    return Ok(None);
                };
                if track.frames == 0 {
                    let _ = track.encoder.finish();
                    let _ = std::fs::remove_file(&path);
                    return Ok(None);
                }
                // Hold the last frame until the end of the recording.
                if let Some(image) = &last
                    && track.last_t.is_some_and(|l| end > l + 0.01)
                {
                    track.write(image, end)?;
                }
                track.encoder.finish()?;
                return Ok(Some(Written {
                    size: track.size,
                    frames: track.frames,
                }));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshark_media::VideoDecoder;
    use screenshark_media_ffmpeg::FfmpegDecoder;

    fn image(v: u8) -> Image {
        Image {
            width: 64,
            height: 48,
            bytes: [v, v, v, 255].repeat(64 * 48),
        }
    }

    /// The first frame repeats from 0, frames keep their capture times, and the last one is
    /// held to the end.
    #[test]
    fn retimes_primes_and_holds() {
        let path = std::env::temp_dir().join(format!("osc-writer-{}.mov", std::process::id()));
        let clock = Arc::new(RecordingClock::new());
        let writer = VideoWriter::new(path.clone(), 60, clock.clone());
        // A frame before the start becomes the opening frame.
        writer.frame(99.0, image(10));
        std::thread::sleep(std::time::Duration::from_millis(50));
        clock.start(100.0);
        writer.prime();
        writer.frame(100.5, image(120));
        std::thread::sleep(std::time::Duration::from_millis(50));
        writer.frame(101.25, image(240));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let written = writer.finish(3.0).unwrap().unwrap();
        assert_eq!(written.frames, 4);

        let mut dec = FfmpegDecoder::open(&path).unwrap();
        let level = |dec: &mut FfmpegDecoder, t: f64| {
            let f = dec.frame_at(t).unwrap().unwrap();
            (f.time, f.image.bytes[0])
        };
        let (t0, v0) = level(&mut dec, 0.1);
        assert!(t0 == 0.0 && v0.abs_diff(10) < 8, "{t0} {v0}");
        let (t1, v1) = level(&mut dec, 0.6);
        assert!((t1 - 0.5).abs() < 1e-3 && v1.abs_diff(120) < 8, "{t1} {v1}");
        let (t3, v3) = level(&mut dec, 2.99);
        assert!((t3 - 3.0).abs() < 1e-3 || (t3 - 1.25).abs() < 1e-3, "{t3}");
        let (t_end, _) = level(&mut dec, 10.0);
        assert!(
            (t_end - 3.0).abs() < 1e-3,
            "the last frame is held to the end: {t_end}"
        );
        let _ = v3;
        // Closed first: Windows can't delete an open file.
        drop(dec);
        std::fs::remove_file(&path).unwrap();
    }

    /// Frames arriving densely right up to the stop are all kept.
    #[test]
    fn keeps_frames_up_to_the_end() {
        let path =
            std::env::temp_dir().join(format!("osc-writer-dense-{}.mov", std::process::id()));
        let clock = Arc::new(RecordingClock::new());
        let writer = VideoWriter::new(path.clone(), 60, clock.clone());
        // As a session does: a frame while it's prepared (the countdown) opens the encoder
        // before recording starts; a hardware encoder can take most of a second.
        writer.frame(99.0, image(20));
        writer.handled();
        clock.start(100.0);
        writer.prime();
        let mut sent = 0;
        for k in 0..100 {
            writer.frame(100.0 + k as f64 * 0.03, image((k % 200) as u8 + 20));
            sent += 1;
            // Slower than the encoder, so nothing is dropped.
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let written = writer.finish(3.0).unwrap().unwrap();
        let mut dec = FfmpegDecoder::open(&path).unwrap();
        let last = dec.frame_at(100.0).unwrap().unwrap().time;
        assert!(
            written.frames as i32 >= sent - 1,
            "{} of {sent} written",
            written.frames
        );
        assert!(
            (last - 3.0).abs() < 1e-3,
            "last frame at {last}, {} written",
            written.frames
        );
        drop(dec);
        std::fs::remove_file(&path).unwrap();
    }
}
