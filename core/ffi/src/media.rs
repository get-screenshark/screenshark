//! GIF encoding and click sounds.

use std::sync::{Mutex, MutexGuard, PoisonError};

use core::gif::{BgraFrame, GifEncoder, Histogram};
use screenshark_core as core;

use crate::types::*;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreMediaError {
    /// A frame or size the encoder cannot use.
    #[error("{message}")]
    InvalidInput { message: String },
}

/// The frame, after checking every pixel lies inside `data`.
fn frame(
    data: &[u8],
    width: u32,
    height: u32,
    bytes_per_row: u32,
) -> Result<BgraFrame<'_>, CoreMediaError> {
    let f = BgraFrame {
        data,
        width: width as usize,
        height: height as usize,
        bytes_per_row: bytes_per_row as usize,
    };
    if !f.is_valid() {
        return Err(CoreMediaError::InvalidInput {
            message: format!(
                "{width}×{height} frame with {bytes_per_row} bytes per row doesn't fit {} bytes",
                data.len()
            ),
        });
    }
    Ok(f)
}

/// Adds a BGRA frame's colours to a 32768-entry histogram and returns the updated counts.
#[uniffi::export]
pub fn gif_accumulate(
    histogram: Vec<u32>,
    frame_bytes: Vec<u8>,
    width: u32,
    height: u32,
    bytes_per_row: u32,
) -> Result<Vec<u32>, CoreMediaError> {
    let f = frame(&frame_bytes, width, height, bytes_per_row)?;
    let mut h = Histogram::new();
    for (dst, src) in h.counts_mut().iter_mut().zip(&histogram) {
        *dst = *src;
    }
    h.accumulate(&f);
    Ok(h.counts().to_vec())
}

/// Median-cut palette, as `r, g, b` bytes per colour.
#[uniffi::export]
pub fn gif_palette(histogram: Vec<u32>) -> Vec<u8> {
    let mut h = Histogram::new();
    for (dst, src) in h.counts_mut().iter_mut().zip(&histogram) {
        *dst = *src;
    }
    core::gif::median_cut_palette(&h)
        .into_iter()
        .flatten()
        .collect()
}

/// An animated GIF being written.
#[derive(uniffi::Object)]
pub struct CoreGifEncoder {
    width: u32,
    height: u32,
    inner: Mutex<Option<GifEncoder>>,
}

impl CoreGifEncoder {
    fn lock(&self) -> MutexGuard<'_, Option<GifEncoder>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[uniffi::export]
impl CoreGifEncoder {
    /// `palette` holds `r, g, b` bytes per colour.
    #[uniffi::constructor]
    pub fn new(width: u32, height: u32, palette: Vec<u8>, loops: bool, dither: bool) -> Self {
        let colours: Vec<core::gif::Rgb> = palette.as_chunks::<3>().0.to_vec();
        let encoder = GifEncoder::new(width as usize, height as usize, &colours, loops, dither);
        CoreGifEncoder {
            width,
            height,
            inner: Mutex::new(Some(encoder)),
        }
    }

    /// Adds a BGRA frame shown for `duration` seconds.
    pub fn add_frame(
        &self,
        frame_bytes: Vec<u8>,
        width: u32,
        height: u32,
        bytes_per_row: u32,
        duration: f64,
    ) -> Result<(), CoreMediaError> {
        if (width, height) != (self.width, self.height) {
            return Err(CoreMediaError::InvalidInput {
                message: format!(
                    "{width}×{height} frame for a {}×{} GIF",
                    self.width, self.height
                ),
            });
        }
        let f = frame(&frame_bytes, width, height, bytes_per_row)?;
        if let Some(encoder) = self.lock().as_mut() {
            encoder.add_frame(&f, duration);
        }
        Ok(())
    }

    /// The finished file; empty if already finished.
    pub fn finish(&self) -> Vec<u8> {
        self.lock()
            .take()
            .map(GifEncoder::finish)
            .unwrap_or_default()
    }
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreClickSoundSet {
    Classic,
    Soft,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreHitKind {
    Down,
    Up,
    Click,
}

#[derive(uniffi::Record)]
pub struct CoreHit {
    pub time: f64,
    pub kind: CoreHitKind,
}

fn timeline(clips: &[CoreClip]) -> core::Timeline {
    core::Timeline::new(&clips_in(clips))
}

fn clicks(c: &[CoreClick]) -> Vec<core::Click> {
    c.iter().map(Into::into).collect()
}

/// Where click sounds play in output time.
#[uniffi::export]
pub fn click_hits(clicks_in: Vec<CoreClick>, clips: Vec<CoreClip>) -> Vec<CoreHit> {
    core::click_sounds::hits(&clicks(&clicks_in), &timeline(&clips))
        .into_iter()
        .map(|h| CoreHit {
            time: h.time,
            kind: match h.kind {
                core::click_sounds::HitKind::Down => CoreHitKind::Down,
                core::click_sounds::HitKind::Up => CoreHitKind::Up,
                core::click_sounds::HitKind::Click => CoreHitKind::Click,
            },
        })
        .collect()
}

/// A mono 48 kHz click track covering the whole output; empty when no click is audible.
#[uniffi::export]
pub fn click_track(
    clicks_in: Vec<CoreClick>,
    clips: Vec<CoreClip>,
    set: CoreClickSoundSet,
    volume: f64,
) -> Vec<f32> {
    let tl = timeline(&clips);
    let hits = core::click_sounds::hits(&clicks(&clicks_in), &tl);
    if hits.is_empty() {
        return Vec::new();
    }
    let sounds = match set {
        CoreClickSoundSet::Classic => core::click_sounds::SoundSet::Mouse,
        CoreClickSoundSet::Soft => core::click_sounds::SoundSet::MagicMouse,
    }
    .sounds();
    core::click_sounds::render(&hits, tl.duration, &sounds, volume)
}
