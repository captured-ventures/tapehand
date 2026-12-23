//! Compressor: one gain for both channels, driven by the louder of the two, so the image stays put.
//!
//! ```text
//! in -+-----------------------------> x gain -> out
//!     +-> [low cut] -> peak level, dB -> threshold / ratio / soft knee -> release, then attack
//! ```
//!
//! Feed-forward and without look-ahead, so there is no latency: a sudden loud sound gets through
//! for about the attack time. The reduction in dB first follows the level instantly and falls
//! back with `release`, then is smoothed with `attack` (Giannoulis et al. 2012, the "smooth,
//! decoupled" detector), so a steady tone settles on the static curve whatever the times are.
//! Both are time constants: 63% of the way.
//!
//! `mix` below 100% blends the untouched signal in (parallel compression). `sc_low_cut` only
//! changes what the compressor listens to: with it, a kick or a plosive no longer pulls
//! everything else down.
//!
//! Parameters are read once per block and take effect there (an offline render sets them before
//! it starts).
use std::sync::Arc;

use tapehand_core::{db_to_gain, AudioEffect, SAMPLE_RATE};

use crate::dsp::{clean, fmt_db, fmt_low_cut, fmt_ms, fmt_pct, Cuts, HIGH_CUT_OFF_HZ, LOW_CUT_OFF_HZ};
use crate::params::{MeterBank, ParamBank, ParamSpec, Taper};

/// Parameter indices into [COMPRESSOR_PARAMS].
pub mod p {
    pub const THRESHOLD: usize = 0;
    pub const RATIO: usize = 1;
    pub const KNEE: usize = 2;
    pub const ATTACK: usize = 3;
    pub const RELEASE: usize = 4;
    pub const MAKEUP: usize = 5;
    pub const SC_LOW_CUT: usize = 6;
    pub const MIX: usize = 7;
    pub const COUNT: usize = 8;
}

fn fmt_ratio(v: f32) -> String { format!("{v:.1}:1") }

pub static COMPRESSOR_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "threshold", name: "THRESHOLD", min: -60.0, max: 0.0, default: -20.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "ratio", name: "RATIO", min: 1.0, max: 20.0, default: 3.0, taper: Taper::Log, off_at_min: true, format: fmt_ratio },
    ParamSpec { id: "knee", name: "KNEE", min: 0.0, max: 24.0, default: 6.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "attack", name: "ATTACK", min: 0.1, max: 200.0, default: 10.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "release", name: "RELEASE", min: 5.0, max: 3000.0, default: 120.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "makeup", name: "MAKEUP", min: -12.0, max: 24.0, default: 0.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "sc_low_cut", name: "SC LOW CUT", min: 20.0, max: 1000.0, default: 20.0, taper: Taper::Log, off_at_min: true, format: fmt_low_cut },
    ParamSpec { id: "mix", name: "MIX", min: 0.0, max: 100.0, default: 100.0, taper: Taper::Linear, off_at_min: true, format: fmt_pct },
];

/// Meter indices into [COMPRESSOR_METERS].
pub mod m {
    /// Reduction at the end of the block, dB (positive).
    pub const GR: usize = 0;
    pub const COUNT: usize = 1;
}
pub static COMPRESSOR_METERS: [&str; m::COUNT] = ["gr:comp"];

/// ln(10)/20: dB to the natural log of a gain.
const DB_LN: f32 = std::f32::consts::LN_10 / 20.0;

pub struct Compressor {
    params: Arc<ParamBank>,
    meters: Arc<MeterBank>,
    last_gen: u32,
    threshold: f32,
    /// dB of reduction per dB over the threshold: 1 - 1/ratio.
    slope: f32,
    knee: f32,
    /// Level (linear) where the knee begins: below it nothing is reduced.
    floor: f32,
    a_attack: f32,
    a_release: f32,
    makeup: f32,
    mix: f32,
    sc_on: bool,
    sc: Cuts,
    /// The reduction, dB: after the release stage and after the attack stage.
    held: f32,
    gr: f32,
}

impl Compressor {
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        let mut s = Self {
            params, meters, last_gen: 0, threshold: 0.0, slope: 0.0, knee: 0.0, floor: 0.0, a_attack: 1.0, a_release: 1.0,
            makeup: 1.0, mix: 1.0, sc_on: false, sc: Cuts::default(), held: 0.0, gr: 0.0,
        };
        s.update();
        s
    }

    fn update(&mut self) {
        let g = self.params.generation();
        if g == self.last_gen { return; }
        self.last_gen = g;
        let v = |i: usize| self.params.get(i);
        let coef = |ms: f32| 1.0 - (-1000.0 / (ms * SAMPLE_RATE as f32)).exp();
        self.threshold = v(p::THRESHOLD);
        self.slope = 1.0 - 1.0 / v(p::RATIO);
        self.knee = v(p::KNEE);
        self.floor = db_to_gain(self.threshold - self.knee / 2.0);
        self.a_attack = coef(v(p::ATTACK));
        self.a_release = coef(v(p::RELEASE));
        self.makeup = db_to_gain(v(p::MAKEUP));
        self.mix = v(p::MIX) / 100.0;
        self.sc_on = v(p::SC_LOW_CUT) > LOW_CUT_OFF_HZ;
        self.sc.set(v(p::SC_LOW_CUT), HIGH_CUT_OFF_HZ);
    }

    /// The static curve: reduction in dB for a level in dB.
    fn curve(&self, level: f32) -> f32 {
        let over = level - self.threshold;
        if 2.0 * over >= self.knee {
            self.slope * over
        } else if 2.0 * over > -self.knee {
            let x = over + self.knee / 2.0;
            self.slope * x * x / (2.0 * self.knee)
        } else {
            0.0
        }
    }
}

/// A reduction too small to hear (a millionth of a dB) is none, so releases end.
#[inline]
fn settle(db: f32) -> f32 { if db < 1.0e-6 { 0.0 } else { db } }

impl AudioEffect for Compressor {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.update();
        let n = left.len().min(right.len());
        let dry = 1.0 - self.mix;
        let wet_makeup = self.mix * self.makeup;
        let unity_g = dry + wet_makeup;
        let (floor, a_rel, a_att) = (self.floor, self.a_release, self.a_attack);
        let (mut held, mut gr) = (self.held, self.gr);
        let all_clean = left[..n].iter().all(|&v| v.abs() <= crate::dsp::IN_CLAMP)
            && right[..n].iter().all(|&v| v.abs() <= crate::dsp::IN_CLAMP);
        if self.sc_on {
            for (l, r) in left[..n].iter_mut().zip(right[..n].iter_mut()) {
                if !all_clean { (*l, *r) = (clean(*l), clean(*r)); }
                let level = self.sc.run_low(0, *l as f64).abs().max(self.sc.run_low(1, *r as f64).abs()) as f32;
                let want = if level > floor { self.curve(20.0 * level.log10()) } else { 0.0 };
                held = settle(want.max(held + (want - held) * a_rel));
                gr = settle(gr + (held - gr) * a_att);
                let g = if gr == 0.0 { unity_g } else { dry + wet_makeup * (-gr * DB_LN).exp() };
                *l *= g;
                *r *= g;
            }
            self.sc.flush();
        } else {
            for (l, r) in left[..n].iter_mut().zip(right[..n].iter_mut()) {
                if !all_clean { (*l, *r) = (clean(*l), clean(*r)); }
                let level = l.abs().max(r.abs());
                let want = if level > floor { self.curve(20.0 * level.log10()) } else { 0.0 };
                held = settle(want.max(held + (want - held) * a_rel));
                gr = settle(gr + (held - gr) * a_att);
                let g = if gr == 0.0 { unity_g } else { dry + wet_makeup * (-gr * DB_LN).exp() };
                *l *= g;
                *r *= g;
            }
        }
        (self.held, self.gr) = (held, gr);
        self.meters.store(m::GR, self.gr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testing::*;

    fn comp(set: &[(usize, f32)]) -> Compressor {
        let b = ParamBank::new(&COMPRESSOR_PARAMS);
        for (i, v) in set { b.set(*i, *v); }
        Compressor::new(b, MeterBank::new(&COMPRESSOR_METERS))
    }
    /// Settled output level of a 1 kHz tone whose peaks are at `level` dBFS.
    fn settled(set: &[(usize, f32)], level: f64) -> f64 {
        let x = sine(1000.0, 10f64.powf(level / 20.0), 96_000);
        20.0 * level_at(&run(&mut comp(set), &x, &x, &[480]).0[48_000..], 1000.0).log10()
    }

    #[test]
    fn a_steady_tone_settles_on_the_static_curve() {
        let hard = [(p::THRESHOLD, -20.0), (p::RATIO, 4.0), (p::KNEE, 0.0)];
        for (level, want) in [(-30.0, -30.0), (-20.0, -20.0), (-12.0, -18.0), (0.0, -15.0)] {
            let got = settled(&hard, level);
            assert!((got - want).abs() < 0.15, "{level} dBFS in: {got}, not {want}");
        }
        // the knee takes an eighth of its width x the slope off at the threshold, and nothing below it
        let soft = [(p::THRESHOLD, -20.0), (p::RATIO, 4.0), (p::KNEE, 12.0)];
        assert!((settled(&soft, -20.0) + 20.0 + 0.75 * 12.0 / 8.0).abs() < 0.1 && (settled(&soft, -26.5) + 26.5).abs() < 0.01);
        assert!((settled(&[(p::RATIO, 1.0)], -3.0) + 3.0).abs() < 0.001, "1:1 does nothing");
        assert!((settled(&[(p::RATIO, 1.0), (p::MAKEUP, 6.0)], -20.0) + 14.0).abs() < 0.01, "make-up");
        // half and half with the untouched signal
        let par = settled(&[(p::THRESHOLD, -20.0), (p::RATIO, 4.0), (p::KNEE, 0.0), (p::MIX, 50.0)], 0.0);
        assert!((par - 20.0 * (0.5 + 0.5 * 10f64.powf(-0.75)).log10()).abs() < 0.1, "{par}");
    }

    #[test]
    fn attack_and_release_are_time_constants() {
        // 1 s at -40, 1 s at 0, 1 s at -40 dBFS (a constant, so its level has no ripple)
        let x: Vec<f32> = (0..144_000).map(|i| if (48_000..96_000).contains(&i) { 1.0 } else { 0.01 }).collect();
        let y = run(&mut comp(&[(p::THRESHOLD, -20.0), (p::RATIO, 20.0), (p::KNEE, 0.0), (p::ATTACK, 20.0), (p::RELEASE, 200.0)]), &x, &x, &[480]).0;
        let gr = |t: f64| { let i = (t * 48_000.0) as usize; 20.0 * (x[i] / y[i]).log10() };
        let full = 19.0 * (1.0 - (-1.0f32).exp());
        assert!((gr(1.02) - full).abs() < 0.2 && (gr(1.9) - 19.0).abs() < 0.05, "attack: {} and {} dB", gr(1.02), gr(1.9));
        // the attack smoothing follows the release, which it delays by its own time constant
        assert!((gr(2.22) - 19.0 * (-1.0f32).exp()).abs() < 0.6 && gr(2.99) < 0.3, "release: {} and {} dB", gr(2.22), gr(2.99));
    }

    #[test]
    fn the_image_stays_put_and_the_side_chain_can_ignore_lows() {
        // loud on the left only: both sides come down by the same amount
        let (l, r) = (sine(300.0, 0.9, 48_000), sine(5000.0, 0.01, 48_000));
        let (yl, yr) = run(&mut comp(&[]), &l, &r, &[480]);
        let d = |y: &[f32], x: &[f32], f| 20.0 * (level_at(&y[24_000..], f) / level_at(&x[24_000..], f)).log10();
        let (a, b) = (d(&yl, &l, 300.0), d(&yr, &r, 5000.0));
        assert!(a < -8.0 && (a - b).abs() < 0.1, "{a} and {b}");
        // a loud 40 Hz tone
        let kick = sine(40.0, 0.9, 96_000);
        let by = |cut: f32| d(&run(&mut comp(&[(p::SC_LOW_CUT, cut)]), &kick, &kick, &[480]).0, &kick, 40.0);
        assert!(by(20.0) < -8.0 && by(300.0) > -0.5, "{} and {}", by(20.0), by(300.0));
    }

    #[test]
    fn blocks_of_any_size_and_the_extremes() {
        assert_split_invariant(|| Box::new(comp(&[(p::THRESHOLD, -30.0), (p::SC_LOW_CUT, 100.0), (p::ATTACK, 0.1)])));
        let mut x = noise(2, 1.0, 48_000);
        (x[100], x[200], x[300]) = (f32::NAN, f32::INFINITY, 1e30);
        for pick in [|s: &ParamSpec| s.min, |s: &ParamSpec| s.max] {
            let set: Vec<(usize, f32)> = COMPRESSOR_PARAMS.iter().enumerate().map(|(i, s)| (i, pick(s))).collect();
            assert!(run(&mut comp(&set), &x, &x, &[480]).0.iter().all(|v| v.is_finite()));
        }
    }
}
