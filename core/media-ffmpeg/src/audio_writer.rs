//! Writing recorded audio (microphone, system audio) as AAC in a fragmented `.m4a`, like the
//! Mac app's audio track writer: 48 kHz, 128 kbit/s mono or 192 kbit/s stereo, fragments every
//! 2 s so a crash keeps what was recorded.

use std::path::{Path, PathBuf};

use ff::util::format::sample::{Sample, Type};
use ff::{ChannelLayout, Dictionary, Rational, codec, encoder, ffi, format, frame};
use ffmpeg_next as ff;
use screenshark_media::MediaError;
use screenshark_media::audio::SAMPLE_RATE;

fn err(path: &Path, e: impl std::fmt::Display) -> MediaError {
    MediaError::Encode(format!("{}: {e}", path.display()))
}

/// An AAC audio file being written from interleaved `f32` samples at 48 kHz.
pub struct FfmpegAudioWriter {
    path: PathBuf,
    output: format::context::Output,
    encoder: encoder::Audio,
    stream: usize,
    time_base: Rational,
    stream_time_base: Rational,
    channels: usize,
    frame_size: usize,
    /// Interleaved samples not yet encoded.
    pending: Vec<f32>,
    /// Frames sent to the encoder so far.
    sent: i64,
    /// Input frames still to drop at the start (see [`create`](Self::create)).
    skip: usize,
    /// When the file was last flushed to disk.
    flushed: std::time::Instant,
    finished: bool,
}

impl FfmpegAudioWriter {
    /// Creates (or replaces) `path` with `channels` (1 or 2) channels.
    pub fn create(path: &Path, channels: u16) -> Result<Self, MediaError> {
        crate::init().map_err(|e| err(path, e))?;
        let channels = usize::from(channels.clamp(1, 2));
        let mut output = format::output(path).map_err(|e| err(path, e))?;
        let global_header = output
            .format()
            .flags()
            .contains(format::Flags::GLOBAL_HEADER);
        let codec = encoder::find(codec::Id::AAC).ok_or_else(|| err(path, "no AAC encoder"))?;
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(|e| err(path, e))?;
        let time_base = Rational::new(1, SAMPLE_RATE as i32);
        enc.set_rate(SAMPLE_RATE as i32);
        enc.set_channel_layout(if channels == 1 {
            ChannelLayout::MONO
        } else {
            ChannelLayout::STEREO
        });
        enc.set_format(Sample::F32(Type::Planar));
        enc.set_bit_rate(if channels == 1 { 128_000 } else { 192_000 });
        enc.set_time_base(time_base);
        if global_header {
            enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let enc = enc.open().map_err(|e| err(path, e))?;
        // AAC begins with the encoder's priming. The fragmented file can't mark it for
        // skipping (no edit list), so it plays first; dropping as much input instead keeps file
        // time equal to recording time. What's dropped is the first ~21 ms of the recording.
        // SAFETY: the codec context is open and owned by `enc`.
        let padding = unsafe { (*enc.as_ptr()).initial_padding };
        let skip = usize::try_from(padding)
            .ok()
            .filter(|&p| p > 0)
            .unwrap_or(1024);
        let mut ost = output.add_stream(codec).map_err(|e| err(path, e))?;
        ost.set_parameters(&enc);
        ost.set_time_base(time_base);
        let stream = ost.index();
        let frame_size = match enc.frame_size() {
            0 => 1024,
            n => n as usize,
        };
        let mut header = Dictionary::new();
        header.set("movflags", "+frag_keyframe+empty_moov+default_base_moof");
        header.set("frag_duration", "2000000");
        output.write_header_with(header).map_err(|e| err(path, e))?;
        let stream_time_base = output.stream(stream).map_or(time_base, |s| s.time_base());
        Ok(Self {
            path: path.to_path_buf(),
            output,
            encoder: enc,
            stream,
            time_base,
            stream_time_base,
            channels,
            frame_size,
            pending: Vec::new(),
            sent: 0,
            skip,
            flushed: std::time::Instant::now(),
            finished: false,
        })
    }

    /// Appends interleaved samples (`channels` per frame).
    pub fn push(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        let drop = self.skip.min(samples.len() / self.channels);
        self.skip -= drop;
        self.pending
            .extend_from_slice(&samples[drop * self.channels..]);
        self.encode(false)
    }

    fn encode(&mut self, all: bool) -> Result<(), MediaError> {
        loop {
            let ready = self.pending.len() / self.channels;
            if ready == 0 || (ready < self.frame_size && !all) {
                return Ok(());
            }
            let n = ready.min(self.frame_size);
            let layout = if self.channels == 1 {
                ChannelLayout::MONO
            } else {
                ChannelLayout::STEREO
            };
            let mut f = frame::Audio::new(Sample::F32(Type::Planar), n, layout);
            f.set_rate(SAMPLE_RATE);
            for c in 0..self.channels {
                let plane = f.plane_mut::<f32>(c);
                for (i, s) in plane.iter_mut().take(n).enumerate() {
                    *s = self.pending[i * self.channels + c];
                }
            }
            f.set_pts(Some(self.sent));
            self.sent += n as i64;
            self.pending.drain(..n * self.channels);
            self.encoder
                .send_frame(&f)
                .map_err(|e| err(&self.path, e))?;
            self.drain()?;
        }
    }

    fn drain(&mut self) -> Result<(), MediaError> {
        let mut packet = ff::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream(self.stream);
            packet.rescale_ts(self.time_base, self.stream_time_base);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|e| err(&self.path, e))?;
        }
        // Push what's written to disk about once a second, so a crash keeps it.
        if self.flushed.elapsed().as_secs_f64() >= 1.0 {
            self.flushed = std::time::Instant::now();
            // SAFETY: the output context is open; `pb` is its I/O context.
            unsafe {
                let pb = (*self.output.as_mut_ptr()).pb;
                if !pb.is_null() {
                    ffi::avio_flush(pb);
                }
            }
        }
        Ok(())
    }

    /// Encodes what's left and completes the file.
    pub fn finish(&mut self) -> Result<(), MediaError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.encode(true)?;
        self.encoder.send_eof().map_err(|e| err(&self.path, e))?;
        self.drain()?;
        // The fragmented muxer returns a positive byte count on success.
        // SAFETY: the output context is open and its header was written.
        let result = unsafe { ffi::av_write_trailer(self.output.as_mut_ptr()) };
        if result < 0 {
            return Err(err(&self.path, ff::Error::from(result)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FfmpegAudioDecoder;
    use screenshark_media::audio::AudioDecoder;

    /// A mono burst comes back at the same time and level, and the file has the same length.
    #[test]
    fn writes_mono_aac() {
        let path = std::env::temp_dir().join(format!("osc-audio-{}.m4a", std::process::id()));
        let mut w = FfmpegAudioWriter::create(&path, 1).unwrap();
        let rate = SAMPLE_RATE as usize;
        // Silence with a 20 ms, 1 kHz burst at exactly 1 s.
        let mut signal = vec![0.0f32; rate * 2];
        for i in 0..rate / 50 {
            signal[rate + i] =
                (i as f32 * 1000.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5;
        }
        // Pushed in uneven pieces, as capture delivers it.
        for chunk in signal.chunks(731) {
            w.push(chunk).unwrap();
        }
        w.finish().unwrap();
        // The file stays open until the writer goes (Windows won't delete it before).
        drop(w);
        let mut d = FfmpegAudioDecoder::open(&path).unwrap();
        let duration = d.duration();
        assert!((duration - 2.0).abs() < 0.05, "{duration}");
        let mut out = vec![0.0f32; 2 * rate / 5];
        d.read(0.9, &mut out).unwrap();
        let onset = (0..out.len() / 2)
            .find(|&i| out[i * 2].abs() > 0.05)
            .unwrap();
        let at = 0.9 + onset as f64 / rate as f64;
        assert!((at - 1.0).abs() < 0.002, "burst at {at:.4} s");
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.08, "{peak}");
        // Windows won't delete a file that's open.
        drop(d);
        std::fs::remove_file(&path).unwrap();
    }
}
