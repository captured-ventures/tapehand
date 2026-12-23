//! TruePeakLimiter: ceiling holds (independent 16x reference oversampler) on hard signals pushed
//! +12 dB over the ceiling, latency() equals the measured delay, bit-exact delay without gain
//! reduction (also after a GR episode has fully released).
//!
//! Test signals are band-limited to 20 kHz (as real 48 kHz programme is, by its anti-alias
//! filters): a "true peak" of content between 20 and 24 kHz depends on the reconstruction filter
//! and BS.1770's own interpolator is -1.8 dB at 22 kHz. fs/4 (12 kHz) needs no band-limiting.
#![allow(clippy::needless_range_loop)]
mod loudness_common;

use loudness_common::*;
use tapehand_engine::loudness::{TruePeakLimiter, LIM_LATENCY};

fn run(lim: &mut TruePeakLimiter, l: &[f32], r: &[f32], block: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut a, mut b) = (l.to_vec(), r.to_vec());
    blocks(&mut a, &mut b, block, |x, y| lim.process(x, y));
    (a, b)
}

#[test]
fn loudness_limiter_latency_matches_measured_delay() {
    let mut lim = TruePeakLimiter::new();
    assert_eq!(lim.latency(), LIM_LATENCY);
    assert_eq!(LIM_LATENCY, 96);
    let mut x = vec![0.0f32; 4800];
    x[1000] = 0.25;
    let (o, _) = run(&mut lim, &x, &x, 480);
    let pos = o.iter().position(|&v| v != 0.0).unwrap();
    assert_eq!(pos, 1000 + lim.latency());
    // and by cross-correlation on noise (odd block size)
    let mut lim = TruePeakLimiter::new();
    let mut rng = Lcg(3);
    let x: Vec<f32> = (0..9000).map(|_| (0.2 * rng.next_f64()) as f32).collect();
    let (o, _) = run(&mut lim, &x, &x, 333);
    let best = (0..200)
        .max_by(|&a, &b| {
            let c = |d: usize| (0..8000).map(|i| x[i] as f64 * o[i + d] as f64).sum::<f64>();
            c(a).partial_cmp(&c(b)).unwrap()
        })
        .unwrap();
    assert_eq!(best, lim.latency());
}

#[test]
fn loudness_limiter_bit_exact_delay_without_gr() {
    let mut lim = TruePeakLimiter::new();
    let mut rng = Lcg(11);
    // peaks < 0.3 (well under -1.25 dBTP): no gain reduction ever
    let l: Vec<f32> = (0..48_000).map(|_| (0.3 * rng.next_f64()) as f32).collect();
    let r: Vec<f32> = (0..48_000).map(|_| (0.3 * rng.next_f64()) as f32).collect();
    let (ol, or) = run(&mut lim, &l, &r, 480);
    let d = lim.latency();
    assert!(ol[..d].iter().chain(&or[..d]).all(|v| v.to_bits() == 0));
    for i in 0..l.len() - d {
        assert_eq!(ol[i + d].to_bits(), l[i].to_bits(), "L sample {i}");
        assert_eq!(or[i + d].to_bits(), r[i].to_bits(), "R sample {i}");
    }
    assert_eq!(lim.last_gr_db(), 0.0);
}

#[test]
fn loudness_limiter_bit_exact_again_after_release() {
    for (rel_ms, auto, tail_s) in [(20.0, false, 2.0), (500.0, false, 12.0), (100.0, true, 12.0)] {
        let mut lim = TruePeakLimiter::new();
        lim.set_release(rel_ms, auto);
        let mut rng = Lcg(5);
        let n = ((1.0 + 0.5 + tail_s) * FS) as usize;
        let l: Vec<f32> = (0..n)
            .map(|i| {
                let a = if (48_000..72_000).contains(&i) { 3.0 } else { 0.2 };
                (a * rng.next_f64()) as f32
            })
            .collect();
        let (ol, _) = run(&mut lim, &l, &l, 480);
        let d = lim.latency();
        // last 1.5 s: back to the bit-exact delayed input
        let start = n - 72_000;
        for i in start..n - d {
            assert_eq!(ol[i + d].to_bits(), l[i].to_bits(), "release {rel_ms} ms auto={auto}: sample {i} not bit-exact");
        }
        assert_eq!(lim.last_gr_db(), 0.0);
    }
}

#[test]
fn loudness_limiter_ceiling_clamped() {
    let mut lim = TruePeakLimiter::new();
    lim.set_ceiling_dbtp(0.0);
    assert_eq!(lim.ceiling_dbtp(), -1.0);
    lim.set_ceiling_dbtp(-12.0);
    assert_eq!(lim.ceiling_dbtp(), -6.0);
    lim.set_ceiling_dbtp(f32::NAN);
    assert_eq!(lim.ceiling_dbtp(), -1.0);
}

/// 10 ms fades and 300 samples of trailing silence: the output must not end mid-signal (a
/// truncated buffer "rings" in the reference reconstruction; a live stream has no such edge).
fn prep(x: Vec<f32>) -> Vec<f32> {
    let mut x = x;
    taper(&mut x, 10.0);
    x.extend(std::iter::repeat_n(0.0, 300));
    x
}

fn scale_to(l: &mut [f32], r: &mut [f32], tp_db: f64) {
    let tp = ref_true_peak(l).max(ref_true_peak(r));
    let g = (lin(tp_db) / tp) as f32;
    for v in l.iter_mut().chain(r.iter_mut()) { *v *= g; }
}

fn bl_square(f: f64, n: usize, phase: f64) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let t = i as f64 / FS;
            let mut v = 0.0;
            let mut k = 1.0;
            while k * f < 20_000.0 {
                v += (2.0 * std::f64::consts::PI * k * f * t + phase * k).sin() / k;
                k += 2.0;
            }
            v as f32
        })
        .collect()
}

/// Band-limited (20 kHz) impulses at fractional positions, every 50 ms, random polarity.
fn bl_impulses(n: usize, seed: u64) -> Vec<f32> {
    let mut rng = Lcg(seed);
    let mut x = vec![0.0f32; n];
    let c = 2.0 * 20_000.0 / FS;
    let mut t0 = 1000.0;
    while t0 + 200.0 < n as f64 {
        let frac = (rng.next_f64() + 1.0) / 2.0;
        let pos = t0 + frac;
        let pol = if rng.next_f64() > 0.0 { 1.0 } else { -1.0 };
        for i in (pos as usize - 64)..(pos as usize + 64) {
            let t = i as f64 - pos;
            let w = { let u = t / 65.0; (1.0 - u * u).max(0.0) };
            let s = if t.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * c * t).sin() / (std::f64::consts::PI * c * t) };
            x[i] += (pol * c * s * w) as f32;
        }
        t0 += 2400.0 + 300.0 * rng.next_f64();
    }
    x
}

fn bl_noise_bursts(n: usize, seed: u64) -> Vec<f32> {
    let mut rng = Lcg(seed);
    let raw: Vec<f32> = (0..n)
        .map(|i| {
            let on = (i / 2400) % 4 == 0; // 50 ms on, 150 ms off
            if on { rng.next_f64() as f32 } else { 0.0 }
        })
        .collect();
    lowpass(&raw, 20_000.0, 48)
}

#[test]
fn loudness_limiter_true_peak_ceiling_hard_signals() {
    let n = 14_400; // 300 ms
    let mut signals: Vec<(&str, Vec<f32>, Vec<f32>)> = vec![
        ("fs/4 @ 45deg", sine(12_000.0, 1.0, 45.0, n), sine(12_000.0, 1.0, 45.0, n)),
        ("square 1 kHz", bl_square(1000.0, n, 0.0), bl_square(1000.0, n, 0.3)),
        ("square 3.7 kHz", bl_square(3700.0, n, 0.1), bl_square(3700.0, n, 1.1)),
        ("impulses", bl_impulses(n, 1), bl_impulses(n, 2)),
        ("noise bursts", bl_noise_bursts(n, 9), bl_noise_bursts(n, 10)),
    ];
    for s in signals.iter_mut() {
        s.1 = prep(std::mem::take(&mut s.1));
        s.2 = prep(std::mem::take(&mut s.2));
    }
    let mut worst = f64::NEG_INFINITY;
    for &ceiling in &[-1.0f32, -6.0] {
        for (name, l, r) in signals.iter_mut() {
            scale_to(l, r, ceiling as f64 + 12.0);
            for &(rel, auto) in &[(20.0f32, false), (100.0, true)] {
                let mut lim = TruePeakLimiter::new();
                lim.set_ceiling_dbtp(ceiling);
                lim.set_release(rel, auto);
                let (ol, or) = run(&mut lim, l, r, 480);
                let tp = db(ref_true_peak(&ol).max(ref_true_peak(&or)));
                let over = tp - ceiling as f64;
                eprintln!("ceiling {ceiling:5.1}  {name:15} rel {rel:3} auto {auto:5}: out TP {tp:7.3} dBTP ({over:+.3} dB)");
                worst = worst.max(over);
                assert!(over <= 0.1, "{name}: output true peak {tp:.3} dBTP exceeds ceiling {ceiling} + 0.1 dB");
            }
        }
    }
    eprintln!("worst overshoot vs ceiling: {worst:+.3} dB");
}

#[test]
fn loudness_limiter_non_finite_input_is_contained() {
    let mut lim = TruePeakLimiter::new();
    let mut x = vec![0.1f32; 4800];
    x[100] = f32::NAN;
    x[200] = f32::INFINITY;
    x[300] = f32::NEG_INFINITY;
    let (o, _) = run(&mut lim, &x, &x, 480);
    assert!(o.iter().all(|v| v.is_finite()));
    assert_eq!(o[100 + LIM_LATENCY], 0.0);
    assert_eq!(o[4000].to_bits(), 0.1f32.to_bits(), "no gain reduction latched");
}
