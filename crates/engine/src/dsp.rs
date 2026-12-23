//! Filters and small helpers shared by the built-in processors: second-order sections in f64 (low
//! corners at 48 kHz need the precision) and the units their parameters are shown in.
use std::f64::consts::PI;

use tapehand_core::SAMPLE_RATE;

pub(crate) const SR64: f64 = SAMPLE_RATE as f64;

/// Input samples are clamped to +/-40 dBFS; non-finite samples become 0.
pub(crate) const IN_CLAMP: f32 = 100.0;

/// Butterworth Q of a second-order section.
pub(crate) const BUTTER_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// Biquad coefficients, normalised to a0 = 1.
#[derive(Clone, Copy, Default)]
pub(crate) struct Coefs { pub b0: f64, pub b1: f64, pub b2: f64, pub a1: f64, pub a2: f64 }

impl Coefs {
    /// 1st-order bilinear high-pass.
    pub fn hp1(fc: f64) -> Self {
        let k = (PI * fc / SR64).tan();
        let n = 1.0 / (1.0 + k);
        Self { b0: n, b1: -n, b2: 0.0, a1: (k - 1.0) * n, a2: 0.0 }
    }
    /// RBJ 2nd-order high-pass.
    pub fn hp2(fc: f64, q: f64) -> Self {
        let w = 2.0 * PI * fc / SR64;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        let a0 = 1.0 + al;
        Self { b0: (1.0 + c) / 2.0 / a0, b1: -(1.0 + c) / a0, b2: (1.0 + c) / 2.0 / a0, a1: -2.0 * c / a0, a2: (1.0 - al) / a0 }
    }
    /// RBJ 2nd-order low-pass.
    pub fn lp2(fc: f64, q: f64) -> Self {
        let w = 2.0 * PI * fc / SR64;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        let a0 = 1.0 + al;
        Self { b0: (1.0 - c) / 2.0 / a0, b1: (1.0 - c) / a0, b2: (1.0 - c) / 2.0 / a0, a1: -2.0 * c / a0, a2: (1.0 - al) / a0 }
    }
    /// RBJ peaking bell.
    pub fn peak(fc: f64, q: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * PI * fc / SR64;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        let a0 = 1.0 + al / a;
        Self { b0: (1.0 + al * a) / a0, b1: -2.0 * c / a0, b2: (1.0 - al * a) / a0, a1: -2.0 * c / a0, a2: (1.0 - al / a) / a0 }
    }
    /// RBJ shelf without overshoot (Q = 1/sqrt 2): `gain_db` below `fc` (half of it at `fc`).
    pub fn low_shelf(fc: f64, gain_db: f64) -> Self { Self::shelf(fc, gain_db, -1.0) }
    /// The same above `fc`.
    pub fn high_shelf(fc: f64, gain_db: f64) -> Self { Self::shelf(fc, gain_db, 1.0) }
    /// `d`: 1 for a high shelf, -1 for a low one (the cosine terms change sign).
    fn shelf(fc: f64, gain_db: f64, d: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * PI * fc / SR64;
        let (s, c) = w.sin_cos();
        let k = 2.0 * a.sqrt() * s / (2.0 * BUTTER_Q);
        let (p, m, c) = (a + 1.0, a - 1.0, d * c);
        let a0 = p - m * c + k;
        Self {
            b0: a * (p + m * c + k) / a0,
            b1: -2.0 * d * a * (m + p * c) / a0,
            b2: a * (p + m * c - k) / a0,
            a1: 2.0 * d * (m - p * c) / a0,
            a2: (p - m * c - k) / a0,
        }
    }
    /// Magnitude at `f` Hz.
    #[cfg(test)]
    pub fn mag(&self, f: f64) -> f64 {
        let w = 2.0 * PI * f / SR64;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num = (self.b0 + self.b1 * c1 + self.b2 * c2).hypot(self.b1 * s1 + self.b2 * s2);
        let den = (1.0 + self.a1 * c1 + self.a2 * c2).hypot(self.a1 * s1 + self.a2 * s2);
        num / den
    }
}

/// Direct-form-I biquad state.
#[derive(Clone, Copy, Default)]
pub(crate) struct Bq { x1: f64, x2: f64, y1: f64, y2: f64 }

impl Bq {
    #[inline]
    pub fn run(&mut self, c: &Coefs, x: f64) -> f64 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
    /// Run this biquad over a slice in place, keeping state and coefficients in registers.
    #[inline]
    pub fn run_slice(&mut self, c: &Coefs, buf: &mut [f64]) {
        let (b0, b1, b2, a1, a2) = (c.b0, c.b1, c.b2, c.a1, c.a2);
        let (mut x1, mut x2, mut y1, mut y2) = (self.x1, self.x2, self.y1, self.y2);
        for s in buf.iter_mut() {
            let x = *s;
            let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            *s = y;
        }
        (self.x1, self.x2, self.y1, self.y2) = (x1, x2, y1, y2);
    }
    /// Clear denormals and anything not finite (once per block).
    pub fn flush(&mut self) {
        for v in [&mut self.x1, &mut self.x2, &mut self.y1, &mut self.y2] {
            if !v.is_finite() || v.abs() < 1.0e-25 { *v = 0.0; }
        }
    }
}

/// A low cut and a high cut (12 dB/oct, Butterworth) on a stereo signal; each can be off.
#[derive(Clone, Copy, Default)]
pub(crate) struct Cuts {
    low: Option<Coefs>,
    high: Option<Coefs>,
    lo: [Bq; 2],
    hi: [Bq; 2],
}

/// `low_cut` parameters are off here (their lowest value) ...
pub(crate) const LOW_CUT_OFF_HZ: f32 = 20.0;
/// ... and `high_cut` ones here (their highest).
pub(crate) const HIGH_CUT_OFF_HZ: f32 = 20_000.0;

impl Cuts {
    /// New corners. A filter that was off starts from rest.
    pub fn set(&mut self, low_hz: f32, high_hz: f32) {
        let low = (low_hz > LOW_CUT_OFF_HZ).then(|| Coefs::hp2(low_hz as f64, BUTTER_Q));
        let high = (high_hz < HIGH_CUT_OFF_HZ).then(|| Coefs::lp2(high_hz as f64, BUTTER_Q));
        if self.low.is_none() { self.lo = Default::default(); }
        if self.high.is_none() { self.hi = Default::default(); }
        (self.low, self.high) = (low, high);
    }
    #[inline]
    pub fn run(&mut self, ch: usize, mut x: f64) -> f64 {
        if let Some(c) = &self.low { x = self.lo[ch].run(c, x); }
        if let Some(c) = &self.high { x = self.hi[ch].run(c, x); }
        x
    }
    #[inline]
    pub fn run_low(&mut self, ch: usize, x: f64) -> f64 {
        if let Some(c) = &self.low { self.lo[ch].run(c, x) } else { x }
    }
    /// Run enabled cuts over `buf` in place (stage-outer, no per-sample Option checks).
    #[inline]
    pub fn run_slice(&mut self, ch: usize, buf: &mut [f64]) {
        if let Some(c) = &self.low { self.lo[ch].run_slice(c, buf); }
        if let Some(c) = &self.high { self.hi[ch].run_slice(c, buf); }
    }
    /// Copy channel 0 filter states into channel 1 (used when leaving a mono fast path).
    #[inline]
    pub fn sync_mono(&mut self) {
        self.lo[1] = self.lo[0];
        self.hi[1] = self.hi[0];
    }
    pub fn flush(&mut self) {
        for b in self.lo.iter_mut().chain(self.hi.iter_mut()) { b.flush(); }
    }
}

/// A sample as the processors take it: finite and within +/-[IN_CLAMP].
#[inline]
pub(crate) fn clean(x: f32) -> f32 { if x.is_finite() { x.clamp(-IN_CLAMP, IN_CLAMP) } else { 0.0 } }

/// Zero instead of a value too small to matter: a tail that dies away would otherwise end in
/// denormals, which are slow.
#[inline]
pub(crate) fn undenormal(x: f32) -> f32 { if x.abs() < 1.0e-18 { 0.0 } else { x } }

pub(crate) fn fmt_db(v: f32) -> String { format!("{v:+.1} dB") }
pub(crate) fn fmt_hz(v: f32) -> String { if v >= 1000.0 { format!("{:.2} kHz", v / 1000.0) } else { format!("{v:.0} Hz") } }
pub(crate) fn fmt_low_cut(v: f32) -> String { if v <= LOW_CUT_OFF_HZ { "OFF".into() } else { fmt_hz(v) } }
pub(crate) fn fmt_high_cut(v: f32) -> String { if v >= HIGH_CUT_OFF_HZ { "OFF".into() } else { fmt_hz(v) } }
pub(crate) fn fmt_ms(v: f32) -> String { format!("{v:.1} ms") }
pub(crate) fn fmt_pct(v: f32) -> String { format!("{v:.0}%") }

/// What the effects' tests measure with.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use tapehand_core::AudioEffect;

    /// `fx`'s output for `l` / `r`, fed in blocks of the sizes in `blocks`, over and over.
    pub fn run(fx: &mut dyn AudioEffect, l: &[f32], r: &[f32], blocks: &[usize]) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (l.to_vec(), r.to_vec());
        let (mut at, mut k) = (0, 0);
        while at < l.len() {
            let n = blocks[k % blocks.len()].min(l.len() - at);
            fx.process(&mut l[at..at + n], &mut r[at..at + n]);
            at += n;
            k += 1;
        }
        (l, r)
    }

    pub fn sine(f: f64, amp: f64, n: usize) -> Vec<f32> { (0..n).map(|i| (amp * (2.0 * PI * f * i as f64 / SR64).sin()) as f32).collect() }

    pub fn noise(seed: u64, amp: f32, n: usize) -> Vec<f32> {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                ((s >> 40) as f32 / (1u32 << 23) as f32 - 1.0) * amp
            })
            .collect()
    }

    pub fn power(x: &[f32]) -> f64 { x.iter().map(|v| *v as f64 * *v as f64).sum::<f64>() / x.len().max(1) as f64 }
    pub fn db(p: f64) -> f64 { 10.0 * p.max(1e-30).log10() }

    /// The level of `f` in `x`, as the amplitude of a sine.
    pub fn level_at(x: &[f32], f: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let (s, c) = (2.0 * PI * f * i as f64 / SR64).sin_cos();
            re += *v as f64 * c;
            im += *v as f64 * s;
        }
        2.0 * re.hypot(im) / x.len() as f64
    }

    /// Blocks of any size give the output whole ones give, to the bit.
    pub fn assert_split_invariant(mut make: impl FnMut() -> Box<dyn AudioEffect>) {
        let (l, r) = (noise(3, 0.5, 40_000), noise(4, 0.5, 40_000));
        let whole = run(&mut *make(), &l, &r, &[480]);
        for sizes in [&[1usize, 479][..], &[7, 480, 33, 256][..], &[1024][..]] {
            assert!(whole == run(&mut *make(), &l, &r, sizes), "blocks of {sizes:?} change the output");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(c: &Coefs, f: f64) -> f64 { 20.0 * c.mag(f).log10() }

    #[test]
    fn filters_have_the_response_they_are_named_for() {
        for g in [-12.0, -3.0, 6.0, 15.0] {
            let lo = Coefs::low_shelf(200.0, g);
            assert!((db(&lo, 5.0) - g).abs() < 0.05 && (db(&lo, 200.0) - g / 2.0).abs() < 0.05 && db(&lo, 8000.0).abs() < 0.05, "low shelf {g}");
            let hi = Coefs::high_shelf(5000.0, g);
            assert!((db(&hi, 23_500.0) - g).abs() < 0.1 && (db(&hi, 5000.0) - g / 2.0).abs() < 0.05 && db(&hi, 100.0).abs() < 0.05, "high shelf {g}");
            let bell = Coefs::peak(1000.0, 1.4, g);
            assert!((db(&bell, 1000.0) - g).abs() < 1e-6 && db(&bell, 20.0).abs() < 0.05 && db(&bell, 20_000.0).abs() < 0.1, "bell {g}");
        }
        for (c, stop, pass) in [(Coefs::hp2(100.0, BUTTER_Q), 25.0, 2000.0), (Coefs::lp2(1000.0, BUTTER_Q), 4000.0, 50.0)] {
            assert!(db(&c, pass).abs() < 0.05, "pass band {}", db(&c, pass));
            // two octaves into a 12 dB/oct slope (the low-pass is a little steeper: it reaches zero at Nyquist)
            assert!((-25.5..=-23.5).contains(&db(&c, stop)), "stop band {}", db(&c, stop));
        }
        assert!((db(&Coefs::hp2(100.0, BUTTER_Q), 100.0) + 3.01).abs() < 0.01);
    }
}
