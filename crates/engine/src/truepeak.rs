//! BS.1770 Annex 2 true-peak estimation: a 4x polyphase FIR interpolator, shared by the
//! loudness meter ([crate::loudness::LoudnessMeter], `tp:max`) and the true-peak limiter
//! ([crate::loudness::TruePeakLimiter] detector).
//!
//! # Coefficients
//! [TP_COEFFS] is copied verbatim from ITU-R BS.1770-5 (11/2023), Annex 2, section 3: "One set
//! of filter coefficients (for the order 48, 4-phase, FIR interpolating)" (the same table appears
//! in BS.1770-3/-4). They are dyadic fractions (multiples of 2^-13), so they are exact in f32.
//! Properties (computed from the table, see the unit tests):
//! - The 48-tap prototype (`h[4j + k] = TP_COEFFS[k][j]`, run at 192 kHz) is linear phase
//!   (symmetric) with a group delay of 23.5 taps at 192 kHz = **5.875 input samples**.
//! - Passband ripple (prototype, normalised to 1/4) is +0.10 / -0.11 dB from DC to 20 kHz;
//!   -1.8 dB at 22 kHz, -6.2 dB at 24 kHz; stop band (images) <= -39.9 dB from 28 kHz up.
//! - Per-phase DC gain: phases 0 and 3 = 1.00159, phases 1 and 2 = 0.97302 (-0.24 dB). Phase k
//!   is phase 3-k reversed.
//! - Because the prototype is even-length, the four outputs for input index `n` sit at
//!   `n - 5.875 + k/4` (k = 0..3), i.e. never exactly on an input sample. [TruePeakInterpolator::push]
//!   therefore also includes the aligned sample peak `|x[n - 6]|` (a sample peak is a lower bound
//!   of the true peak; without it a tone peaking exactly on samples, Tech 3341 case 15, would
//!   under-read by ~0.17 dB).
//!
//! Over 4x, BS.1770 Attachment 1 to Annex 2 bounds the under-read of an ideal interpolator to
//! 0.69 dB at fs/2 and 0.55 dB at 0.45 fs; EBU Tech 3341 cases 15-19 (fs/4, fs/6, fs/8) read within
//! +0.2/-0.4 dB (tests/loudness_r128.rs). Computation is f32 (the 12.04 dB pre-attenuation of the
//! Annex is only needed for integer arithmetic).
//!
//! # Realtime
//! Streaming, sample-by-sample, no allocation: a 24-float doubled ring per channel. Non-finite
//! input samples are treated as 0.0 (one NaN cannot latch the estimate).

/// Oversampling factor.
pub const TP_PHASES: usize = 4;
/// FIR taps per phase (48-tap prototype).
pub const TP_TAPS_PER_PHASE: usize = 12;
/// Group delay of the interpolator in input samples: phase `k` of the output for input index `n`
/// estimates the signal at time `n - TP_GROUP_DELAY + k / 4`.
pub const TP_GROUP_DELAY: f64 = 5.875;
/// Integer detector delay: the four outputs for input `n` lie between input samples
/// `n - TP_DETECTOR_DELAY` and `n - TP_DETECTOR_DELAY + 1`.
pub const TP_DETECTOR_DELAY: usize = 6;

/// ITU-R BS.1770-5 Annex 2 polyphase coefficients, `[phase][tap]`; tap `j` multiplies `x[n - j]`.
/// Written exactly as printed in the Recommendation (all are exact in f32).
#[allow(clippy::excessive_precision)]
pub static TP_COEFFS: [[f32; TP_TAPS_PER_PHASE]; TP_PHASES] = [
    [
        0.0017089843750, 0.0109863281250, -0.0196533203125, 0.0332031250000, -0.0594482421875, 0.1373291015625,
        0.9721679687500, -0.1022949218750, 0.0476074218750, -0.0266113281250, 0.0148925781250, -0.0083007812500,
    ],
    [
        -0.0291748046875, 0.0292968750000, -0.0517578125000, 0.0891113281250, -0.1665039062500, 0.4650878906250,
        0.7797851562500, -0.2003173828125, 0.1015625000000, -0.0582275390625, 0.0330810546875, -0.0189208984375,
    ],
    [
        -0.0189208984375, 0.0330810546875, -0.0582275390625, 0.1015625000000, -0.2003173828125, 0.7797851562500,
        0.4650878906250, -0.1665039062500, 0.0891113281250, -0.0517578125000, 0.0292968750000, -0.0291748046875,
    ],
    [
        -0.0083007812500, 0.0148925781250, -0.0266113281250, 0.0476074218750, -0.1022949218750, 0.9721679687500,
        0.1373291015625, -0.0594482421875, 0.0332031250000, -0.0196533203125, 0.0109863281250, 0.0017089843750,
    ],
];

const N: usize = TP_TAPS_PER_PHASE;

/// Strict upper bound on `max_k sum_j |TP_COEFFS[k][j]|` (~2.023), with margin for f32 rounding.
/// Any block whose history + sample peak times this stays below a threshold cannot exceed it.
pub const TP_MAX_GAIN: f32 = 2.03;

/// Transposed [TP_COEFFS] as `[tap][phase]`, so all 4 phases accumulate in parallel (SIMD) while
/// preserving the exact per-phase summation order `tap 0 -> 11`.
const TP_COEFFS_T: [[f32; TP_PHASES]; N] = {
    let mut t = [[0.0f32; TP_PHASES]; N];
    let mut j = 0;
    while j < N {
        let mut k = 0;
        while k < TP_PHASES {
            t[j][k] = TP_COEFFS[k][j];
            k += 1;
        }
        j += 1;
    }
    t
};

/// One channel of the 4x true-peak interpolator.
#[derive(Clone)]
pub struct TruePeakInterpolator {
    /// Doubled ring: `buf[pos + j] == buf[pos + j + N]`-style mirror so that
    /// `buf[pos..pos + N]` is `x[n], x[n-1], ..., x[n-11]` (newest first).
    buf: [f32; 2 * N],
    pos: usize,
}

impl Default for TruePeakInterpolator {
    fn default() -> Self { Self::new() }
}

impl TruePeakInterpolator {
    pub const fn new() -> Self { Self { buf: [0.0; 2 * N], pos: 0 } }

    /// Clear the history (as if preceded by silence).
    pub fn reset(&mut self) { *self = Self::new(); }

    #[inline]
    fn write(&mut self, x: f32) {
        let x = if x.is_finite() { x } else { 0.0 };
        self.pos = if self.pos == 0 { N - 1 } else { self.pos - 1 };
        self.buf[self.pos] = x;
        self.buf[self.pos + N] = x;
    }

    /// Push one input sample; returns the four oversampled values (signed) at times
    /// `n - 5.875 + k/4`.
    #[inline]
    pub fn push4(&mut self, x: f32) -> [f32; TP_PHASES] {
        self.write(x);
        let w = &self.buf[self.pos..self.pos + N];
        let mut out = [0.0f32; TP_PHASES];
        for (c, &x) in TP_COEFFS_T.iter().zip(w) {
            out[0] += c[0] * x;
            out[1] += c[1] * x;
            out[2] += c[2] * x;
            out[3] += c[3] * x;
        }
        out
    }

    /// Peak |sample| among the 11 prior samples still in the FIR window for the next push.
    #[inline]
    pub(crate) fn hist_peak(&self) -> f32 {
        let mut m = 0.0f32;
        for &v in &self.buf[self.pos..self.pos + N - 1] { m = m.max(v.abs()); }
        m
    }

    /// Advance the ring state across `x` without evaluating the FIR (leaves the exact same ring
    /// contents as pushing every sample of `x`).
    #[inline]
    pub(crate) fn skip_slice(&mut self, x: &[f32]) {
        let tail = if x.len() > N { &x[x.len() - N..] } else { x };
        for &v in tail { self.write(v); }
    }

    /// Update `cur_max` across `x`, skipping the 4x FIR on blocks whose peak cannot exceed it.
    pub fn block_max_above(&mut self, x: &[f32], mut cur_max: f32) -> f32 {
        for chunk in x.chunks(480) {
            let mut pk = self.hist_peak();
            for &v in chunk {
                if v.is_finite() { pk = pk.max(v.abs()); }
            }
            if pk == 0.0 || pk * TP_MAX_GAIN <= cur_max {
                self.skip_slice(chunk);
                continue;
            }
            for &v in chunk { cur_max = cur_max.max(self.push(v)); }
        }
        cur_max
    }

    /// Push one input sample; returns the true-peak estimate (linear, >= 0) for the interval
    /// between input samples `n - 6` and `n - 5`: the max of the four |oversampled| values and
    /// the aligned sample peak `|x[n - 6]|`.
    #[inline]
    pub fn push(&mut self, x: f32) -> f32 {
        let o = self.push4(x);
        let s = self.buf[self.pos + TP_DETECTOR_DELAY].abs();
        s.max(o[0].abs()).max(o[1].abs()).max(o[2].abs()).max(o[3].abs())
    }

    /// The input sample pushed `delay` pushes ago (`delay < 12`).
    #[inline]
    pub fn delayed(&self, delay: usize) -> f32 { self.buf[self.pos + delay.min(N - 1)] }
}

/// Stereo pair of interpolators.
#[derive(Clone, Default)]
pub struct StereoTruePeak {
    pub l: TruePeakInterpolator,
    pub r: TruePeakInterpolator,
}

impl StereoTruePeak {
    pub const fn new() -> Self { Self { l: TruePeakInterpolator::new(), r: TruePeakInterpolator::new() } }
    pub fn reset(&mut self) { self.l.reset(); self.r.reset(); }
    /// Per-sample linked estimate: max over both channels (linear).
    #[inline]
    pub fn push(&mut self, l: f32, r: f32) -> f32 { self.l.push(l).max(self.r.push(r)) }
    /// Max linked estimate over a block (slices of unequal length use the shorter one).
    pub fn block_max(&mut self, l: &[f32], r: &[f32]) -> f32 {
        self.block_max_above(l, r, 0.0)
    }
    /// Update `cur_max` across `(l, r)`, skipping the 4x FIR on blocks whose peak cannot exceed it.
    pub fn block_max_above(&mut self, l: &[f32], r: &[f32], mut cur_max: f32) -> f32 {
        let n = l.len().min(r.len());
        cur_max = self.l.block_max_above(&l[..n], cur_max);
        self.r.block_max_above(&r[..n], cur_max)
    }
}

/// Linear true-peak value to dBTP (floor -200 for 0 / non-finite).
#[inline]
pub fn to_dbtp(lin: f32) -> f32 {
    if lin.is_finite() && lin > 1.0e-10 { 20.0 * lin.log10() } else { -200.0 }
}

#[cfg(test)]
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;

    fn proto() -> Vec<f64> {
        let mut h = vec![0.0f64; 48];
        for j in 0..N { for k in 0..TP_PHASES { h[4 * j + k] = TP_COEFFS[k][j] as f64; } }
        h
    }
    fn mag_db(h: &[f64], f: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (m, c) in h.iter().enumerate() {
            let w = 2.0 * std::f64::consts::PI * f / 192_000.0 * m as f64;
            re += c * w.cos();
            im -= c * w.sin();
        }
        20.0 * ((re * re + im * im).sqrt() / 4.0).log10()
    }

    #[test]
    fn tp_coeff_properties() {
        let h = proto();
        for i in 0..48 { assert_eq!(h[i], h[47 - i], "prototype must be symmetric"); }
        let dc: Vec<f64> = TP_COEFFS.iter().map(|p| p.iter().map(|&c| c as f64).sum()).collect();
        assert!((dc[0] - 1.0015869140625).abs() < 1e-12 && dc[0] == dc[3]);
        assert!((dc[1] - 0.9730224609375).abs() < 1e-12 && dc[1] == dc[2]);
        for p in &TP_COEFFS {
            let l1: f64 = p.iter().map(|&c| (c as f64).abs()).sum();
            assert!(l1 < TP_MAX_GAIN as f64 - 0.005, "phase L1 norm {l1} must stay below TP_MAX_GAIN");
        }
        let mut f = 0.0;
        while f <= 20_000.0 { let d = mag_db(&h, f); assert!(d.abs() < 0.12, "ripple {d} at {f}"); f += 50.0; }
        let mut f = 28_000.0;
        while f <= 96_000.0 { assert!(mag_db(&h, f) < -39.8, "stopband at {f}"); f += 50.0; }
    }

    #[test]
    fn tp_impulse_reproduces_phases_and_sample_peak() {
        let mut t = TruePeakInterpolator::new();
        let first = t.push4(1.0);
        for k in 0..TP_PHASES { assert_eq!(first[k], TP_COEFFS[k][0]); }
        for j in 1..N {
            let o = t.push4(0.0);
            for k in 0..TP_PHASES { assert_eq!(o[k], TP_COEFFS[k][j]); }
        }
        let mut t = TruePeakInterpolator::new();
        let mut m = 0.0f32;
        for i in 0..20 { m = m.max(t.push(if i == 0 { 0.5 } else { 0.0 })); }
        assert!(m >= 0.5);
        // NaN is ignored
        let mut t = TruePeakInterpolator::new();
        for _ in 0..20 { assert_eq!(t.push(f32::NAN), 0.0); }
    }

    #[test]
    fn tp_intersample_fs4_45deg() {
        // fs/4 at 45 deg: samples at +-0.707 A, true peak A.
        let mut s = StereoTruePeak::new();
        let a = 0.5f32;
        let mut m = 0.0f32;
        for n in 0..4800 {
            let x = a * (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin();
            m = m.max(s.push(x, x));
        }
        let db = to_dbtp(m) - to_dbtp(a);
        assert!(db > -0.4 && db < 0.2, "{db}");
    }

    #[test]
    fn tp_block_max_above_matches_sample_by_sample() {
        // Mix of silence, quiet stretches, a loud burst, and a peak sitting on a 480-sample boundary.
        let mut x = vec![0.0f32; 480 * 12];
        for i in 480..960 { x[i] = 0.05 * ((i as f32) * 0.2).sin(); }
        for i in 480 * 3 - 5..480 * 3 + 20 { x[i] = 0.8 * ((i as f32) * 1.1).sin(); }
        for i in 480 * 5..480 * 8 { x[i] = 0.1 * ((i as f32) * 0.3).cos(); }
        x[480 * 9 + 1] = f32::NAN;
        for i in 480 * 10 - 3..480 * 10 + 10 { x[i] = 0.92 * ((i as f32) * 1.57).sin(); }

        let mut naive = TruePeakInterpolator::new();
        let mut want = 0.0f32;
        for &v in &x { want = want.max(naive.push(v)); }
        for _ in 0..TP_TAPS_PER_PHASE { want = want.max(naive.push(0.0)); }

        let mut fast = TruePeakInterpolator::new();
        let got = fast.block_max_above(&x, 0.0);
        let got = fast.block_max_above(&[0.0; TP_TAPS_PER_PHASE], got);
        assert_eq!(got.to_bits(), want.to_bits());
    }
}
