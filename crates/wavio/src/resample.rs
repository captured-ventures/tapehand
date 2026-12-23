//! Sample-rate conversion for the import path (`add-track`, spec §6.4): any supported source rate
//! is converted to the engine's 48 kHz once, on load. Parameters, alignment and determinism are
//! documented on [`resample()`].

use crate::WavError;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{calculate_cutoff, Async, FixedAsync, Indexing, Resampler, SincInterpolationParameters, SincInterpolationType, WindowFunction};

/// Lowest source rate accepted by the resampling import path.
pub const MIN_SOURCE_RATE: u32 = 8_000;
/// Highest source rate accepted by the resampling import path.
pub const MAX_SOURCE_RATE: u32 = 384_000;

/// Sinc filter length (taps, in source samples) at ratios >= 1; scaled up when downsampling.
pub const SINC_LEN: usize = 256;
/// Number of precomputed sub-sample sinc positions.
pub const OVERSAMPLING: usize = 256;
const WINDOW: WindowFunction = WindowFunction::BlackmanHarris2;
/// Input frames per rubato call. Changing it changes speed and, at rounding level, the exact
/// output bits (rubato accumulates its position per chunk), so it is part of the determinism.
const CHUNK: usize = 1024;

/// Error unless `rate` is in `MIN_SOURCE_RATE..=MAX_SOURCE_RATE`.
pub(crate) fn check_rate(rate: u32) -> Result<(), WavError> {
    if (MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&rate) { Ok(()) } else { Err(WavError::UnsupportedSampleRate(rate)) }
}

/// Output frame count for `frames` input frames: `round(frames * to / from)`, halves rounded up,
/// computed exactly in integers. Returns 0 when `from` is 0.
pub fn resampled_len(frames: usize, from: u32, to: u32) -> usize {
    if from == 0 { return 0; }
    let (n, from, to) = (frames as u128, from as u128, to as u128);
    ((2 * n * to + from) / (2 * from)) as usize
}

fn resampler_error(e: impl std::fmt::Display) -> WavError { WavError::InvalidInput(format!("resampler: {e}")) }

/// Resample interleaved audio (1 or 2 channels) from `from` Hz to `to` Hz.
///
/// Both rates must be in `MIN_SOURCE_RATE..=MAX_SOURCE_RATE` (else
/// [`WavError::UnsupportedSampleRate`]), the channel count 1 or 2 and the samples whole, finite
/// frames (else [`WavError::InvalidInput`]). When `from == to` the input is returned unchanged
/// (bit-identical, no resampler involved). Otherwise the result has exactly
/// [`resampled_len`]`(frames, from, to)` frames, time-aligned with the input. Never panics.
///
/// # Resampler
/// [`rubato`] 5.x, windowed-sinc interpolation (its `Async` resampler, built without the FFT
/// feature; "async" only means "any ratio", it uses no threads). The ratio is fixed at
/// construction and never changed. Parameters:
///
/// - filter length [`SINC_LEN`] = 256 taps (in source samples) when upsampling or at equal rates.
///   When downsampling the length is scaled by `from / to` (rounded up to a multiple of 8), so the
///   filter spans the same number of *output* samples and the transition band stays equally
///   narrow relative to the output Nyquist (96 kHz -> 48 kHz uses 512 taps, 384 kHz -> 2048).
/// - window: squared Blackman-Harris (`BlackmanHarris2`), rubato's highest-attenuation window.
/// - cutoff: rubato's automatic cutoff for 256 taps with that window
///   (`calculate_cutoff(256, BlackmanHarris2)` = 0.947 of the lower Nyquist: about 20.9 kHz for
///   44.1 kHz sources, 22.7 kHz when downsampling to 48 kHz), pinned so it
///   does not move with the scaled length; rubato scales it by `to / from` when downsampling,
///   so it is always relative to the lower of the two Nyquist frequencies.
/// - [`OVERSAMPLING`] = 256 precomputed sub-sample sinc positions, cubic interpolation between
///   them.
/// - processing in f64 (the f32 input is widened, the result is rounded back to f32).
///
/// Every channel goes through its own 1-channel resampler, so the channels of a stereo file are
/// treated exactly like a mono file (bit-identical per channel) and never mix: a silent channel
/// stays exactly 0.0.
///
/// # Length and alignment
/// The output has exactly `round(frames * to / from)` frames, rounding halves up
/// ([`resampled_len`], integer arithmetic). The resampler's delay is compensated exactly: a few
/// zero frames are put in front of the input so that the delay is a whole number of output
/// frames, those frames are dropped, and the tail is flushed with zero input. Output frame `j`
/// is therefore the source signal at time `j / to`: an event at source frame `i` lands at output
/// frame `i * to / from`. What remains is a constant 1/256 of a source frame early (rubato's
/// sinc-table indexing; 0.09 µs at 44.1 kHz, 0.5 µs at 8 kHz; details on `resample_channel`).
/// rubato's own `output_delay()` is not used: it truncates to whole frames and is one frame off
/// for this resampler. The padding is 19 frames for 44.1 kHz and none for 96 kHz; it is at most
/// `from / gcd(from, to) - 1` frames, so about a second for odd rates such as 44 101 Hz.
///
/// # Determinism
/// No threads, clocks or randomness: the same input gives bit-identical output on every run.
/// rubato picks an AVX, SSE, NEON or scalar dot product by CPU feature at run time, so
/// bit-identity holds per machine and build, not across CPUs (the project's determinism contract
/// is the same).
pub fn resample(samples: &[f32], channels: u16, from: u32, to: u32) -> Result<Vec<f32>, WavError> {
    let ch = validate_resample(samples, channels, from, to)?;
    if from == to { return Ok(samples.to_vec()); }
    let frames = samples.len() / ch;
    let out_frames = resampled_len(frames, from, to);
    if frames == 0 || out_frames == 0 { return Ok(vec![0.0; out_frames * ch]); }
    let planes = resample_planes(samples, ch, from, to, frames, out_frames)?;
    let mut out = vec![0.0f32; out_frames * ch];
    if ch == 1 {
        out.copy_from_slice(&planes[0]);
    } else {
        for (dst, (&l, &r)) in out.chunks_exact_mut(2).zip(planes[0].iter().zip(&planes[1])) {
            dst[0] = l;
            dst[1] = r;
        }
    }
    Ok(out)
}

/// Resample interleaved audio directly into planar channels (`1` or `2` `Vec<f32>`s).
///
/// When `from == to`, mono moves `samples` with zero copies and stereo deinterleaves in one pass.
/// Otherwise each channel streams through `rubato` in fixed chunks (avoiding whole-file `f64`
/// buffers) and produces bit-identical output to [`resample()`].
pub fn resample_to_planar(samples: Vec<f32>, channels: u16, from: u32, to: u32) -> Result<Vec<Vec<f32>>, WavError> {
    let ch = validate_resample(&samples, channels, from, to)?;
    if from == to {
        if ch == 1 { return Ok(vec![samples]); }
        let frames = samples.len() / 2;
        let mut l = Vec::with_capacity(frames);
        let mut r = Vec::with_capacity(frames);
        for f in samples.chunks_exact(2) {
            l.push(f[0]);
            r.push(f[1]);
        }
        return Ok(vec![l, r]);
    }
    let frames = samples.len() / ch;
    let out_frames = resampled_len(frames, from, to);
    if frames == 0 || out_frames == 0 { return Ok(vec![vec![0.0; out_frames]; ch]); }
    resample_planes(&samples, ch, from, to, frames, out_frames)
}

fn validate_resample(samples: &[f32], channels: u16, from: u32, to: u32) -> Result<usize, WavError> {
    if !(1..=2).contains(&channels) {
        return Err(WavError::InvalidInput(format!("{channels} channels (only mono and stereo)")));
    }
    let ch = channels as usize;
    if !samples.len().is_multiple_of(ch) {
        return Err(WavError::InvalidInput(format!("{} samples is not a whole number of {ch}-channel frames", samples.len())));
    }
    check_rate(from)?;
    check_rate(to)?;
    if let Some(k) = samples.iter().position(|x| !x.is_finite()) {
        return Err(WavError::InvalidInput(format!("non-finite sample at frame {}", k / ch)));
    }
    Ok(ch)
}

fn resample_planes(samples: &[f32], ch: usize, from: u32, to: u32, frames: usize, out_frames: usize) -> Result<Vec<Vec<f32>>, WavError> {
    let planes: Vec<Vec<f32>> = if ch == 1 {
        let mut r = make_resampler(from, to)?;
        vec![resample_channel(samples, 1, 0, frames, from, to, out_frames, &mut r)?]
    } else if frames >= 65_536 {
        // Resample independent stereo channels in parallel for longer files.
        let (l, r) = std::thread::scope(|s| {
            let hl = s.spawn(|| {
                let mut res = make_resampler(from, to)?;
                resample_channel(samples, 2, 0, frames, from, to, out_frames, &mut res)
            });
            let hr = s.spawn(|| {
                let mut res = make_resampler(from, to)?;
                resample_channel(samples, 2, 1, frames, from, to, out_frames, &mut res)
            });
            (hl.join().expect("resampler thread"), hr.join().expect("resampler thread"))
        });
        vec![l?, r?]
    } else {
        let mut res = make_resampler(from, to)?;
        let l = resample_channel(samples, 2, 0, frames, from, to, out_frames, &mut res)?;
        res.reset();
        let r = resample_channel(samples, 2, 1, frames, from, to, out_frames, &mut res)?;
        vec![l, r]
    };
    // finite input near f32::MAX can overshoot past it (sinc ringing)
    let bad = planes.iter().filter_map(|p| p.iter().position(|x| !x.is_finite())).min();
    if let Some(frame) = bad {
        return Err(WavError::InvalidInput(format!("resampled sample at frame {frame} is not finite (input level near the f32 limit)")));
    }
    Ok(planes)
}

/// The sinc parameters used for `from -> to` (see the module docs).
pub(crate) fn sinc_parameters(from: u32, to: u32) -> SincInterpolationParameters {
    let sinc_len = if to < from { (SINC_LEN * from as usize).div_ceil(to as usize).next_multiple_of(8) } else { SINC_LEN };
    SincInterpolationParameters::new(sinc_len, WINDOW)
        .f_cutoff(calculate_cutoff::<f32>(SINC_LEN, WINDOW))
        .oversampling_factor(OVERSAMPLING)
        .interpolation(SincInterpolationType::Cubic)
}

fn make_resampler(from: u32, to: u32) -> Result<Async<f64>, WavError> {
    let params = sinc_parameters(from, to);
    Async::<f64>::new_sinc(to as f64 / from as f64, 1.0, &params, CHUNK, 1, FixedAsync::Input).map_err(resampler_error)
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 { (a, b) = (b, a % b); }
    a
}

/// One channel, `frames > 0` frames, to exactly `out_frames` frames, time-aligned.
///
/// Streams input in fixed [`CHUNK`]-frame slices instead of allocating whole-file `f64` input,
/// padded, and output vectors. Every call into `rubato` receives the exact same `f64` slice and
/// `partial_len` as a contiguous padded buffer, so output is bit-for-bit identical.
///
/// Delay: in rubato 5.1.1's sinc resampler, output frame `j` (counting every frame it produces,
/// from the first call after a reset) is the input at source frame
/// `(j + 1) / r - L / 2 + 1 / OVERSAMPLING` (`r = to / from`, `L` = filter taps), which works out
/// from its start index `-(L - 1)`, its step-then-sample loop and its sinc table layout. That is a
/// delay of `L·r/2 - 1 - r/OVERSAMPLING` output frames (the `- 1` is why its own
/// `output_delay()`, `floor(L·r/2)`, trims one frame too many). With `r = p / q` in lowest terms,
/// `k` leading zeros (`k` the smallest with `q | L/2 + k`) make the delay
/// `(L/2 + k)·p/q - 1`, a whole number of output frames, which is dropped from the front. What is
/// left is `1/OVERSAMPLING` of a source frame early (0.004 frames), a rubato table-indexing
/// detail; the tests pin all of this with impulses and sine phase at several rates.
fn resample_channel(
    samples: &[f32],
    ch: usize,
    c: usize,
    frames: usize,
    from: u32,
    to: u32,
    out_frames: usize,
    r: &mut Async<f64>,
) -> Result<Vec<f32>, WavError> {
    let params = sinc_parameters(from, to);
    let half = params.sinc_len.next_multiple_of(8) / 2;
    let g = gcd(from as u64, to as u64);
    let (p, q) = ((to as u64 / g) as usize, (from as u64 / g) as usize);
    let k = (q - half % q) % q;
    let skip = ((half + k) / q * p).checked_sub(1).ok_or_else(|| resampler_error("zero delay"))?;
    let total = skip + out_frames;
    let padded_len = k + frames;

    let mut in_chunk = vec![0.0f64; CHUNK];
    let mut out_chunk = vec![0.0f64; r.output_frames_max()];
    let out_cap = out_chunk.len();
    let mut out = vec![0.0f32; out_frames];

    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    // after the input runs out, zeros are fed (partial_len 0) to flush the filter's tail
    while out_pos < total {
        let need = r.input_frames_next();
        if in_chunk.len() < need { in_chunk.resize(need, 0.0); }
        let left = padded_len - in_pos;
        let take = left.min(need);
        if in_pos >= k {
            let base = (in_pos - k) * ch + c;
            if ch == 1 {
                for (dst, &s) in in_chunk[..take].iter_mut().zip(&samples[base..base + take]) {
                    *dst = f64::from(s);
                }
            } else {
                for i in 0..take {
                    in_chunk[i] = f64::from(samples[base + i * ch]);
                }
            }
        } else {
            let zeros = (k - in_pos).min(take);
            in_chunk[..zeros].fill(0.0);
            for i in zeros..take {
                in_chunk[i] = f64::from(samples[(in_pos + i - k) * ch + c]);
            }
        }
        if take < need { in_chunk[take..need].fill(0.0); }

        let mut ix = Indexing::new();
        if left < need { ix = ix.partial_len(left); }
        let input = InterleavedSlice::new(&in_chunk[..need], 1, need).map_err(resampler_error)?;
        let mut output = InterleavedSlice::new_mut(&mut out_chunk[..], 1, out_cap).map_err(resampler_error)?;
        let (n_in, n_out) = r.process_into_buffer(&input, &mut output, Some(&ix)).map_err(resampler_error)?;
        if n_out == 0 { return Err(resampler_error("no output")); }
        let keep_start = skip.saturating_sub(out_pos);
        let keep_end = n_out.min(total - out_pos);
        if keep_start < keep_end {
            let dst_base = out_pos + keep_start - skip;
            for (dst, &v) in out[dst_base..dst_base + (keep_end - keep_start)].iter_mut().zip(&out_chunk[keep_start..keep_end]) {
                *dst = v as f32;
            }
        }
        in_pos = (in_pos + n_in).min(padded_len);
        out_pos += n_out;
    }
    Ok(out)
}
