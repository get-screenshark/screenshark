//! Reading audio with FFmpeg, as 48 kHz stereo `f32`.

use std::path::{Path, PathBuf};

use ff::software::resampling;
use ff::util::format::sample::{Sample, Type};
use ff::{ChannelLayout, codec, decoder, format, frame, media};
use ffmpeg_next as ff;
use screenshark_media::MediaError;
use screenshark_media::audio::{AudioDecoder, SAMPLE_RATE};

fn err(path: &Path, e: impl std::fmt::Display) -> MediaError {
    MediaError::Decode(format!("{}: {e}", path.display()))
}

/// Seek instead of decoding forward when a read starts this many frames past the decoded audio.
const SEEK_AHEAD: i64 = SAMPLE_RATE as i64 / 2;

/// An audio file's first audio stream, decoded on demand.
///
/// File time 0 is the stream's first audible sample: encoder priming (the 2112 samples Apple's
/// AAC encoder adds) is skipped, as AVFoundation does.
pub struct FfmpegAudioDecoder {
    path: PathBuf,
    input: format::context::Input,
    stream: usize,
    decoder: decoder::Audio,
    time_base: f64,
    start: i64,
    duration: f64,
    resampler: Option<(Sample, ChannelLayout, u32, resampling::Context)>,
    /// Decoded audio, stereo interleaved, starting at frame `fifo_start` of file time.
    fifo: Vec<f32>,
    fifo_start: Option<i64>,
    input_done: bool,
    eof: bool,
}

impl FfmpegAudioDecoder {
    /// Opens `path`.
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        crate::init().map_err(|e| err(path, e))?;
        let input = format::input(path).map_err(|e| err(path, e))?;
        let st = input
            .streams()
            .best(media::Type::Audio)
            .ok_or_else(|| err(path, "no audio stream"))?;
        let stream = st.index();
        let time_base = f64::from(st.time_base());
        let start = Some(st.start_time())
            .filter(|&s| s != ff::ffi::AV_NOPTS_VALUE)
            .unwrap_or(0);
        let duration = if st.duration() > 0 {
            (st.duration() - start).max(0) as f64 * time_base
        } else {
            input.duration().max(0) as f64 / f64::from(ff::ffi::AV_TIME_BASE)
        };
        let decoder = codec::context::Context::from_parameters(st.parameters())
            .and_then(|c| c.decoder().audio())
            .map_err(|e| err(path, e))?;
        Ok(Self {
            path: path.to_path_buf(),
            input,
            stream,
            decoder,
            time_base,
            start,
            duration,
            resampler: None,
            fifo: Vec::new(),
            fifo_start: None,
            input_done: false,
            eof: false,
        })
    }

    fn fifo_end(&self) -> Option<i64> {
        self.fifo_start.map(|s| s + (self.fifo.len() / 2) as i64)
    }

    /// Decodes one more frame into the FIFO; `false` at the end of the file.
    fn decode_more(&mut self) -> Result<bool, MediaError> {
        loop {
            let mut f = frame::Audio::empty();
            if self.decoder.receive_frame(&mut f).is_ok() {
                self.append(&f)?;
                return Ok(true);
            }
            if self.input_done {
                return Ok(false);
            }
            let mut packet = ff::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() == self.stream => {
                    self.decoder
                        .send_packet(&packet)
                        .map_err(|e| err(&self.path, e))?;
                }
                Ok(()) => {}
                Err(ff::Error::Eof) => {
                    self.decoder.send_eof().map_err(|e| err(&self.path, e))?;
                    self.input_done = true;
                }
                Err(e) => return Err(err(&self.path, e)),
            }
        }
    }

    /// Converts a decoded frame to 48 kHz stereo and appends it.
    fn append(&mut self, f: &frame::Audio) -> Result<(), MediaError> {
        if self.fifo_start.is_none() {
            let ts = f.timestamp().or(f.pts()).unwrap_or(self.start);
            let seconds = (ts - self.start) as f64 * self.time_base;
            self.fifo_start = Some((seconds * f64::from(SAMPLE_RATE)).round() as i64);
        }
        let channels = f.channels().max(1);
        let layout = match f.channel_layout() {
            l if l.channels() == i32::from(channels) => l,
            _ => ChannelLayout::default(i32::from(channels)),
        };
        // Mono and stereo keep their channels (mono is copied to both sides at full level);
        // anything wider is mixed down to stereo.
        let out_layout = if channels <= 2 {
            layout
        } else {
            ChannelLayout::STEREO
        };
        let key = (f.format(), layout, f.rate());
        if self
            .resampler
            .as_ref()
            .is_none_or(|(a, b, c, _)| (*a, *b, *c) != key)
        {
            let ctx = resampling::Context::get(
                f.format(),
                layout,
                f.rate(),
                Sample::F32(Type::Packed),
                out_layout,
                SAMPLE_RATE,
            )
            .map_err(|e| err(&self.path, e))?;
            self.resampler = Some((key.0, key.1, key.2, ctx));
        }
        let (.., resampler) = self.resampler.as_mut().expect("set above");
        let mut out = frame::Audio::empty();
        resampler.run(f, &mut out).map_err(|e| err(&self.path, e))?;
        // Packed samples: plane 0 holds every channel, interleaved (`plane()` would cut it at
        // one channel's length).
        let channels = out_layout.channels() as usize;
        let bytes = &out.data(0)[..out.samples() * channels * 4];
        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_ne_bytes(*b));
        if channels == 1 {
            for s in samples {
                self.fifo.extend_from_slice(&[s, s]);
            }
        } else {
            self.fifo.extend(samples);
        }
        Ok(())
    }

    /// Restarts decoding a little before `frame`.
    fn seek(&mut self, frame: i64) -> Result<(), MediaError> {
        let seconds = (frame as f64 / f64::from(SAMPLE_RATE) - 0.2).max(0.0)
            + self.start as f64 * self.time_base;
        let ts = (seconds * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        // `..ts`: FFmpeg's inclusive upper bound, the last seek point at or before `ts`.
        self.input.seek(ts, ..ts).map_err(|e| err(&self.path, e))?;
        self.decoder.flush();
        self.resampler = None;
        self.fifo.clear();
        self.fifo_start = None;
        self.input_done = false;
        self.eof = false;
        Ok(())
    }
}

impl AudioDecoder for FfmpegAudioDecoder {
    fn duration(&self) -> f64 {
        self.duration
    }

    fn read(&mut self, t: f64, out: &mut [f32]) -> Result<(), MediaError> {
        out.fill(0.0);
        let want = (t * f64::from(SAMPLE_RATE)).round() as i64;
        let n = (out.len() / 2) as i64;
        if want + n <= 0 {
            return Ok(());
        }
        let far = match (self.fifo_start, self.fifo_end()) {
            (Some(start), Some(end)) => want < start || want > end + SEEK_AHEAD,
            _ => want > SEEK_AHEAD,
        };
        if far {
            self.seek(want)?;
        }
        while !self.eof && self.fifo_end().is_none_or(|end| end < want + n) {
            self.eof = !self.decode_more()?;
        }
        let Some(start) = self.fifo_start else {
            return Ok(());
        };
        // Copy the overlap of [want, want + n) with the FIFO.
        let from = want.max(start);
        let to = (want + n).min(self.fifo_end().unwrap_or(start));
        if from < to {
            let src = &self.fifo[((from - start) * 2) as usize..((to - start) * 2) as usize];
            let dst = ((from - want) * 2) as usize;
            out[dst..dst + src.len()].copy_from_slice(src);
        }
        // Drop what lies before this read; reads only move forward between seeks.
        let drop = (want - start).clamp(0, (self.fifo.len() / 2) as i64);
        if drop > 0 {
            self.fifo.drain(..(drop * 2) as usize);
            self.fifo_start = Some(start + drop);
        }
        Ok(())
    }
}
