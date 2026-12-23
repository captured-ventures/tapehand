//! The long-term average spectrum in third octaves: where a signal's energy is.
//!
//! Welch's method: Hann windows of 16384 samples (341 ms), half overlapping, their power averaged
//! over the whole signal and over both channels, summed into the 30 base-ten third-octave bands
//! from 25 Hz to 20 kHz (IEC 61260: centres 1000 x 10^(k/10)). A band's level is in the same dBFS as an
//! RMS level (a full-scale sine in it reads -3.01), so all bands together add up to the
//! signal's RMS, and pink noise reads flat. Pauses count: they lower every band alike.
//!
//! A bin that straddles two bands is shared between them. Below about 60 Hz a band is only a few
//! bins (2.9 Hz) wide, so a strong tone shows in the bands next to its own there.

use std::f64::consts::PI;

use crate::{Signal, SAMPLE_RATE};

const N: usize = 16_384;
/// Bands below and above 1 kHz.
const BANDS: std::ops::RangeInclusive<i32> = -16..=13;
/// What the bands are called (IEC 61260 nominal centres), Hz.
const NOMINAL: [f64; 30] = [
    25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0,
    4000.0, 5000.0, 6300.0, 8000.0, 10_000.0, 12_500.0, 16_000.0, 20_000.0,
];

/// In-place radix-2 FFT; `tw[k]` = e^(-2 pi i k / N).
fn fft(re: &mut [f64], im: &mut [f64], tw: &[(f64, f64)]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (half, step) = (len / 2, n / len);
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let (c, s) = tw[k * step];
                let (a, b) = (start + k, start + k + half);
                let (x, y) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                (re[a], im[a]) = (re[a] + x, im[a] + y);
            }
        }
        len *= 2;
    }
}

/// Each band's nominal centre in Hz and its level in dBFS (None: nothing at all there).
pub fn third_octaves(s: Signal) -> Vec<(f64, Option<f64>)> {
    let n = s.frames();
    let tw: Vec<(f64, f64)> = (0..N / 2).map(|k| { let (s, c) = (-2.0 * PI * k as f64 / N as f64).sin_cos(); (c, s) }).collect();
    let win: Vec<f64> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()).collect();
    let mut power = vec![0.0f64; N / 2 + 1];
    let (mut re, mut im) = (vec![0.0f64; N], vec![0.0f64; N]);
    // Windows start half a window early and run past the end, so every sample counts the same.
    let mut at = -(N as i64 / 2);
    while at < n as i64 {
        for i in 0..N {
            let j = at + i as i64;
            let (l, r) = if (0..n as i64).contains(&j) { (s.l[j as usize] as f64, s.r[j as usize] as f64) } else { (0.0, 0.0) };
            (re[i], im[i]) = (l * win[i], r * win[i]);
        }
        // left as the real part, right as the imaginary: |Z(k)|^2 + |Z(-k)|^2 = 2 (|L|^2 + |R|^2)
        fft(&mut re, &mut im, &tw);
        for (k, p) in power.iter_mut().enumerate() {
            let m = (N - k) % N;
            *p += (re[k] * re[k] + im[k] * im[k] + re[m] * re[m] + im[m] * im[m]) / 2.0;
        }
        at += N as i64 / 2;
    }
    // To a mean square over both channels: two half-overlapping Hann windows weigh each sample by
    // w^2, 3/4 on average; one side of the spectrum holds half the power.
    let scale = if n > 0 { 2.0 / (N as f64 * 0.75 * n as f64 * 2.0) } else { 0.0 };
    let bin = SAMPLE_RATE as f64 / N as f64;
    BANDS
        .zip(NOMINAL)
        .map(|(b, name)| {
            let mid = 1000.0 * 10f64.powf(b as f64 / 10.0);
            let half = 10f64.powf(0.05);
            let (lo, hi) = (mid / half / bin, mid * half / bin);
            let (first, last) = ((lo - 0.5).ceil() as usize, (hi + 0.5).floor() as usize);
            let sum: f64 = (first..=last.min(N / 2))
                .map(|k| ((hi.min(k as f64 + 0.5) - lo.max(k as f64 - 0.5)).max(0.0)) * power[k])
                .sum();
            (name, crate::pow_db(sum * scale).filter(|d| *d > crate::SILENT_BELOW).map(|d| crate::round(d, 1)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(f: f64, a: f64, n: usize) -> Vec<f32> { (0..n).map(|i| (a * (2.0 * PI * f * i as f64 / 48_000.0).sin()) as f32).collect() }
    fn at(x: &[(f64, Option<f64>)], hz: f64) -> f64 { x.iter().find(|(f, _)| *f == hz).unwrap().1.unwrap_or(-999.0) }

    #[test]
    fn a_tone_shows_at_its_level_in_its_band() {
        for (f, band) in [(100.0, 100.0), (1000.0, 1000.0), (6300.0, 6300.0), (15_900.0, 16_000.0)] {
            // the length is no multiple of the window; faded, because a tone that starts or stops
            // dead does have energy everywhere
            let n = 200_003;
            let mut x = sine(f, 0.5, n);
            for i in 0..2400 {
                let g = i as f32 / 2400.0;
                x[i] *= g;
                x[n - 1 - i] *= g;
            }
            let s = third_octaves(Signal::mono(&x));
            assert!((at(&s, band) + 9.03).abs() < 0.15, "{f} Hz: {}", at(&s, band));
            assert!(s.iter().filter(|(b, _)| (b / band).log2().abs() > 0.5).all(|(b, d)| d.is_none_or(|d| d < -45.0) || *b < 60.0), "{f} Hz leaks: {s:?}");
        }
        // one side only: 3 dB less over both
        let (x, z) = (sine(1000.0, 0.5, 96_000), vec![0.0; 96_000]);
        assert!((at(&third_octaves(Signal::stereo(&z, &x)), 1000.0) + 12.04).abs() < 0.15);
    }

    #[test]
    fn the_bands_add_up_to_the_rms_and_silence_has_none() {
        // white noise: 3 dB more per octave, the bands' sum is the power up to 22.4 kHz
        let mut s = 1u64;
        let x: Vec<f32> = (0..200_000).map(|_| { s ^= s << 13; s ^= s >> 7; s ^= s << 17; ((s >> 40) as f32 / (1u32 << 23) as f32 - 1.0) * 0.5 }).collect();
        let t = third_octaves(Signal::mono(&x));
        assert!((at(&t, 8000.0) - at(&t, 1000.0) - 9.0).abs() < 0.6, "{t:?}");
        let sum: f64 = t.iter().map(|(_, d)| 10f64.powf(d.unwrap() / 10.0)).sum();
        let want = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64 * 22.387 / 24.0;
        assert!((10.0 * (sum / want).log10()).abs() < 0.1, "{}", 10.0 * (sum / want).log10());
        assert!(third_octaves(Signal::mono(&[0.0; 5000])).iter().all(|(_, d)| d.is_none()));
        assert_eq!(third_octaves(Signal::mono(&[])).len(), 30);
    }
}
