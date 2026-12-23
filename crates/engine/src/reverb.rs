//! Reverb: a feedback delay network of 16 lines.
//!
//! ```text
//! in -+--------------------------------------------------------------> x (1 - mix) -+-> out
//!     +-> cuts -> predelay -> 4 all-passes -> [16 delay lines] -> width -> x mix ---+
//!                                              ^          |
//!                                              +- matrix <- damping
//! ```
//!
//! The lines feed each other through an orthogonal (Hadamard) matrix, which loses nothing: all
//! the decay is in one damping filter per line (Jot 1991), set for that line's length. So the
//! decay time is what `decay` says, at every size: the time to fall by 60 dB at low and middle
//! frequencies. At the frequency `damp` it is half that, and shorter still above.
//!
//! `size` is how far apart the walls are: the lines are 0.6 to 1.7 times as long as sound takes to
//! cross it. It sets how dense the reverb is, not how long: a small size with a long decay rings,
//! as a small tiled room does. There are no separate early reflections.
//!
//! The level doesn't depend on the settings either: a steady broadband sound comes back about as
//! loud as it went in (at `mix` 100, undamped), whatever the decay. Left and right come out
//! uncorrelated, also from a mono source; `width` 0 makes the reverb mono.
//!
//! Nothing is modulated or random: the reverb is linear and time-invariant, and the same input
//! always gives the same output. There is no latency. The delay lines are allocated at their longest
//! up front, so `process` never allocates; parameters are read once per block and take effect
//! there, without smoothing (an offline render sets them before it starts).
use std::sync::Arc;

use tapehand_core::AudioEffect;

use crate::dsp::{clean, fmt_high_cut, fmt_hz, fmt_low_cut, fmt_ms, fmt_pct, undenormal, Cuts, SR64};
use crate::params::{ParamBank, ParamSpec, Taper};

/// Parameter indices into [REVERB_PARAMS].
pub mod p {
    pub const DECAY: usize = 0;
    pub const SIZE: usize = 1;
    pub const PREDELAY: usize = 2;
    pub const DAMP: usize = 3;
    pub const LOW_CUT: usize = 4;
    pub const HIGH_CUT: usize = 5;
    pub const WIDTH: usize = 6;
    pub const MIX: usize = 7;
    pub const COUNT: usize = 8;
}

fn fmt_s(v: f32) -> String { format!("{v:.2} s") }
fn fmt_m(v: f32) -> String { format!("{v:.0} m") }

const MAX_PREDELAY_MS: f32 = 250.0;
const MAX_SIZE_M: f32 = 40.0;

pub static REVERB_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "decay", name: "DECAY", min: 0.2, max: 20.0, default: 1.6, taper: Taper::Log, off_at_min: false, format: fmt_s },
    ParamSpec { id: "size", name: "SIZE", min: 3.0, max: MAX_SIZE_M, default: 14.0, taper: Taper::Log, off_at_min: false, format: fmt_m },
    ParamSpec { id: "predelay", name: "PREDELAY", min: 0.0, max: MAX_PREDELAY_MS, default: 15.0, taper: Taper::Linear, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "damp", name: "DAMP", min: 1000.0, max: 20_000.0, default: 6000.0, taper: Taper::Log, off_at_min: false, format: fmt_hz },
    ParamSpec { id: "low_cut", name: "LOW CUT", min: 20.0, max: 1000.0, default: 150.0, taper: Taper::Log, off_at_min: true, format: fmt_low_cut },
    ParamSpec { id: "high_cut", name: "HIGH CUT", min: 1000.0, max: 20_000.0, default: 20_000.0, taper: Taper::Log, off_at_min: false, format: fmt_high_cut },
    ParamSpec { id: "width", name: "WIDTH", min: 0.0, max: 100.0, default: 100.0, taper: Taper::Linear, off_at_min: false, format: fmt_pct },
    ParamSpec { id: "mix", name: "MIX", min: 0.0, max: 100.0, default: 25.0, taper: Taper::Linear, off_at_min: true, format: fmt_pct },
];

/// Seconds until the reverb of a sound has died away (60 dB down).
pub fn ring_s(params: &ParamBank) -> f64 {
    if params.get(p::MIX) == 0.0 { 0.0 } else { params.get(p::PREDELAY) as f64 / 1000.0 + params.get(p::DECAY) as f64 }
}

const LINES: usize = 16;
const SOUND_M_S: f64 = 343.0;
/// The shortest and longest line, relative to the time sound takes to cross `size`.
const SPREAD: [f64; 2] = [0.6, 1.7];
/// All-pass lengths (samples; Dattorro's, a little apart left and right) and coefficients: they
/// smear a click over some 50 ms, so the first echoes don't stand out.
const DIFFUSERS: [[usize; 4]; 2] = [[229, 173, 613, 449], [239, 181, 599, 457]];
const DIFFUSION: [f32; 4] = [0.6, 0.6, 0.5, 0.5];

/// The sign of line `i` in a pattern. The patterns are bent functions: the matrix spreads each of
/// them evenly over all lines. Left and right are orthogonal, going in and coming out.
const fn sign(pattern: usize, i: usize) -> f32 {
    let (a, b, c, d) = (i & 1, i >> 1 & 1, i >> 2 & 1, i >> 3 & 1);
    let odd = match pattern {
        0 => (a & b) ^ (c & d),
        1 => (a & b) ^ (c & d) ^ a,
        2 => (a & c) ^ (b & d),
        _ => (a & c) ^ (b & d) ^ d,
    };
    if odd == 1 { -1.0 } else { 1.0 }
}
const fn signs(pattern: usize) -> [f32; LINES] {
    let mut out = [0.0; LINES];
    let mut i = 0;
    while i < LINES {
        out[i] = sign(pattern, i);
        i += 1;
    }
    out
}
const IN: [[f32; LINES]; 2] = [signs(0), signs(1)];
const OUT: [[f32; LINES]; 2] = [signs(2), signs(3)];

fn next_prime(n: usize) -> usize { (n.max(2)..).find(|&k| (2..).take_while(|d| d * d <= k).all(|d| k % d != 0)).expect("there is always another prime") }

/// Line `i`'s length in samples: a prime, so the lines' echoes hardly ever coincide.
fn line_len(size_m: f64, i: usize) -> usize {
    let r = SPREAD[0] * (SPREAD[1] / SPREAD[0]).powf(i as f64 / (LINES - 1) as f64);
    next_prime((size_m / SOUND_M_S * SR64 * r).round() as usize)
}

/// A delay of `len` samples in a buffer allocated at its longest.
struct Line {
    buf: Box<[f32]>,
    len: usize,
    at: usize,
}
impl Line {
    fn new(max: usize) -> Self { Self::with_len(max, max) }
    fn with_len(max: usize, len: usize) -> Self {
        let cap = max.max(1);
        Self { buf: vec![0.0; cap].into_boxed_slice(), len: len.clamp(1, cap), at: 0 }
    }
    fn set_len(&mut self, len: usize) {
        let len = len.clamp(1, self.buf.len());
        if len != self.len {
            // the old contents belong to another length
            self.buf.fill(0.0);
            (self.len, self.at) = (len, 0);
        }
    }
    /// The sample from `len` samples ago; [Line::write] then replaces it.
    #[inline]
    fn read(&self) -> f32 { self.buf[self.at] }
    #[inline]
    fn write(&mut self, x: f32) {
        self.buf[self.at] = undenormal(x);
        self.at += 1;
        if self.at == self.len { self.at = 0; }
    }
    /// Read `dst.len()` contiguous delay samples starting at `self.at` (requires `dst.len() <= self.len`).
    #[inline]
    fn read_chunk(&self, dst: &mut [f32]) {
        let k = dst.len();
        let first = k.min(self.len - self.at);
        dst[..first].copy_from_slice(&self.buf[self.at..self.at + first]);
        if first < k { dst[first..].copy_from_slice(&self.buf[..k - first]); }
    }
    /// Write `src.len()` undenormalized samples starting at `self.at` and advance `self.at`.
    #[inline]
    fn write_chunk(&mut self, src: &[f32]) {
        let k = src.len();
        let first = k.min(self.len - self.at);
        for (dst, &x) in self.buf[self.at..self.at + first].iter_mut().zip(&src[..first]) { *dst = undenormal(x); }
        if first < k {
            for (dst, &x) in self.buf[..k - first].iter_mut().zip(&src[first..]) { *dst = undenormal(x); }
        }
        self.at += k;
        if self.at >= self.len { self.at -= self.len; }
    }
    /// All-pass diffuser over a chunk of `<= self.len` samples without per-sample wrap checks.
    #[inline]
    fn diffuse_chunk(&mut self, buf: &mut [f32], c: f32) {
        let k = buf.len();
        let first = k.min(self.len - self.at);
        for (slot, y) in self.buf[self.at..self.at + first].iter_mut().zip(&mut buf[..first]) {
            let d = *slot;
            let w = *y + c * d;
            *slot = undenormal(w);
            *y = d - c * w;
        }
        if first < k {
            for (slot, y) in self.buf[..k - first].iter_mut().zip(&mut buf[first..]) {
                let d = *slot;
                let w = *y + c * d;
                *slot = undenormal(w);
                *y = d - c * w;
            }
        }
        self.at += k;
        if self.at >= self.len { self.at -= self.len; }
    }
}

pub struct Reverb {
    params: Arc<ParamBank>,
    last_gen: u32,
    cuts: Cuts,
    /// 0: no predelay.
    predelay: usize,
    pre: [Line; 2],
    diffusers: [[Line; 4]; 2],
    lines: [Line; LINES],
    /// One-pole low-pass per line, y += b (g x - y): its gain at low frequencies and at `damp` give the
    /// two decay times.
    g: [f32; LINES],
    b: [f32; LINES],
    damp: [f32; LINES],
    /// Input gain: makes up for the energy a longer decay stores.
    input: f32,
    /// The part of each side's own reverb, and of the other's (`width`).
    own: f32,
    other: f32,
    mix: f32,
}

impl Reverb {
    pub fn new(params: Arc<ParamBank>) -> Self {
        let max_pre = (MAX_PREDELAY_MS as f64 / 1000.0 * SR64).round() as usize;
        let init_pre = (params.get(p::PREDELAY) as f64 / 1000.0 * SR64).round() as usize;
        let init_size = params.get(p::SIZE) as f64;
        // Start lengths at their initial parameter values so `update()` doesn't zero ~476 KB twice.
        let pre = || Line::with_len(max_pre, init_pre);
        let mut s = Self {
            params,
            last_gen: 0,
            cuts: Cuts::default(),
            predelay: init_pre,
            pre: [pre(), pre()],
            diffusers: DIFFUSERS.map(|side| side.map(Line::new)),
            lines: std::array::from_fn(|i| Line::with_len(line_len(MAX_SIZE_M as f64, i), line_len(init_size, i))),
            g: [0.0; LINES],
            b: [1.0; LINES],
            damp: [0.0; LINES],
            input: 0.0,
            own: 1.0,
            other: 0.0,
            mix: 0.0,
        };
        s.update();
        s
    }

    fn update(&mut self) {
        let gen = self.params.generation();
        if gen == self.last_gen { return; }
        self.last_gen = gen;
        let v = |i: usize| self.params.get(i);
        self.cuts.set(v(p::LOW_CUT), v(p::HIGH_CUT));
        self.predelay = (v(p::PREDELAY) as f64 / 1000.0 * SR64).round() as usize;
        for l in &mut self.pre { l.set_len(self.predelay); }
        let (decay, size) = (v(p::DECAY) as f64, v(p::SIZE) as f64);
        let cos = (2.0 * std::f64::consts::PI * v(p::DAMP) as f64 / SR64).cos();
        let mut kept = 0.0; // energy a pass through a line leaves, averaged over the lines
        for i in 0..LINES {
            let n = line_len(size, i);
            self.lines[i].set_len(n);
            // -60 dB after `decay` seconds, passing this line every n samples
            let g = 10f64.powf(-3.0 * n as f64 / (decay * SR64));
            // The decay is half as long at `damp` when a pass loses twice as many dB there: g more.
            // |H(w)| = b / sqrt(1 - 2 (1 - b) cos w + (1 - b)^2) = g, solved for 1 - b.
            let g2 = g * g;
            let k = (1.0 - g2 * cos) / (1.0 - g2);
            self.b[i] = (1.0 - (k - (k * k - 1.0).max(0.0).sqrt())) as f32;
            self.g[i] = g as f32;
            kept += g2 / LINES as f64;
        }
        // A side's energy in, summed over all passes, comes out half on each side.
        self.input = ((1.0 - kept) / (2.0 * LINES as f64)).sqrt() as f32;
        let w = v(p::WIDTH) / 100.0;
        // mono keeps the level: the two sides are uncorrelated
        let norm = ((1.0 + w * w) / 2.0).sqrt();
        (self.own, self.other) = ((1.0 + w) / 2.0 / norm, (1.0 - w) / 2.0 / norm);
        self.mix = v(p::MIX) / 100.0;
    }
}

/// The 16 x 16 Hadamard matrix, scaled to lose nothing.
#[inline]
fn hadamard(x: &mut [f32; LINES]) {
    let mut h = 1;
    while h < LINES {
        for i in (0..LINES).step_by(2 * h) {
            for j in i..i + h {
                let (a, b) = (x[j], x[j + h]);
                (x[j], x[j + h]) = (a + b, a - b);
            }
        }
        h *= 2;
    }
    for v in x.iter_mut() { *v *= 0.25; }
}

impl AudioEffect for Reverb {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        // Every diffuser (>= 173) and FDN line (>= 257) is longer than CHUNK, so a chunk has zero
        // intra-chunk wrap overlap and runs over contiguous slices without per-sample bounds checks.
        const CHUNK: usize = 128;
        self.update();
        let n = left.len().min(right.len());
        let (dry, mix, own, other, input_g) = (1.0 - self.mix, self.mix, self.own, self.other, self.input);
        let (g, b) = (self.g, self.b);
        let mut damp = self.damp;
        let mut cut_buf = [0.0f64; CHUNK];
        let mut x_in = [[0.0f32; CHUNK]; 2];
        let mut clean_in = [[0.0f32; CHUNK]; 2];
        let mut d_lines = [[0.0f32; CHUNK]; LINES];
        let mut w_lines = [[0.0f32; CHUNK]; LINES];

        let mut off = 0;
        while off < n {
            let k = (n - off).min(CHUNK);
            let (sl, sr) = (&mut left[off..off + k], &mut right[off..off + k]);
            for ch in 0..2 {
                let src = if ch == 0 { &*sl } else { &*sr };
                for i in 0..k {
                    let c = clean(src[i]);
                    clean_in[ch][i] = c;
                    cut_buf[i] = c as f64;
                }
                self.cuts.run_slice(ch, &mut cut_buf[..k]);
                let x = &mut x_in[ch][..k];
                for i in 0..k { x[i] = cut_buf[i] as f32; }
                if self.predelay > 0 {
                    let pre = &mut self.pre[ch];
                    for y in x.iter_mut() {
                        let d = pre.read();
                        pre.write(*y);
                        *y = d;
                    }
                }
                for (line, c) in self.diffusers[ch].iter_mut().zip(DIFFUSION) {
                    line.diffuse_chunk(x, c);
                }
                for y in x.iter_mut() { *y *= input_g; }
            }

            for i in 0..LINES { self.lines[i].read_chunk(&mut d_lines[i][..k]); }
            for t in 0..k {
                let mut out0 = 0.0f32;
                let mut out1 = 0.0f32;
                let mut s = [0.0f32; LINES];
                for i in 0..LINES {
                    let d = d_lines[i][t];
                    out0 += OUT[0][i] * d;
                    out1 += OUT[1][i] * d;
                    let v = undenormal(damp[i] + b[i] * (g[i] * d - damp[i]));
                    damp[i] = v;
                    s[i] = v;
                }
                hadamard(&mut s);
                let (x0, x1) = (x_in[0][t], x_in[1][t]);
                for i in 0..LINES { w_lines[i][t] = s[i] + IN[0][i] * x0 + IN[1][i] * x1; }
                sl[t] = clean_in[0][t] * dry + (out0 * own + out1 * other) * mix;
                sr[t] = clean_in[1][t] * dry + (out1 * own + out0 * other) * mix;
            }
            for i in 0..LINES { self.lines[i].write_chunk(&w_lines[i][..k]); }
            off += k;
        }
        self.damp = damp;
        self.cuts.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testing::*;
    use crate::dsp::{Bq, Coefs};

    fn reverb(set: &[(usize, f32)]) -> Reverb {
        let b = ParamBank::new(&REVERB_PARAMS);
        b.set(p::MIX, 100.0);
        for (i, v) in set { b.set(*i, *v); }
        Reverb::new(b)
    }

    /// Seconds to fall by 60 dB around `f`, from the slope of the backward-integrated impulse
    /// response between -5 and -35 dB (ISO 3382's T30): the mean of nine narrow bands, because the
    /// few modes in one of them beat.
    fn t60(set: &[(usize, f32)], f: f64, seconds: f64) -> f64 {
        let mut x = vec![0.0f32; (seconds * SR64) as usize];
        x[0] = 1.0;
        let y = run(&mut reverb(set), &x, &x, &[480]).0;
        let band = |f: f64| {
            let (hp, lp, mut a, mut b) = (Coefs::hp2(f, 12.0), Coefs::lp2(f, 12.0), Bq::default(), Bq::default());
            let y: Vec<f64> = y.iter().map(|v| b.run(&lp, a.run(&hp, *v as f64))).collect();
            let mut sum = 0.0;
            let mut left: Vec<f64> = y.iter().rev().map(|v| { sum += v * v; sum }).collect();
            left.reverse();
            let at = |d: f64| left.iter().position(|e| 10.0 * (e / left[0]).log10() < d).expect("long enough") as f64 / SR64;
            2.0 * (at(-35.0) - at(-5.0))
        };
        (0..9).map(|i| band(f * 1.02f64.powi(i - 4))).sum::<f64>() / 9.0
    }

    #[test]
    fn the_decay_time_is_what_it_says_at_every_size() {
        let open = [(p::DAMP, 20_000.0), (p::LOW_CUT, 20.0)];
        for (decay, size) in [(0.3, 5.0), (0.8, 5.0), (1.6, 14.0), (1.6, 40.0), (4.0, 14.0)] {
            let mut set = open.to_vec();
            set.extend([(p::DECAY, decay), (p::SIZE, size)]);
            let got = t60(&set, 500.0, decay as f64 * 1.6 + 0.3);
            assert!((got / decay as f64 - 1.0).abs() < 0.08, "decay {decay} s, size {size} m: {got} s");
        }
        // half as long at the damping frequency, and hardly shorter well below it
        let set = [(p::DECAY, 2.0), (p::DAMP, 4000.0), (p::LOW_CUT, 20.0)];
        let (low, high) = (t60(&set, 250.0, 3.5), t60(&set, 4000.0, 3.5));
        assert!((low / 2.0 - 1.0).abs() < 0.08 && (high / 1.0 - 1.0).abs() < 0.08, "{low} and {high} s");
    }

    #[test]
    fn the_level_does_not_depend_on_the_settings() {
        for mono in [true, false] {
            for (decay, size) in [(0.4, 4.0), (1.6, 14.0), (5.0, 40.0)] {
                let n = ((3.0 + 2.0 * decay as f64) * SR64) as usize;
                let l = noise(5, 0.3, n);
                let r = if mono { l.clone() } else { noise(6, 0.3, n) };
                let (a, b) = run(&mut reverb(&[(p::DECAY, decay), (p::SIZE, size), (p::DAMP, 20_000.0), (p::LOW_CUT, 20.0)]), &l, &r, &[480]);
                let t = n - 48_000 * 2;
                for y in [&a, &b] {
                    let d = db(power(&y[t..]) / power(&l[t..]));
                    assert!(d.abs() < 2.0, "decay {decay} s, size {size} m, mono {mono}: {d} dB");
                }
                let c = a[t..].iter().zip(&b[t..]).map(|(x, y)| (x * y) as f64).sum::<f64>() / (n - t) as f64 / (power(&a[t..]) * power(&b[t..])).sqrt();
                assert!(c.abs() < 0.15, "left and right correlate by {c}");
            }
        }
        let x = noise(5, 0.3, 48_000);
        let (a, b) = run(&mut reverb(&[(p::WIDTH, 0.0)]), &x, &x, &[480]);
        assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-6), "width 0 is mono");
        let wide = run(&mut reverb(&[]), &x, &x, &[480]).0;
        assert!(db(power(&a[24_000..]) / power(&wide[24_000..])).abs() < 1.5, "and as loud");
    }

    #[test]
    fn it_starts_after_the_predelay_and_fills_in_quickly() {
        let mut x = vec![0.0f32; 48_000];
        x[0] = 1.0;
        let first = |ms: f32| run(&mut reverb(&[(p::PREDELAY, ms)]), &x, &x, &[480]).0.iter().position(|v| v.abs() > 1e-6).unwrap();
        // the shortest line of the default size
        let line = line_len(14.0, 0);
        assert!((first(0.0) as i64 - line as i64).abs() <= 1 && first(100.0) - first(0.0) == 4800, "{} and {}", first(0.0), first(100.0));
        // echo density: from 100 ms on, as in noise, about a third of the samples stand out of the 20 ms around them
        let y = run(&mut reverb(&[(p::DAMP, 20_000.0)]), &x, &x, &[480]).0;
        for t in [4800, 9600, 19_200] {
            let w = &y[t - 480..t + 480];
            let rms = power(w).sqrt();
            let out = w.iter().filter(|v| v.abs() as f64 > rms).count() as f64 / w.len() as f64;
            assert!((0.25..0.40).contains(&out), "{} ms: {out}", t / 48);
        }
        // dry / wet
        let y = run(&mut reverb(&[(p::MIX, 40.0)]), &x, &x, &[480]).0;
        assert!((y[0] - 0.6).abs() < 1e-6);
        let z = noise(1, 0.5, 4800);
        assert!(run(&mut reverb(&[(p::MIX, 0.0)]), &z, &z, &[480]).0 == z, "mix 0 changes nothing");
    }

    #[test]
    fn it_is_stable_and_ends_in_silence() {
        assert_split_invariant(|| Box::new(reverb(&[(p::PREDELAY, 3.0)])));
        let mut x = noise(2, 1.0, 96_000);
        (x[100], x[200]) = (f32::NAN, f32::INFINITY);
        for size in [3.0, 40.0] {
            let set = [(p::DECAY, 20.0), (p::SIZE, size), (p::DAMP, 20_000.0), (p::LOW_CUT, 20.0)];
            let y = run(&mut reverb(&set), &x, &x, &[480]).0;
            assert!(y.iter().all(|v| v.abs() < 100.0));
        }
        let mut fx = reverb(&[(p::DECAY, 0.2), (p::SIZE, 3.0)]);
        run(&mut fx, &x, &x, &[480]);
        let quiet = vec![0.0; 96_000];
        let tail = run(&mut fx, &quiet, &quiet, &[480]).0;
        assert!(tail[90_000..].iter().all(|v| *v == 0.0), "the tail ends in digital silence, not in denormals");
    }
}
