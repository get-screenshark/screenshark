//! Offline microphone processing for the Audio tab's presets, as the Mac app does it:
//!
//! Every preset first peak-normalizes the recording to −6 dB, as Screen Studio does.
//!
//! - **Standard**: just that.
//! - **Noise reduction**: then spectral noise reduction (a gain mask from the quietest frames'
//!   spectrum).
//! - **Podcast**: noise reduction, a 70 Hz rumble filter, a 4 kHz −3 dB dip (0.3 octave), a
//!   de-esser (dynamic EQ), a limiter, then a leveler (−18 dB over 1 s windows, ±30 dB) with
//!   peaks under −1 dB.
//!
//! Screen Studio uses neural models (speech enhancement, voice isolation) for noise removal;
//! those aren't reproduced. The Mac app prefers Apple's voice isolation for noise removal when
//! the system has it, and uses this same spectral reduction otherwise. Works on mono audio (a stereo source is mixed
//! down), streaming through temporary files so long recordings don't sit in memory.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use screenshark_core::package::style::MicPreset;

use crate::MediaError;
use crate::audio::{AudioDecoder, SAMPLE_RATE};

const FRAME: usize = 2048;
const HOP: usize = FRAME / 4;
const CHUNK: usize = 65_536;
/// Cap on loudness boost, so near-silent recordings aren't blown up.
const MAX_GAIN_DB: f64 = 30.0;

fn io(e: std::io::Error) -> MediaError {
    MediaError::Io(e.to_string())
}

/// Mono audio that can be read from the start more than once.
trait Source {
    /// Fills `out` (mono); returns how many samples were read (0 at the end).
    fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError>;
    fn rewind(&mut self) -> Result<(), MediaError>;
    fn len(&self) -> usize;
}

/// A decoded file, mixed to mono.
struct Decoded<'a> {
    decoder: &'a mut dyn AudioDecoder,
    position: usize,
    total: usize,
    stereo: Vec<f32>,
}

impl Source for Decoded<'_> {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError> {
        let n = out.len().min(self.total - self.position);
        if n == 0 {
            return Ok(0);
        }
        self.stereo.resize(n * 2, 0.0);
        self.decoder.read(
            self.position as f64 / f64::from(SAMPLE_RATE),
            &mut self.stereo,
        )?;
        for (o, f) in out.iter_mut().zip(self.stereo.as_chunks::<2>().0) {
            *o = (f[0] + f[1]) * 0.5;
        }
        self.position += n;
        Ok(n)
    }

    fn rewind(&mut self) -> Result<(), MediaError> {
        self.position = 0;
        Ok(())
    }

    fn len(&self) -> usize {
        self.total
    }
}

/// Raw `f32` samples in a temporary file, deleted when dropped.
struct Temp {
    path: PathBuf,
    reader: Option<BufReader<File>>,
    len: usize,
}

impl Temp {
    fn create() -> Result<(Self, BufWriter<File>), MediaError> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("osc-mic-{}-{n}.f32", std::process::id()));
        let file = File::create(&path).map_err(io)?;
        Ok((
            Self {
                path,
                reader: None,
                len: 0,
            },
            BufWriter::new(file),
        ))
    }

    fn finish(mut self, mut writer: BufWriter<File>, len: usize) -> Result<Self, MediaError> {
        writer.flush().map_err(io)?;
        self.len = len;
        self.rewind()?;
        Ok(self)
    }
}

fn write_samples(w: &mut BufWriter<File>, samples: &[f32]) -> Result<(), MediaError> {
    for s in samples {
        w.write_all(&s.to_le_bytes()).map_err(io)?;
    }
    Ok(())
}

impl Source for Temp {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError> {
        let Some(r) = self.reader.as_mut() else {
            return Ok(0);
        };
        let mut bytes = vec![0u8; out.len() * 4];
        let mut got = 0;
        while got < bytes.len() {
            let n = r.read(&mut bytes[got..]).map_err(io)?;
            if n == 0 {
                break;
            }
            got += n;
        }
        let n = got / 4;
        for (o, b) in out.iter_mut().zip(bytes[..n * 4].as_chunks::<4>().0) {
            *o = f32::from_le_bytes(*b);
        }
        Ok(n)
    }

    fn rewind(&mut self) -> Result<(), MediaError> {
        self.reader = Some(BufReader::new(File::open(&self.path).map_err(io)?));
        Ok(())
    }

    fn len(&self) -> usize {
        self.len
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Calls `body` with each chunk and the fraction read so far.
fn for_each_chunk(
    src: &mut dyn Source,
    mut body: impl FnMut(&[f32], f64) -> Result<(), MediaError>,
) -> Result<(), MediaError> {
    src.rewind()?;
    let total = src.len().max(1) as f64;
    let mut buf = vec![0.0f32; CHUNK];
    let mut done = 0usize;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        done += n;
        body(&buf[..n], (done as f64 / total).min(1.0))?;
    }
}

// ---------------------------------------------------------------------------------------------
// DSP

/// Streaming short-time Fourier transform with Hann analysis and synthesis windows and
/// overlap-add; output is delayed internally so it lines up with the input.
struct Stft {
    window: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    synthesize: bool,
    input: Vec<f32>,
    overlap: Vec<f32>,
    frame: Vec<f32>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    frame_index: usize,
    to_drop: usize,
    output_scale: f32,
}

impl Stft {
    fn new(synthesize: bool) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(FRAME);
        let inverse = planner.plan_fft_inverse(FRAME);
        // Periodic ("denormalized") Hann, as vDSP makes it.
        let window: Vec<f32> = (0..FRAME)
            .map(|n| 0.5 * (1.0 - (std::f32::consts::TAU * n as f32 / FRAME as f32).cos()))
            .collect();
        let window_power = window.iter().map(|w| w * w).sum::<f32>() / HOP as f32;
        let spectrum = forward.make_output_vec();
        let scratch = forward.make_scratch_vec();
        Self {
            forward,
            inverse,
            synthesize,
            input: vec![0.0; FRAME - HOP],
            overlap: vec![0.0; FRAME],
            frame: vec![0.0; FRAME],
            spectrum,
            scratch,
            frame_index: 0,
            to_drop: FRAME - HOP,
            // The inverse transform is unnormalized (×N); overlapping Hann² windows add up to
            // `window_power`.
            output_scale: 1.0 / (FRAME as f32 * window_power),
            window,
        }
    }

    /// Feeds samples, calling `process` on each frame's spectrum; returns finished output.
    fn push(
        &mut self,
        samples: &[f32],
        mut process: impl FnMut(usize, &mut [Complex32]),
    ) -> Vec<f32> {
        self.input.extend_from_slice(samples);
        let mut out = Vec::new();
        let mut start = 0;
        while self.input.len() - start >= FRAME {
            for (i, f) in self.frame.iter_mut().enumerate() {
                *f = self.input[start + i] * self.window[i];
            }
            let _ = self.forward.process_with_scratch(
                &mut self.frame,
                &mut self.spectrum,
                &mut self.scratch,
            );
            process(self.frame_index, &mut self.spectrum);
            self.frame_index += 1;
            start += HOP;
            if !self.synthesize {
                continue;
            }
            // The DC and Nyquist bins must be real for the inverse transform.
            self.spectrum[0].im = 0.0;
            if let Some(last) = self.spectrum.last_mut() {
                last.im = 0.0;
            }
            let _ = self.inverse.process_with_scratch(
                &mut self.spectrum,
                &mut self.frame,
                &mut self.scratch,
            );
            for (i, o) in self.overlap.iter_mut().enumerate() {
                *o += self.frame[i] * self.window[i] * self.output_scale;
            }
            let drop = self.to_drop.min(HOP);
            self.to_drop -= drop;
            out.extend_from_slice(&self.overlap[drop..HOP]);
            self.overlap.drain(..HOP);
            self.overlap.extend(std::iter::repeat_n(0.0, HOP));
        }
        self.input.drain(..start);
        out
    }
}

/// Spectral subtraction gain mask, smoothed across frequency and time against musical noise.
struct SpectralGate {
    noise: Vec<f32>,
    previous: Vec<f32>,
    raw: Vec<f32>,
}

impl SpectralGate {
    const OVER_SUBTRACTION: f32 = 1.5;
    const FLOOR: f32 = 0.1;
    /// Fast when the gain opens, slower when it closes.
    const ATTACK: f32 = 0.7;
    const RELEASE: f32 = 0.3;

    fn new(noise: Vec<f32>) -> Self {
        let n = noise.len();
        Self {
            noise,
            previous: vec![1.0; n],
            raw: vec![1.0; n],
        }
    }

    // Neighbouring bins are read by index.
    #[allow(clippy::needless_range_loop)]
    fn apply(&mut self, spectrum: &mut [Complex32]) {
        let bins = spectrum.len();
        for k in 0..bins {
            let mag = spectrum[k].norm();
            self.raw[k] =
                (1.0 - Self::OVER_SUBTRACTION * self.noise[k] / mag.max(1e-12)).max(Self::FLOOR);
        }
        for k in 0..bins {
            let smoothed = (self.raw[k.saturating_sub(1)]
                + 2.0 * self.raw[k]
                + self.raw[(k + 1).min(bins - 1)])
                / 4.0;
            let coeff = if smoothed > self.previous[k] {
                Self::ATTACK
            } else {
                Self::RELEASE
            };
            let g = self.previous[k] + coeff * (smoothed - self.previous[k]);
            self.previous[k] = g;
            spectrum[k] *= g;
        }
    }
}

/// Loudness leveler: one gain per window, aimed at the target level, interpolated between
/// window centres. Quiet windows (pauses) keep the neighbouring speech's gain, so pauses aren't
/// pumped up into noise.
struct Leveler {
    /// Linear gain per window.
    gains: Vec<f32>,
    window: usize,
}

impl Leveler {
    /// Screen Studio's leveler: −18 dB, ±30 dB of gain, 1000 ms windows.
    const TARGET_DB: f64 = -18.0;
    const WINDOW_SECONDS: f64 = 1.0;

    /// Measures `src` window by window.
    fn measure(src: &mut dyn Source, report: &mut dyn FnMut(f64)) -> Result<Self, MediaError> {
        let window = (Self::WINDOW_SECONDS * f64::from(SAMPLE_RATE)) as usize;
        let mut powers = Vec::new();
        let (mut acc, mut filled) = (0.0f64, 0usize);
        for_each_chunk(src, |chunk, f| {
            for s in chunk {
                acc += f64::from(*s) * f64::from(*s);
                filled += 1;
                if filled == window {
                    powers.push(acc / filled as f64);
                    acc = 0.0;
                    filled = 0;
                }
            }
            report(f);
            Ok(())
        })?;
        if filled > 0 {
            powers.push(acc / filled as f64);
        }
        Ok(Self {
            gains: Self::gains(&powers),
            window,
        })
    }

    /// Gains for window powers: active windows (above −60 dBFS and within 25 dB of the loud,
    /// 99th percentile, level) aim at the target; the rest take the nearest active gain.
    fn gains(powers: &[f64]) -> Vec<f32> {
        let mut sorted: Vec<f64> = powers.iter().copied().filter(|p| *p > 0.0).collect();
        sorted.sort_by(f64::total_cmp);
        let Some(&last) = sorted.last() else {
            return vec![1.0; powers.len()];
        };
        let loud = sorted
            .get((sorted.len() as f64 * 0.99) as usize)
            .copied()
            .unwrap_or(last);
        let threshold = 10f64.powf(-6.0).max(loud * 10f64.powf(-2.5));
        let db: Vec<Option<f64>> = powers
            .iter()
            .map(|p| {
                (*p >= threshold).then(|| {
                    let level = 10.0 * p.log10();
                    (Self::TARGET_DB - level).clamp(-MAX_GAIN_DB, MAX_GAIN_DB)
                })
            })
            .collect();
        let active: Vec<usize> = (0..db.len()).filter(|&i| db[i].is_some()).collect();
        (0..db.len())
            .map(|i| {
                let g = db[i].or_else(|| {
                    let j = active.partition_point(|&a| a < i);
                    let before = j.checked_sub(1).map(|j| active[j]);
                    let after = active.get(j).copied();
                    let nearest = match (before, after) {
                        (Some(b), Some(a)) => {
                            if i - b <= a - i {
                                b
                            } else {
                                a
                            }
                        }
                        (Some(b), None) => b,
                        (None, Some(a)) => a,
                        (None, None) => return Some(0.0),
                    };
                    db[nearest]
                });
                10f64.powf(g.unwrap_or(0.0) / 20.0) as f32
            })
            .collect()
    }

    /// The gain at sample `n`.
    fn gain_at(&self, n: usize) -> f32 {
        let Some(&last) = self.gains.last() else {
            return 1.0;
        };
        let pos = n as f64 / self.window as f64 - 0.5;
        if pos <= 0.0 {
            return self.gains[0];
        }
        let i = pos.floor() as usize;
        if i + 1 >= self.gains.len() {
            return last;
        }
        let t = (pos - i as f64) as f32;
        self.gains[i] + (self.gains[i + 1] - self.gains[i]) * t
    }
}

/// Instant-attack peak limiter: no sample exceeds the ceiling; recovers over ~80 ms.
struct Limiter {
    ceiling: f32,
    release: f32,
    reduction: f32,
}

impl Limiter {
    fn new(ceiling: f32) -> Self {
        Self {
            ceiling,
            release: (1.0 - (-1.0 / (0.08 * f64::from(SAMPLE_RATE))).exp()) as f32,
            reduction: 1.0,
        }
    }

    fn apply(&mut self, samples: &mut [f32], gain: f32) {
        for s in samples {
            let peak = (*s * gain).abs();
            self.reduction += self.release * (1.0 - self.reduction);
            if peak * self.reduction > self.ceiling {
                self.reduction = self.ceiling / peak;
            }
            *s *= gain * self.reduction;
        }
    }
}

/// A biquad filter (RBJ cookbook), direct form I.
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl Biquad {
    fn from(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b: [(b0 / a0) as f32, (b1 / a0) as f32, (b2 / a0) as f32],
            a: [(a1 / a0) as f32, (a2 / a0) as f32],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn high_pass(freq: f64) -> Self {
        let w0 = std::f64::consts::TAU * freq / f64::from(SAMPLE_RATE);
        let (c, alpha) = (w0.cos(), w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2));
        Self::from(
            (1.0 + c) / 2.0,
            -(1.0 + c),
            (1.0 + c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    /// A band pass (0 dB at its centre) around `freq`, `octaves` wide.
    fn band_pass(freq: f64, octaves: f64) -> Self {
        let w0 = std::f64::consts::TAU * freq / f64::from(SAMPLE_RATE);
        let alpha = w0.sin() * (std::f64::consts::LN_2 / 2.0 * octaves * w0 / w0.sin()).sinh();
        Self::from(
            alpha,
            0.0,
            -alpha,
            1.0 + alpha,
            -2.0 * w0.cos(),
            1.0 - alpha,
        )
    }

    /// The band pass from `lo` to `hi` Hz (centred geometrically).
    fn band(lo: f64, hi: f64) -> Self {
        Self::band_pass((lo * hi).sqrt(), (hi / lo).log2())
    }

    /// A bell `gain_db` deep or high at `freq`, `octaves` wide.
    fn peaking(freq: f64, octaves: f64, gain_db: f64) -> Self {
        let w0 = std::f64::consts::TAU * freq / f64::from(SAMPLE_RATE);
        let a = 10f64.powf(gain_db / 40.0);
        let alpha = w0.sin() * (std::f64::consts::LN_2 / 2.0 * octaves * w0 / w0.sin()).sinh();
        let c = w0.cos();
        Self::from(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        )
    }

    fn process(&mut self, samples: &mut [f32]) {
        for s in samples {
            let x = *s;
            let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
                - self.a[0] * self.y[0]
                - self.a[1] * self.y[1];
            self.x = [x, self.x[0]];
            self.y = [y, self.y[0]];
            *s = y;
        }
    }
}

/// De-esser as a dynamic EQ, with Screen Studio's settings: the 5–9 kHz band is watched, and
/// when it goes over −23 dB the 3.5–12.5 kHz band is cut (ratio 4, at most 8 dB; 1 ms attack,
/// 50 ms release).
struct DeEsser {
    detector: Biquad,
    band: Biquad,
    envelope: f32,
    attack: f32,
    release: f32,
}

impl DeEsser {
    const THRESHOLD_DB: f32 = -23.0;
    const RATIO: f32 = 4.0;
    const MAX_CUT_DB: f32 = 8.0;

    fn new() -> Self {
        let coeff = |seconds: f64| (1.0 - (-1.0 / (seconds * f64::from(SAMPLE_RATE))).exp()) as f32;
        Self {
            detector: Biquad::band(5_000.0, 9_000.0),
            band: Biquad::band(3_500.0, 12_500.0),
            envelope: 0.0,
            attack: coeff(0.001),
            release: coeff(0.050),
        }
    }

    fn process(&mut self, samples: &mut [f32]) {
        let mut detected = samples.to_vec();
        self.detector.process(&mut detected);
        let mut band = samples.to_vec();
        self.band.process(&mut band);
        for ((s, d), b) in samples.iter_mut().zip(&detected).zip(&band) {
            let level = d.abs();
            let coeff = if level > self.envelope {
                self.attack
            } else {
                self.release
            };
            self.envelope += coeff * (level - self.envelope);
            let over = 20.0 * self.envelope.max(1e-9).log10() - Self::THRESHOLD_DB;
            if over > 0.0 {
                let cut = (over * (1.0 - 1.0 / Self::RATIO)).min(Self::MAX_CUT_DB);
                // Take the band out and put it back `cut` dB quieter.
                *s -= b * (1.0 - 10f32.powf(-cut / 20.0));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Passes

/// Mono audio played through a fixed gain.
struct Gained<'a> {
    inner: &'a mut dyn Source,
    gain: f32,
}

impl Source for Gained<'_> {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError> {
        let n = self.inner.read(out)?;
        out[..n].iter_mut().for_each(|s| *s *= self.gain);
        Ok(n)
    }

    fn rewind(&mut self) -> Result<(), MediaError> {
        self.inner.rewind()
    }

    fn len(&self) -> usize {
        self.inner.len()
    }
}

/// The gain that puts the peak at −6 dB (1 for an essentially silent channel, which isn't
/// boosted into noise).
fn peak_gain(src: &mut dyn Source, report: &mut dyn FnMut(f64)) -> Result<f32, MediaError> {
    let mut peak = 0.0f32;
    for_each_chunk(src, |chunk, f| {
        peak = chunk.iter().fold(peak, |m, s| m.max(s.abs()));
        report(f);
        Ok(())
    })?;
    Ok(if peak > 0.0005 {
        10f32.powf(-6.0 / 20.0) / peak
    } else {
        1.0
    })
}

/// STFT frames whose energy is within the quietest ~10%: they define the noise profile.
fn quiet_frames(
    src: &mut dyn Source,
    report: &mut dyn FnMut(f64),
) -> Result<Vec<bool>, MediaError> {
    let mut blocks = Vec::new();
    let (mut acc, mut filled) = (0.0f32, 0usize);
    for_each_chunk(src, |chunk, f| {
        for s in chunk {
            acc += s * s;
            filled += 1;
            if filled == HOP {
                blocks.push(acc);
                acc = 0.0;
                filled = 0;
            }
        }
        report(f);
        Ok(())
    })?;
    if filled > 0 {
        blocks.push(acc);
    }
    // Frame k of the padded signal covers hop blocks k-3…k; frames touching the padding are
    // left out.
    let span = FRAME / HOP;
    if blocks.len() < span {
        return Ok(Vec::new());
    }
    let mut energies = vec![-1.0f32; blocks.len() + span];
    for k in (span - 1)..blocks.len() {
        energies[k] = blocks[k + 1 - span..=k].iter().sum();
    }
    let mut candidates: Vec<f32> = energies.iter().copied().filter(|e| *e > 1e-9).collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    candidates.sort_by(f32::total_cmp);
    let threshold = candidates[((candidates.len() as f64 * 0.1) as usize).saturating_sub(1)];
    Ok(energies
        .iter()
        .map(|e| *e > 1e-9 && *e <= threshold)
        .collect())
}

/// Mean per-bin magnitude over the quiet frames; `None` with nothing to go on.
fn noise_profile(
    src: &mut dyn Source,
    quiet: &[bool],
    report: &mut dyn FnMut(f64),
) -> Result<Option<Vec<f32>>, MediaError> {
    if !quiet.contains(&true) {
        return Ok(None);
    }
    let mut stft = Stft::new(false);
    let mut sums = vec![0.0f32; FRAME / 2 + 1];
    let mut count = 0usize;
    for_each_chunk(src, |chunk, f| {
        stft.push(chunk, |frame, spectrum| {
            if quiet.get(frame).copied().unwrap_or(false) {
                for (s, c) in sums.iter_mut().zip(spectrum.iter()) {
                    *s += c.norm();
                }
                count += 1;
            }
        });
        report(f);
        Ok(())
    })?;
    Ok((count > 0).then(|| sums.iter().map(|s| s / count as f32).collect()))
}

/// Noise reduction into a temporary file.
fn denoise(src: &mut dyn Source, report: &mut dyn FnMut(f64)) -> Result<Temp, MediaError> {
    let quiet = quiet_frames(src, &mut |f| report(f * 0.25))?;
    let profile = noise_profile(src, &quiet, &mut |f| report(0.25 + f * 0.35))?;
    let mut gate = profile.map(SpectralGate::new);
    let total = src.len();
    let (temp, mut w) = Temp::create()?;
    let mut stft = Stft::new(true);
    let mut written = 0usize;
    let emit = |w: &mut BufWriter<File>,
                samples: Vec<f32>,
                written: &mut usize|
     -> Result<(), MediaError> {
        let n = samples.len().min(total - *written);
        write_samples(w, &samples[..n])?;
        *written += n;
        Ok(())
    };
    for_each_chunk(src, |chunk, f| {
        let out = stft.push(chunk, |_, spectrum| {
            if let Some(g) = gate.as_mut() {
                g.apply(spectrum);
            }
        });
        emit(&mut w, out, &mut written)?;
        report(0.6 + f * 0.4);
        Ok(())
    })?;
    // Flush the tail still in the overlap-add buffers.
    let tail = stft.push(&vec![0.0; FRAME], |_, spectrum| {
        if let Some(g) = gate.as_mut() {
            g.apply(spectrum);
        }
    });
    emit(&mut w, tail, &mut written)?;
    temp.finish(w, written)
}

/// The podcast voice shaping: rumble filter, a dip at 4 kHz, de-esser, limiter.
fn shape(src: &mut dyn Source) -> Result<Temp, MediaError> {
    let mut filters = [Biquad::high_pass(70.0), Biquad::peaking(4_000.0, 0.3, -3.0)];
    let mut de_esser = DeEsser::new();
    let mut limiter = Limiter::new(1.0);
    let (temp, mut w) = Temp::create()?;
    let mut written = 0;
    for_each_chunk(src, |chunk, _| {
        let mut buf = chunk.to_vec();
        for f in &mut filters {
            f.process(&mut buf);
        }
        de_esser.process(&mut buf);
        limiter.apply(&mut buf, 1.0);
        write_samples(&mut w, &buf)?;
        written += buf.len();
        Ok(())
    })?;
    temp.finish(w, written)
}

/// Processes a microphone recording with `preset`, handing the result (mono, 48 kHz) to
/// `write` in pieces. `progress` gets 0…1.
pub fn process_microphone(
    decoder: &mut dyn AudioDecoder,
    preset: MicPreset,
    write: &mut dyn FnMut(&[f32]) -> Result<(), MediaError>,
    progress: &mut dyn FnMut(f64),
) -> Result<(), MediaError> {
    let total = (decoder.duration() * f64::from(SAMPLE_RATE)).round() as usize;
    let mut decoded = Decoded {
        decoder,
        position: 0,
        total,
        stereo: Vec::new(),
    };
    if preset == MicPreset::Off {
        return for_each_chunk(&mut decoded, |chunk, f| {
            write(chunk)?;
            progress(f);
            Ok(())
        });
    }
    // Peak-normalized to −6 dB first, before anything else.
    let gain = peak_gain(&mut decoded, &mut |f| progress(f * 0.1))?;
    let mut normalized = Gained {
        inner: &mut decoded,
        gain,
    };
    if preset == MicPreset::Standard {
        return for_each_chunk(&mut normalized, |chunk, f| {
            write(chunk)?;
            progress(0.1 + f * 0.9);
            Ok(())
        });
    }
    if preset == MicPreset::Loud {
        return leveled(&mut normalized, write, &mut |f| progress(0.1 + f * 0.9));
    }
    let mut denoised = denoise(&mut normalized, &mut |f| progress(0.1 + f * 0.5))?;
    if preset == MicPreset::NoiseReduction {
        return for_each_chunk(&mut denoised, |chunk, f| {
            write(chunk)?;
            progress(0.6 + f * 0.4);
            Ok(())
        });
    }
    // Podcast: shaping, then the leveler with peaks under −1 dB.
    let mut shaped = shape(&mut denoised)?;
    drop(denoised);
    leveled(&mut shaped, write, &mut |f| progress(0.6 + f * 0.4))
}

/// `src` brought to an even level, peaks limited to −1 dB.
fn leveled(
    src: &mut dyn Source,
    write: &mut dyn FnMut(&[f32]) -> Result<(), MediaError>,
    progress: &mut dyn FnMut(f64),
) -> Result<(), MediaError> {
    let leveler = Leveler::measure(src, &mut |f| progress(f * 0.4))?;
    let mut limiter = Limiter::new(10f32.powf(-1.0 / 20.0));
    let mut n = 0usize;
    for_each_chunk(src, |chunk, f| {
        let mut buf = chunk.to_vec();
        for s in &mut buf {
            *s *= leveler.gain_at(n);
            n += 1;
        }
        limiter.apply(&mut buf, 1.0);
        write(&buf)?;
        progress(0.4 + f * 0.6);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A decoder over samples in memory (stereo out, as files decode).
    struct Memory(Vec<f32>);

    impl AudioDecoder for Memory {
        fn duration(&self) -> f64 {
            self.0.len() as f64 / f64::from(SAMPLE_RATE)
        }

        fn read(&mut self, t: f64, out: &mut [f32]) -> Result<(), MediaError> {
            let start = (t * f64::from(SAMPLE_RATE)).round() as usize;
            for (i, f) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let s = self.0.get(start + i).copied().unwrap_or(0.0);
                *f = [s, s];
            }
            Ok(())
        }
    }

    fn noise(n: usize, level: f32) -> Vec<f32> {
        let mut x = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 * 2.0 - 1.0) * level
            })
            .collect()
    }

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    fn run(input: Vec<f32>, preset: MicPreset) -> Vec<f32> {
        let mut out = Vec::new();
        process_microphone(
            &mut Memory(input),
            preset,
            &mut |s| {
                out.extend_from_slice(s);
                Ok(())
            },
            &mut |_| {},
        )
        .unwrap();
        out
    }

    /// Without a gate the transform gives back its input, in place.
    #[test]
    fn stft_reconstructs_in_place() {
        let input = noise(20_000, 0.5);
        let mut stft = Stft::new(true);
        let mut out = stft.push(&input, |_, _| {});
        out.extend(stft.push(&vec![0.0; FRAME], |_, _| {}));
        for i in 3000..17_000 {
            assert!(
                (out[i] - input[i]).abs() < 1e-3,
                "{i}: {} vs {}",
                out[i],
                input[i]
            );
        }
    }

    /// Standard keeps the length and puts the peak at −6 dB.
    #[test]
    fn standard_normalizes_peaks() {
        let rate = SAMPLE_RATE as usize;
        let input: Vec<f32> = (0..rate).map(|i| (i as f32 * 0.05).sin() * 0.1).collect();
        let out = run(input, MicPreset::Standard);
        assert_eq!(out.len(), rate);
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((20.0 * peak.log10() + 6.0).abs() < 0.1, "{peak}");
    }

    /// Noise reduction quiets the pauses between speech much more than the speech.
    #[test]
    fn reduces_noise_in_pauses() {
        let rate = SAMPLE_RATE as usize;
        // Half a second of tone ("speech") every second, over steady noise.
        let mut input = noise(rate * 4, 0.02);
        for (i, s) in input.iter_mut().enumerate() {
            if (i / (rate / 2)) % 2 == 1 {
                *s += (i as f32 * std::f32::consts::TAU * 440.0 / rate as f32).sin() * 0.3;
            }
        }
        let pause = |s: &[f32]| rms(&s[rate * 2 + 2000..rate * 2 + rate / 2 - 2000]);
        let speech = |s: &[f32]| rms(&s[rate * 2 + rate / 2 + 2000..rate * 3 - 2000]);
        let before = speech(&input) / pause(&input);
        let out = run(input, MicPreset::NoiseReduction);
        assert_eq!(out.len(), rate * 4);
        let after = speech(&out) / pause(&out);
        assert!(
            after > before * 4.0,
            "speech/noise {before:.1} → {after:.1}"
        );
    }

    /// The de-esser cuts loud sibilance and leaves the voice's body alone.
    #[test]
    fn de_esser_cuts_loud_sibilance_only() {
        let rate = SAMPLE_RATE as f32;
        let tone = |hz: f32, amp: f32| -> Vec<f32> {
            (0..SAMPLE_RATE as usize)
                .map(|i| (i as f32 * std::f32::consts::TAU * hz / rate).sin() * amp)
                .collect()
        };
        let through = |input: &[f32]| {
            let mut buf = input.to_vec();
            DeEsser::new().process(&mut buf);
            rms(&buf[4800..]) / rms(&input[4800..])
        };
        // 7 kHz at −6 dB: well over the −23 dB threshold, cut by the full 8 dB (about 0.4×).
        let ess = through(&tone(7_000.0, 0.5));
        assert!((0.3..0.55).contains(&ess), "{ess}");
        // Quiet sibilance is under the threshold.
        let quiet = through(&tone(7_000.0, 0.02));
        assert!(quiet > 0.97, "{quiet}");
        // A 300 Hz voice isn't touched.
        let voice = through(&tone(300.0, 0.5));
        assert!(voice > 0.97, "{voice}");
    }

    /// The leveler brings quiet and loud windows to the target, and pauses keep the gain of
    /// the speech around them.
    #[test]
    fn leveler_gains_per_window() {
        let db = |g: f32| 20.0 * g.log10();
        let power = |level_db: f64| 10f64.powf(level_db / 10.0);
        let gains = Leveler::gains(&[power(-30.0), power(-80.0), power(-12.0), power(-150.0)]);
        assert!((db(gains[0]) - 12.0).abs() < 0.01);
        assert!(
            (db(gains[1]) - 12.0).abs() < 0.01,
            "pause takes its neighbour's gain"
        );
        assert!((db(gains[2]) + 6.0).abs() < 0.01);
        assert!((db(gains[3]) + 6.0).abs() < 0.01);
        // Gain is capped at ±30 dB.
        let capped = Leveler::gains(&[power(-55.0)]);
        assert!((db(capped[0]) - 30.0).abs() < 0.01);
    }

    /// Podcast levels speech to about −18 dB RMS with peaks under −1 dB.
    #[test]
    fn podcast_levels_speech() {
        let rate = SAMPLE_RATE as usize;
        let input: Vec<f32> = (0..rate * 2)
            .map(|i| (i as f32 * std::f32::consts::TAU * 300.0 / rate as f32).sin() * 0.05)
            .collect();
        let out = run(input, MicPreset::Podcast);
        let level = 20.0 * rms(&out[rate / 2..rate * 3 / 2]).log10();
        assert!((level + 18.0).abs() < 1.5, "{level} dB");
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(20.0 * peak.log10() <= -0.99, "{peak}");
    }
}
