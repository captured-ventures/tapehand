//! Delay: repeating echoes that get quieter and, by default, duller.
//!
//! ```text
//! in -+---------------------------------------> x (1 - mix) -+-> out
//!     +-> + -> cuts -> [delay, `time`] -+-> x mix -----------+
//!         ^                             |
//!         +-------- x feedback ---------+
//! ```
//!
//! The cuts are inside the loop, so every echo has gone through them once more than the one
//! before. With `ping_pong` the input goes in as mono and the echoes alternate: left, right,
//! left, ...; otherwise each side has its own.
//!
//! `time` is rounded to a sample. There is no latency. The delay lines are allocated at their longest
//! up front, so `process` never allocates; parameters are read once per block and take effect
//! there, without smoothing (an offline render sets them before it starts).
use std::sync::Arc;

use tapehand_core::AudioEffect;

use crate::dsp::{clean, fmt_high_cut, fmt_low_cut, fmt_ms, fmt_pct, undenormal, Cuts, SR64};
use crate::params::{ParamBank, ParamSpec, Taper};

/// Parameter indices into [DELAY_PARAMS].
pub mod p {
    pub const TIME: usize = 0;
    pub const FEEDBACK: usize = 1;
    pub const PING_PONG: usize = 2;
    pub const LOW_CUT: usize = 3;
    pub const HIGH_CUT: usize = 4;
    pub const MIX: usize = 5;
    pub const COUNT: usize = 6;
}

const MAX_TIME_MS: f32 = 4000.0;

fn fmt_switch(v: f32) -> String { if v >= 0.5 { "ON".into() } else { "OFF".into() } }

pub static DELAY_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "time", name: "TIME", min: 1.0, max: MAX_TIME_MS, default: 375.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "feedback", name: "FEEDBACK", min: 0.0, max: 95.0, default: 35.0, taper: Taper::Linear, off_at_min: true, format: fmt_pct },
    ParamSpec { id: "ping_pong", name: "PING-PONG", min: 0.0, max: 1.0, default: 0.0, taper: Taper::Toggle, off_at_min: false, format: fmt_switch },
    ParamSpec { id: "low_cut", name: "LOW CUT", min: 20.0, max: 1000.0, default: 120.0, taper: Taper::Log, off_at_min: true, format: fmt_low_cut },
    ParamSpec { id: "high_cut", name: "HIGH CUT", min: 1000.0, max: 20_000.0, default: 6000.0, taper: Taper::Log, off_at_min: false, format: fmt_high_cut },
    ParamSpec { id: "mix", name: "MIX", min: 0.0, max: 100.0, default: 25.0, taper: Taper::Linear, off_at_min: true, format: fmt_pct },
];

/// Seconds until the echoes of a sound have died away (60 dB down).
pub fn ring_s(params: &ParamBank) -> f64 {
    if params.get(p::MIX) == 0.0 { return 0.0; }
    let fb = params.get(p::FEEDBACK) as f64 / 100.0;
    let echoes = if fb > 0.0 { 1.0 + (-3.0 / fb.log10()).floor() } else { 1.0 };
    params.get(p::TIME) as f64 / 1000.0 * echoes
}

pub struct Delay {
    params: Arc<ParamBank>,
    last_gen: u32,
    cuts: Cuts,
    lines: [Box<[f32]>; 2],
    len: usize,
    at: usize,
    feedback: f32,
    ping_pong: bool,
    mix: f32,
}

impl Delay {
    pub fn new(params: Arc<ParamBank>) -> Self {
        let max = (MAX_TIME_MS as f64 / 1000.0 * SR64) as usize;
        // Start `len` at the initial parameter value so `update()` doesn't zero the 1.5 MB lines twice.
        let init_len = ((params.get(p::TIME) as f64 / 1000.0 * SR64).round() as usize).clamp(1, max);
        let line = || vec![0.0; max].into_boxed_slice();
        let mut s = Self { params, last_gen: 0, cuts: Cuts::default(), lines: [line(), line()], len: init_len, at: 0, feedback: 0.0, ping_pong: false, mix: 0.0 };
        s.update();
        s
    }

    fn update(&mut self) {
        let gen = self.params.generation();
        if gen == self.last_gen { return; }
        self.last_gen = gen;
        let v = |i: usize| self.params.get(i);
        self.cuts.set(v(p::LOW_CUT), v(p::HIGH_CUT));
        let len = ((v(p::TIME) as f64 / 1000.0 * SR64).round() as usize).clamp(1, self.lines[0].len());
        if len != self.len {
            // the old contents belong to another time
            for l in &mut self.lines { l.fill(0.0); }
            (self.len, self.at) = (len, 0);
        }
        self.feedback = v(p::FEEDBACK) / 100.0;
        self.ping_pong = v(p::PING_PONG) >= 0.5;
        self.mix = v(p::MIX) / 100.0;
    }
}

impl AudioEffect for Delay {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.update();
        let n = left.len().min(right.len());
        let (dry, mix, fb, len) = (1.0 - self.mix, self.mix, self.feedback, self.len);
        let mut at = self.at;
        if self.ping_pong {
            for (l, r) in left[..n].iter_mut().zip(right[..n].iter_mut()) {
                let (x, y) = (clean(*l), clean(*r));
                let (a, b) = (self.lines[0][at], self.lines[1][at]);
                self.lines[0][at] = undenormal(self.cuts.run(0, ((x + y) * 0.5 + b * fb) as f64) as f32);
                self.lines[1][at] = undenormal(self.cuts.run(1, (a * fb) as f64) as f32);
                at += 1;
                if at == len { at = 0; }
                *l = x * dry + a * mix;
                *r = y * dry + b * mix;
            }
        } else {
            for (l, r) in left[..n].iter_mut().zip(right[..n].iter_mut()) {
                let (x, y) = (clean(*l), clean(*r));
                let (a, b) = (self.lines[0][at], self.lines[1][at]);
                self.lines[0][at] = undenormal(self.cuts.run(0, (x + a * fb) as f64) as f32);
                self.lines[1][at] = undenormal(self.cuts.run(1, (y + b * fb) as f64) as f32);
                at += 1;
                if at == len { at = 0; }
                *l = x * dry + a * mix;
                *r = y * dry + b * mix;
            }
        }
        self.at = at;
        self.cuts.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testing::*;

    fn delay(set: &[(usize, f32)]) -> Delay {
        let b = ParamBank::new(&DELAY_PARAMS);
        b.set(p::MIX, 100.0);
        for (i, v) in set { b.set(*i, *v); }
        Delay::new(b)
    }
    const OPEN: [(usize, f32); 2] = [(p::LOW_CUT, 20.0), (p::HIGH_CUT, 20_000.0)];

    #[test]
    fn echoes_come_on_time_and_at_their_level() {
        let mut click = vec![0.0f32; 48_000];
        click[10] = 1.0;
        let silent = vec![0.0f32; 48_000];
        let echoes = |y: &[f32]| y.iter().enumerate().filter(|(_, v)| **v != 0.0).map(|(i, v)| (i, *v)).collect::<Vec<_>>();
        let set = |more: &[(usize, f32)]| { let mut s = OPEN.to_vec(); s.extend([(p::TIME, 250.0), (p::FEEDBACK, 50.0)]); s.extend(more); s };
        let (l, r) = run(&mut delay(&set(&[])), &click, &silent, &[480]);
        assert_eq!(echoes(&l), [(12_010, 1.0), (24_010, 0.5), (36_010, 0.25)]);
        assert!(echoes(&r).is_empty(), "each side has its own echoes");
        let (l, r) = run(&mut delay(&set(&[(p::PING_PONG, 1.0)])), &click, &click, &[480]);
        assert_eq!((echoes(&l), echoes(&r)), (vec![(12_010, 1.0), (36_010, 0.25)], vec![(24_010, 0.5)]));
        let y = run(&mut delay(&set(&[(p::MIX, 25.0), (p::FEEDBACK, 0.0)])), &click, &click, &[480]).0;
        assert_eq!(echoes(&y), [(10, 0.75), (12_010, 0.25)]);
        assert!(run(&mut delay(&[(p::MIX, 0.0)]), &click, &click, &[480]).0 == click, "mix 0 changes nothing");
    }

    #[test]
    fn echoes_get_duller() {
        // a second of noise, then its echoes, a second apart
        let mut x = noise(9, 0.5, 48_000);
        x.resize(48_000 * 4, 0.0);
        let y = run(&mut delay(&[(p::TIME, 1000.0), (p::FEEDBACK, 90.0)]), &x, &x, &[480]).0;
        let e = |k: usize| power(&y[k * 48_000..(k + 1) * 48_000]);
        assert!(db(e(2) / e(1)) < 20.0 * 0.9f64.log10() - 0.2 && db(e(3) / e(2)) < 20.0 * 0.9f64.log10(), "the high cut takes more each time");
    }

    #[test]
    fn it_rings_as_long_as_it_says_and_is_stable() {
        let b = ParamBank::new(&DELAY_PARAMS);
        for (i, v) in OPEN { b.set(i, v); }
        for (i, v) in [(p::TIME, 100.0), (p::FEEDBACK, 60.0), (p::MIX, 100.0)] { b.set(i, v); }
        let ring = ring_s(&b);
        let mut x = vec![0.0f32; 96_000];
        x[0] = 1.0;
        let y = run(&mut Delay::new(b), &x, &x, &[480]).0;
        let last = y.iter().rposition(|v| v.abs() > 0.001).unwrap();
        assert_eq!(last, (ring * SR64).round() as usize);
        assert_split_invariant(|| Box::new(delay(&[(p::TIME, 3.0), (p::PING_PONG, 1.0)])));
        let mut x = noise(2, 1.0, 96_000);
        (x[100], x[200]) = (f32::NAN, f32::INFINITY);
        for pp in [0.0, 1.0] {
            let y = run(&mut delay(&[(p::TIME, 1.0), (p::FEEDBACK, 95.0), (p::PING_PONG, pp), OPEN[0], OPEN[1]]), &x, &x, &[480]).0;
            assert!(y.iter().all(|v| v.abs() < 250.0));
        }
    }
}
