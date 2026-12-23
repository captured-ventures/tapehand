//! Shared helpers for the loudness integration tests (signal synthesis, an independent 16x
//! reference true-peak oversampler, a band-limiting FIR, a tiny WAV reader).
#![allow(dead_code, clippy::needless_range_loop)]

use std::f64::consts::PI;

pub const FS: f64 = 48_000.0;
pub const BLOCK: usize = 480;

pub fn db(x: f64) -> f64 { 20.0 * x.log10() }
pub fn lin(db: f64) -> f64 { 10f64.powf(db / 20.0) }

/// Deterministic LCG in [-1, 1).
pub struct Lcg(pub u64);
impl Lcg {
    pub fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// Mono sine, amplitude `amp` (peak, linear), phase in degrees, `n` samples.
pub fn sine(freq: f64, amp: f64, phase_deg: f64, n: usize) -> Vec<f32> {
    let ph = phase_deg.to_radians();
    (0..n).map(|i| (amp * (2.0 * PI * freq * i as f64 / FS + ph).sin()) as f32).collect()
}

/// 1 kHz tone segments (dBFS peak, seconds); a level <= -200 means silence. Phase continuous.
pub fn tone_segments(freq: f64, segs: &[(f64, f64)]) -> Vec<f32> {
    let mut out = Vec::new();
    let mut i = 0usize;
    for &(level, secs) in segs {
        let n = (secs * FS).round() as usize;
        let a = if level <= -200.0 { 0.0 } else { lin(level) };
        for _ in 0..n {
            out.push((a * (2.0 * PI * freq * i as f64 / FS).sin()) as f32);
            i += 1;
        }
    }
    out
}

/// Linear fade-in / fade-out of `ms` milliseconds.
pub fn taper(x: &mut [f32], ms: f64) {
    let n = ((ms * 0.001 * FS) as usize).min(x.len() / 2);
    let len = x.len();
    for i in 0..n {
        let g = i as f32 / n as f32;
        x[i] *= g;
        x[len - 1 - i] *= g;
    }
}

/// Process a stereo pair through `f` in blocks of `block` frames.
pub fn blocks<F: FnMut(&mut [f32], &mut [f32])>(l: &mut [f32], r: &mut [f32], block: usize, mut f: F) {
    let n = l.len().min(r.len());
    let mut i = 0;
    while i < n {
        let e = (i + block).min(n);
        f(&mut l[i..e], &mut r[i..e]);
        i = e;
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut s = 1.0;
    let mut t = 1.0;
    for k in 1..50 {
        t *= (x / 2.0) / k as f64;
        s += t * t;
    }
    s
}

fn kaiser(x: f64, beta: f64) -> f64 {
    // x in [-1, 1]
    if x.abs() > 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - x * x).sqrt()) / bessel_i0(beta) }
}

fn sinc(x: f64) -> f64 { if x.abs() < 1e-12 { 1.0 } else { (PI * x).sin() / (PI * x) } }

/// Zero-phase windowed-sinc low-pass (cutoff `fc` Hz, 2*half+1 taps, Kaiser beta 10).
pub fn lowpass(x: &[f32], fc: f64, half: usize) -> Vec<f32> {
    let c = fc / FS * 2.0; // normalised to Nyquist
    let taps: Vec<f64> = (0..=2 * half)
        .map(|k| {
            let t = k as f64 - half as f64;
            c * sinc(c * t) * kaiser(t / (half as f64 + 1.0), 10.0)
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    let n = x.len();
    (0..n)
        .map(|i| {
            let mut acc = 0.0;
            for (k, h) in taps.iter().enumerate() {
                let j = i as isize + k as isize - half as isize;
                if j >= 0 && (j as usize) < n { acc += h * x[j as usize] as f64; }
            }
            (acc / sum) as f32
        })
        .collect()
}

/// INDEPENDENT reference true peak: 16x band-limited (Kaiser-windowed sinc, +-64 input samples,
/// cutoff at fs/2, beta 12) interpolation in f64, evaluated wherever the neighbourhood's sample
/// peak is within 6 dB of the global sample peak (a true peak can't hide elsewhere for the
/// band-limited test signals used here). Returns the linear true peak.
pub fn ref_true_peak(x: &[f32]) -> f64 {
    const OS: usize = 16;
    const HALF: isize = 64;
    let smax = x.iter().fold(0.0f64, |m, v| m.max(v.abs() as f64));
    if smax == 0.0 { return 0.0; }
    let thr = smax * 0.5;
    let n = x.len() as isize;
    // per-phase kernels
    let kern: Vec<Vec<f64>> = (0..OS)
        .map(|k| {
            let frac = k as f64 / OS as f64;
            (-HALF + 1..=HALF).map(|m| { let t = frac - m as f64; sinc(t) * kaiser(t / (HALF as f64 + 1.0), 12.0) }).collect()
        })
        .collect();
    let mut best = smax;
    for i in 0..n {
        let near = (i - 2..=i + 3).any(|j| j >= 0 && j < n && (x[j as usize] as f64).abs() >= thr);
        if !near { continue; }
        for k in 1..OS {
            let mut acc = 0.0;
            for (idx, m) in (-HALF + 1..=HALF).enumerate() {
                let j = i + m;
                if j >= 0 && j < n { acc += kern[k][idx] * x[j as usize] as f64; }
            }
            best = best.max(acc.abs());
        }
    }
    best
}

/// Minimal RIFF/WAVE reader: PCM 16/24/32-bit or IEEE float 32, any channel count.
/// Returns (channels, sample_rate, planar samples).
pub fn read_wav(path: &std::path::Path) -> Option<(usize, u32, Vec<Vec<f32>>)> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" { return None; }
    let (mut fmt, mut data) = (None, None);
    let mut p = 12;
    while p + 8 <= b.len() {
        let id = &b[p..p + 4];
        let sz = u32::from_le_bytes([b[p + 4], b[p + 5], b[p + 6], b[p + 7]]) as usize;
        let body = &b[p + 8..(p + 8 + sz).min(b.len())];
        if id == b"fmt " { fmt = Some(body); }
        if id == b"data" { data = Some(body); }
        p += 8 + sz + (sz & 1);
    }
    let fmt = fmt?;
    let data = data?;
    let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let ch = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
    let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]) as usize;
    if tag == 0xFFFE && fmt.len() >= 26 { tag = u16::from_le_bytes([fmt[24], fmt[25]]); }
    let bps = bits / 8;
    let frames = data.len() / (bps * ch);
    let mut out = vec![Vec::with_capacity(frames); ch];
    for f in 0..frames {
        for c in 0..ch {
            let o = (f * ch + c) * bps;
            let s = &data[o..o + bps];
            let v = match (tag, bits) {
                (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                (1, 24) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0,
                (1, 32) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0,
                (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                _ => return None,
            };
            out[c].push(v);
        }
    }
    Some((ch, rate, out))
}
