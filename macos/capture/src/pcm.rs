//! Audio sample buffers to the 48 kHz float samples the `capture` crate's writers take.

use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
    kAudioFormatLinearPCM,
};
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer,
};
use screenshark_media::audio::SAMPLE_RATE;

/// The samples in `sample`, interleaved to `channels` (1 or 2) at 48 kHz; `None` for formats
/// other than linear PCM.
pub(crate) fn samples(sample: &CMSampleBuffer, channels: usize) -> Option<Vec<f32>> {
    // SAFETY: CoreMedia reads into buffers sized from its own answers; the block buffer it
    // retains for us keeps the data alive until it's released at the end of this function.
    unsafe {
        let format = sample.format_description()?;
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref()?;
        if asbd.mFormatID != kAudioFormatLinearPCM {
            return None;
        }
        let is_float = asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0;
        let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
        let source_channels = asbd.mChannelsPerFrame.max(1) as usize;
        let bits = asbd.mBitsPerChannel;
        if !(is_float && bits == 32) && !(!is_float && bits == 16) {
            return None;
        }

        let mut needed = 0usize;
        sample.audio_buffer_list_with_retained_block_buffer(
            &mut needed,
            std::ptr::null_mut(),
            0,
            None,
            None,
            0,
            std::ptr::null_mut(),
        );
        // AudioBufferList ends in a variable-length array; allocate what CoreMedia asked for.
        let words = needed.div_ceil(std::mem::size_of::<u64>()).max(1);
        let mut storage = vec![0u64; words];
        let list = storage.as_mut_ptr().cast::<AudioBufferList>();
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        let status = sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            list,
            needed,
            None,
            None,
            0,
            &mut block,
        );
        if status != 0 {
            return None;
        }
        let _block =
            std::ptr::NonNull::new(block).map(|b| objc2_core_foundation::CFRetained::from_raw(b));
        let buffers: &[AudioBuffer] =
            std::slice::from_raw_parts((*list).mBuffers.as_ptr(), (*list).mNumberBuffers as usize);
        let read = |buffer: &AudioBuffer| -> Vec<f32> {
            if buffer.mData.is_null() {
                return Vec::new();
            }
            if is_float {
                std::slice::from_raw_parts(
                    buffer.mData.cast::<f32>(),
                    buffer.mDataByteSize as usize / 4,
                )
                .to_vec()
            } else {
                std::slice::from_raw_parts(
                    buffer.mData.cast::<i16>(),
                    buffer.mDataByteSize as usize / 2,
                )
                .iter()
                .map(|&s| f32::from(s) / 32768.0)
                .collect()
            }
        };
        // Frames of the source's channels.
        let frames: Vec<Vec<f32>> = if planar {
            let planes: Vec<Vec<f32>> = buffers.iter().map(read).collect();
            let n = planes.iter().map(Vec::len).min().unwrap_or(0);
            (0..n)
                .map(|i| planes.iter().map(|p| p[i]).collect())
                .collect()
        } else {
            buffers
                .iter()
                .flat_map(|b| {
                    read(b)
                        .chunks_exact(source_channels)
                        .map(<[f32]>::to_vec)
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let mixed = mix(&frames, channels);
        Some(resample(
            &mixed,
            channels,
            asbd.mSampleRate,
            f64::from(SAMPLE_RATE),
        ))
    }
}

/// Frames to `channels`: mono is averaged, stereo keeps the first two (or doubles mono).
fn mix(frames: &[Vec<f32>], channels: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames.len() * channels);
    for f in frames {
        if f.is_empty() {
            out.extend(std::iter::repeat_n(0.0, channels));
        } else if channels == 1 {
            out.push(f.iter().sum::<f32>() / f.len() as f32);
        } else {
            out.push(f[0]);
            out.push(*f.get(1).unwrap_or(&f[0]));
        }
    }
    out
}

/// Linear resampling of interleaved `samples` (the devices here run at 48 kHz already; this
/// covers the ones that don't).
fn resample(samples: &[f32], channels: usize, from: f64, to: f64) -> Vec<f32> {
    if (from - to).abs() < 1.0 || from <= 0.0 {
        return samples.to_vec();
    }
    let frames = samples.len() / channels;
    let out_frames = (frames as f64 * to / from).round() as usize;
    let mut out = Vec::with_capacity(out_frames * channels);
    for i in 0..out_frames {
        let pos = i as f64 * from / to;
        let a = (pos.floor() as usize).min(frames.saturating_sub(1));
        let b = (a + 1).min(frames.saturating_sub(1));
        let t = (pos - a as f64) as f32;
        for c in 0..channels {
            let (x, y) = (samples[a * channels + c], samples[b * channels + c]);
            out.push(x + (y - x) * t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_to_mono_and_stereo() {
        let frames = vec![vec![0.2, 0.4], vec![1.0, 0.0]];
        assert_eq!(mix(&frames, 1), [0.3, 0.5]);
        assert_eq!(mix(&frames, 2), [0.2, 0.4, 1.0, 0.0]);
        assert_eq!(mix(&[vec![0.5]], 2), [0.5, 0.5]);
    }

    #[test]
    fn resamples_by_rate() {
        let mono: Vec<f32> = (0..441).map(|i| i as f32).collect();
        let out = resample(&mono, 1, 44_100.0, 48_000.0);
        assert_eq!(out.len(), 480);
        assert_eq!(out[0], 0.0);
        assert!(out.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(resample(&mono, 1, 48_000.0, 48_000.0).len(), 441);
    }
}
