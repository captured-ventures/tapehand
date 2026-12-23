//! LoudnessMaster: bit-exact bypass by default (old sessions), engage / disengage fades and
//! latency switching, params persistence, presets, meter bank.
mod loudness_common;

use loudness_common::*;

use tapehand_engine::loudness::{
    apply_loudness_preset, m, p, LoudnessMaster, LIM_LATENCY, LOUDNESS_MAGIC, LOUDNESS_METERS, LOUDNESS_PARAMS, LOUDNESS_PRESETS,
    SWITCH_FADE_FRAMES,
};
use tapehand_engine::params::{MeterBank, ParamBank};

fn noise(n: usize, amp: f64, seed: u64) -> Vec<f32> {
    let mut rng = Lcg(seed);
    (0..n).map(|_| (amp * rng.next_f64()) as f32).collect()
}

fn master() -> (LoudnessMaster, std::sync::Arc<ParamBank>, std::sync::Arc<MeterBank>) {
    let params = ParamBank::new(&LOUDNESS_PARAMS);
    let bank = MeterBank::new(&LOUDNESS_METERS);
    (LoudnessMaster::new(params.clone(), Some(bank.clone())), params, bank)
}

#[test]
fn loudness_master_defaults_are_bit_exact_bypass() {
    let (mut lm, params, _) = master();
    assert_eq!(lm.latency(), 0);
    let l = noise(96_000, 2.0, 1); // even wildly over 0 dBFS
    let r = noise(96_000, 2.0, 2);
    let (mut ol, mut or) = (l.clone(), r.clone());
    let mut k = 0;
    blocks(&mut ol, &mut or, 480, |a, b| {
        k += 1;
        if k == 50 { params.set(p::LIM_CEILING, -3.0); params.set(p::RIDE_TARGET, -23.0); }
        lm.process(a, b);
    });
    assert!(ol.iter().zip(&l).chain(or.iter().zip(&r)).all(|(a, b)| a.to_bits() == b.to_bits()));
    assert_eq!(lm.latency(), 0);
    assert!(!lm.is_switching());
}

/// Feeds `x` (mono on both channels) with a params change at sample `at`; returns the output.
fn run_with_change(lm: &mut LoudnessMaster, x: &[f32], at: usize, change: impl FnOnce()) -> Vec<f32> {
    let mut out = x.to_vec();
    let mut r = x.to_vec();
    let mut change = Some(change);
    let mut i = 0;
    while i < x.len() {
        if i == at { (change.take().unwrap())(); }
        let e = (i + 480).min(x.len());
        lm.process(&mut out[i..e], &mut r[i..e]);
        i = e;
    }
    assert_eq!(out, r);
    out
}

#[test]
fn loudness_master_limiter_engage_disengage_fades_and_latency() {
    let (mut lm, params, _) = master();
    let x = noise(48_000, 0.3, 3); // no gain reduction
    let at = 4800;
    let pc = params.clone();
    let o = run_with_change(&mut lm, &x, at, move || pc.set(p::LIM_ON, 1.0));
    let f = SWITCH_FADE_FRAMES as usize;
    let d = LIM_LATENCY;
    assert_eq!(lm.latency(), d);
    assert!(!lm.is_switching());
    // before: untouched
    assert!(o[..at].iter().zip(&x[..at]).all(|(a, b)| a.to_bits() == b.to_bits()));
    // fade-out on the undelayed signal, silent switch point, fade-in on the delayed one
    for j in 0..f {
        let i = at + j;
        let g = (f - 1 - j) as f32 / f as f32;
        assert_eq!(o[i], x[i] * g, "fade-out sample {j}");
    }
    for j in 0..f {
        let i = at + f + j;
        let g = (j + 1) as f32 / f as f32;
        assert_eq!(o[i], x[i - d] * g, "fade-in sample {j}");
    }
    // after: bit-exact delayed input
    for i in at + 2 * f..x.len() { assert_eq!(o[i].to_bits(), x[i - d].to_bits(), "sample {i}"); }

    // disengage: back to the untouched input, latency 0
    let pc = params.clone();
    let o2 = run_with_change(&mut lm, &x, at, move || pc.set(p::LIM_ON, 0.0));
    assert_eq!(lm.latency(), 0);
    assert!(o2[at + 2 * f..].iter().zip(&x[at + 2 * f..]).all(|(a, b)| a.to_bits() == b.to_bits()));
    assert!(o2[at..at + 2 * f].contains(&0.0), "silent switch point");
}

#[test]
fn loudness_master_ride_engage_disengage() {
    let (mut lm, params, bank) = master();
    params.set(p::RIDE_SPEED, 5.0);
    let x = noise(20 * 48_000, 0.05, 4); // ~ -30 LUFS: ride boosts toward -14 (max +6)
    let pc = params.clone();
    let o = run_with_change(&mut lm, &x, 4800, move || pc.set(p::RIDE_ON, 1.0));
    assert_eq!(lm.engaged(), (true, false));
    assert_eq!(lm.latency(), 0);
    assert!(lm.ride().gain_db() > 3.0, "boosting ({})", lm.ride().gain_db());
    assert_eq!(bank.load(m::DB_RIDE), lm.ride().gain_db());
    let n = x.len();
    assert!(o[n - 480..].iter().zip(&x[n - 480..]).all(|(a, b)| a.abs() > b.abs() || *b == 0.0));
    let pc = params.clone();
    let o2 = run_with_change(&mut lm, &x, 4800, move || pc.set(p::RIDE_ON, 0.0));
    assert_eq!(lm.engaged(), (false, false));
    let s = 4800 + 2 * SWITCH_FADE_FRAMES as usize;
    assert!(o2[s..].iter().zip(&x[s..]).all(|(a, b)| a.to_bits() == b.to_bits()));
    assert_eq!(bank.load(m::DB_RIDE), 0.0);
}

#[test]
fn loudness_master_ride_into_limiter_holds_ceiling() {
    let (mut lm, params, bank) = master();
    params.set(p::RIDE_ON, 1.0);
    params.set(p::LIM_ON, 1.0);
    params.set(p::RIDE_SPEED, 5.0);
    let (mut lm2, _, _) = (LoudnessMaster::new(params.clone(), None), (), ());
    assert_eq!(lm2.engaged(), (true, true), "a restored session starts engaged, no fade");
    lm2.process(&mut [0.0; 4], &mut [0.0; 4]);
    let mut x = noise(10 * 48_000, 0.9, 5);
    taper(&mut x, 10.0);
    x.extend(std::iter::repeat_n(0.0, 300));
    let mut y = x.clone();
    let mut r = x.clone();
    blocks(&mut y, &mut r, 480, |a, b| lm.process(a, b));
    let tail = &y[y.len() - 48_000..];
    let tp = db(ref_true_peak(tail));
    assert!(tp <= -1.0 + 0.1, "ride -> limiter output TP {tp}");
    assert!(lm.ride().gain_db() < 0.0, "ride cuts loud noise");
    let _ = bank.load(m::GR_LIM);
}

#[test]
fn loudness_master_params_roundtrip_and_presets() {
    let params = ParamBank::new(&LOUDNESS_PARAMS);
    assert_eq!(params.get(p::LIM_ON), 0.0);
    assert_eq!(params.get(p::LIM_CEILING), -1.0);
    assert_eq!(params.get(p::RIDE_ON), 0.0);
    assert_eq!(params.get(p::RIDE_TARGET), -14.0);
    assert_eq!(params.get(p::RIDE_MAX_BOOST), 6.0);
    assert_eq!(params.get(p::RIDE_MAX_CUT), -12.0);
    assert_eq!(params.get(p::RIDE_SPEED), 0.5);
    params.set(p::LIM_CEILING, 0.0);
    assert_eq!(params.get(p::LIM_CEILING), -1.0, "ceiling capped at -1 dBTP");
    let want = [("Twitch / YouTube", -14.0, -1.0), ("Podcast", -16.0, -1.0), ("EBU R128", -23.0, -1.0), ("ATSC A/85", -24.0, -2.0)];
    for (pr, (name, t, c)) in LOUDNESS_PRESETS.iter().zip(want) {
        assert_eq!((pr.name, pr.target_lufs, pr.ceiling_dbtp), (name, t, c));
        apply_loudness_preset(&params, pr);
        assert_eq!(params.get(p::RIDE_TARGET), t);
        assert_eq!(params.get(p::LIM_CEILING), c);
    }
    assert!(LOUDNESS_PRESETS[0].source.contains("community convention"));
    params.set(p::LIM_ON, 1.0);
    let bytes = params.to_bytes(LOUDNESS_MAGIC);
    let other = ParamBank::new(&LOUDNESS_PARAMS);
    assert!(other.load_bytes(LOUDNESS_MAGIC, &bytes));
    for i in 0..p::COUNT { assert_eq!(other.get(i), params.get(i)); }
}

#[test]
fn loudness_master_gr_meter() {
    let (mut lm, params, bank) = master();
    params.set(p::LIM_ON, 1.0);
    let mut x = noise(48_000, 0.3, 6);
    for v in x[24_000..30_000].iter_mut() { *v *= 8.0; }
    let mut r = x.clone();
    let mut max_gr = 0.0f32;
    blocks(&mut x, &mut r, 480, |a, b| { lm.process(a, b); max_gr = max_gr.max(bank.load(m::GR_LIM)); });
    assert!(max_gr > 6.0, "gr:lim {max_gr}");
}

#[test]
fn loudness_master_ride_toggle_with_limiter_engaged_is_click_free() {
    let (mut lm, params, _) = master();
    params.set(p::LIM_ON, 1.0);
    params.set(p::RIDE_ON, 1.0);
    params.set(p::RIDE_SPEED, 5.0);
    let mut lm2 = LoudnessMaster::new(params.clone(), None);
    std::mem::swap(&mut lm, &mut lm2);
    assert_eq!(lm.engaged(), (true, true));
    // quiet 1 kHz tone (~ -26 LUFS): the ride sits at its +6 dB clamp, the limiter never acts
    let x = sine(1000.0, 0.05, 0.0, 15 * 48_000);
    let at = 14 * 48_000;
    let mut warm = x[..at].to_vec();
    let mut wr = warm.clone();
    blocks(&mut warm, &mut wr, 480, |a, b| lm.process(a, b));
    assert_eq!(lm.ride().gain_db(), 6.0);
    params.set(p::RIDE_ON, 0.0);
    let mut o = x[at..].to_vec();
    let mut or = o.clone();
    blocks(&mut o, &mut or, 480, |a, b| lm.process(a, b));
    assert_eq!(lm.engaged(), (false, true));
    assert!(!lm.is_switching());
    let d = LIM_LATENCY;
    // after the silent switch point the output is fade(t) * x[t - d] with 0 <= fade <= 1 rising
    let zero = o.iter().position(|&v| v == 0.0).expect("silent switch point");
    let mut prev = 0.0f64;
    for i in zero..o.len() {
        let xi = x[at + i - d] as f64;
        if xi.abs() < 1e-3 { continue; }
        let ratio = o[i] as f64 / xi;
        assert!(ratio <= 1.0 + 1e-5, "sample {i}: gain {ratio} > 1 (old ride gain leaked)");
        assert!(ratio >= prev - 1e-5, "sample {i}: gain fell {prev} -> {ratio}");
        prev = ratio;
    }
    assert!((prev - 1.0).abs() < 1e-6);
}
