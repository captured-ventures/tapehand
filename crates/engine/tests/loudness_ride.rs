//! AutoRide: converges to the target within +-1 LU, respects the rate limit and the boost / cut
//! clamps, holds inside the dead band, freezes on silence and on quiet passages.
mod loudness_common;

use loudness_common::*;
use tapehand_engine::loudness::{AutoRide, LoudnessMeter};

/// Stereo pinkish noise scaled to the given short-term loudness (measured by LoudnessMeter).
fn noise_at(lufs: f64, secs: f64, seed: u64) -> (Vec<f32>, Vec<f32>) {
    let n = (secs * FS) as usize;
    let mut rng = Lcg(seed);
    let (mut a, mut b) = (0.0f64, 0.0f64);
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for _ in 0..n {
        a += (rng.next_f64() - a) * 0.2;
        b += (rng.next_f64() - b) * 0.2;
        l.push(a as f32);
        r.push(b as f32);
    }
    let mut m = LoudnessMeter::new(None);
    for (cl, cr) in l.chunks(4800).zip(r.chunks(4800)) { m.process(cl, cr); }
    m.refresh();
    let g = lin(lufs - m.integrated() as f64) as f32;
    for v in l.iter_mut().chain(r.iter_mut()) { *v *= g; }
    (l, r)
}

/// Run the ride over (l, r) in 480-frame blocks; returns output and gain_db sampled every 100 ms.
fn ride_run(ride: &mut AutoRide, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let (mut ol, mut or) = (l.to_vec(), r.to_vec());
    let mut gains = Vec::new();
    let mut k = 0;
    blocks(&mut ol, &mut or, BLOCK, |a, b| {
        ride.process(a, b);
        k += 1;
        if k % 10 == 0 { gains.push(ride.gain_db()); }
    });
    (ol, or, gains)
}

fn out_short_term(l: &[f32], r: &[f32]) -> f32 {
    let mut m = LoudnessMeter::new(None);
    for (cl, cr) in l.chunks(BLOCK).zip(r.chunks(BLOCK)) { m.process(cl, cr); }
    m.short_term_now()
}

#[test]
fn loudness_ride_converges_up_and_down() {
    for (input, want_gain) in [(-18.0, 4.0), (-9.0, -5.0)] {
        let mut ride = AutoRide::new();
        ride.set_config(-14.0, 6.0, -12.0, 0.5);
        let (l, r) = noise_at(input, 30.0, 1);
        let (ol, or, _) = ride_run(&mut ride, &l, &r);
        let s = out_short_term(&ol, &or);
        assert!((s as f64 + 14.0).abs() <= 1.0, "input {input}: output S {s} not within 1 LU of -14");
        assert!((ride.gain_db() as f64 - want_gain).abs() <= 1.0, "input {input}: gain {}", ride.gain_db());
        assert!(!ride.is_frozen());
    }
}

#[test]
fn loudness_ride_respects_rate_limit_and_ramps_per_sample() {
    for speed in [0.5f32, 2.0] {
        let mut ride = AutoRide::new();
        ride.set_config(-14.0, 12.0, -12.0, speed);
        let (l, r) = noise_at(-24.0, 20.0, 2);
        let (ol, _, gains) = ride_run(&mut ride, &l, &r);
        let mut prev = 0.0f32;
        for (i, g) in gains.iter().enumerate() {
            assert!((g - prev).abs() <= speed * 0.1 + 1e-4, "speed {speed}: step {} dB at tick {i}", g - prev);
            prev = *g;
        }
        assert!(gains.last().unwrap() > &1.0, "it moved");
        // applied gain is a per-sample ramp: no steps between consecutive samples
        let mut last: Option<f64> = None;
        let mut worst = 0.0f64;
        for i in 0..l.len() {
            if l[i].abs() > 1e-3 {
                let g = ol[i] as f64 / l[i] as f64;
                if let Some(p) = last { worst = f64::max(worst, (g - p).abs()); }
                last = Some(g);
            } else {
                last = None;
            }
        }
        assert!(worst < 1e-4, "speed {speed}: per-sample gain step {worst}");
    }
}

#[test]
fn loudness_ride_clamps_and_dead_band() {
    // needs +12, max boost +6
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 5.0);
    let (l, r) = noise_at(-26.0, 15.0, 3);
    ride_run(&mut ride, &l, &r);
    assert_eq!(ride.gain_db(), 6.0);
    // needs -13, max cut -12
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 5.0);
    let (l, r) = noise_at(-1.0, 15.0, 4);
    ride_run(&mut ride, &l, &r);
    assert_eq!(ride.gain_db(), -12.0);
    // inside the dead band: untouched
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 5.0);
    let (l, r) = noise_at(-14.6, 15.0, 5);
    let (ol, _, _) = ride_run(&mut ride, &l, &r);
    assert_eq!(ride.gain_db(), 0.0);
    assert!(ol.iter().zip(&l).all(|(a, b)| a.to_bits() == b.to_bits()), "0 dB ride is bit-exact");
}

#[test]
fn loudness_ride_freezes_on_silence_and_quiet() {
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 1.0);
    let (l, r) = noise_at(-18.0, 20.0, 6);
    ride_run(&mut ride, &l, &r);
    let g = ride.gain_db();
    assert!(g > 2.5, "converged first ({g})");
    // 20 s of silence: frozen, unchanged
    let z = vec![0.0f32; 20 * 48_000];
    let (_, _, gains) = ride_run(&mut ride, &z, &z);
    assert!(ride.is_frozen());
    assert!(gains.iter().all(|&x| x == g), "gain moved during silence");
    // quiet noise below max(target - 20, -50) = -34 LUFS: still frozen
    let (ql, qr) = noise_at(-40.0, 10.0, 7);
    let (_, _, gains) = ride_run(&mut ride, &ql, &qr);
    assert!(ride.is_frozen());
    assert!(gains.iter().all(|&x| x == g), "gain moved on quiet noise");
    // speech-like pauses: momentary below target - 15 freezes even while S is still high
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 1.0);
    let (mut l, mut r) = noise_at(-18.0, 12.0, 8);
    for i in 6 * 48_000..12 * 48_000 { l[i] = 0.0; r[i] = 0.0; }
    let mut froze_while_s_high = false;
    let (mut ol, mut or) = (l.clone(), r.clone());
    blocks(&mut ol, &mut or, BLOCK, |a, b| {
        ride.process(a, b);
        if ride.is_frozen() && ride.input_short_term() > -34.0 { froze_while_s_high = true; }
    });
    assert!(froze_while_s_high);
}

#[test]
fn loudness_ride_no_false_boost_after_start_or_pause() {
    // Programme already at the target, preceded by 5 s of silence and interrupted by a 4 s
    // pause: an ungated S would read low for 3 s after each onset and boost by mistake.
    let mut ride = AutoRide::new();
    ride.set_config(-14.0, 6.0, -12.0, 2.0);
    let (mut l, mut r) = noise_at(-14.0, 25.0, 9);
    for i in (0..5 * 48_000).chain(12 * 48_000..16 * 48_000) { l[i] = 0.0; r[i] = 0.0; }
    let (_, _, gains) = ride_run(&mut ride, &l, &r);
    let worst = gains.iter().fold(0.0f32, |m, g| m.max(g.abs()));
    assert!(worst <= 0.5, "ride moved {worst} dB on programme already at the target");
    assert!((ride.input_short_term_gated() + 14.0).abs() < 0.5);
}
