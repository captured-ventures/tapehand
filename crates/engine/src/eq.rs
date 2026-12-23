//! Equaliser: a low cut and a high cut, a low and a high shelf, and three bells.
//!
//! Every band is a minimum-phase second-order section (12 dB/oct cuts, Butterworth), so there is
//! no latency. A band at 0 dB and a cut at its "off" end are skipped, not run flat: with the
//! defaults the signal passes bit-exactly. The curves are the analogue ones up to about 10 kHz;
//! above that bells get narrower than their Q says, as in any bilinear design.
//!
//! Parameters are read once per block and take effect there, without smoothing (an offline
//! render sets them before it starts).
use std::sync::Arc;

use tapehand_core::{db_to_gain, AudioEffect};

use crate::dsp::{clean, fmt_db, fmt_high_cut, fmt_hz, fmt_low_cut, Bq, Coefs, Cuts};
use crate::params::{ParamBank, ParamSpec, Taper};

/// Parameter indices into [EQ_PARAMS].
pub mod p {
    pub const LOW_CUT: usize = 0;
    pub const LOW_FREQ: usize = 1;
    pub const LOW_GAIN: usize = 2;
    pub const BELL1_FREQ: usize = 3;
    pub const BELL1_GAIN: usize = 4;
    pub const BELL1_Q: usize = 5;
    pub const BELL2_FREQ: usize = 6;
    pub const BELL2_GAIN: usize = 7;
    pub const BELL2_Q: usize = 8;
    pub const BELL3_FREQ: usize = 9;
    pub const BELL3_GAIN: usize = 10;
    pub const BELL3_Q: usize = 11;
    pub const HIGH_FREQ: usize = 12;
    pub const HIGH_GAIN: usize = 13;
    pub const HIGH_CUT: usize = 14;
    pub const OUTPUT: usize = 15;
    pub const COUNT: usize = 16;
}

fn fmt_q(v: f32) -> String { format!("Q {v:.2}") }

const fn freq(id: &'static str, name: &'static str, min: f32, max: f32, default: f32) -> ParamSpec {
    ParamSpec { id, name, min, max, default, taper: Taper::Log, off_at_min: false, format: fmt_hz }
}
const fn gain(id: &'static str, name: &'static str) -> ParamSpec {
    ParamSpec { id, name, min: -18.0, max: 18.0, default: 0.0, taper: Taper::Linear, off_at_min: false, format: fmt_db }
}
const fn q(id: &'static str) -> ParamSpec {
    ParamSpec { id, name: "Q", min: 0.2, max: 12.0, default: 1.0, taper: Taper::Log, off_at_min: false, format: fmt_q }
}

pub static EQ_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "low_cut", name: "LOW CUT", min: 20.0, max: 1000.0, default: 20.0, taper: Taper::Log, off_at_min: true, format: fmt_low_cut },
    freq("low_freq", "LOW", 30.0, 1000.0, 120.0),
    gain("low_gain", "LOW"),
    freq("bell1_freq", "BELL 1", 20.0, 20_000.0, 300.0),
    gain("bell1_gain", "BELL 1"),
    q("bell1_q"),
    freq("bell2_freq", "BELL 2", 20.0, 20_000.0, 1000.0),
    gain("bell2_gain", "BELL 2"),
    q("bell2_q"),
    freq("bell3_freq", "BELL 3", 20.0, 20_000.0, 3500.0),
    gain("bell3_gain", "BELL 3"),
    q("bell3_q"),
    freq("high_freq", "HIGH", 1000.0, 18_000.0, 8000.0),
    gain("high_gain", "HIGH"),
    ParamSpec { id: "high_cut", name: "HIGH CUT", min: 1000.0, max: 20_000.0, default: 20_000.0, taper: Taper::Log, off_at_min: false, format: fmt_high_cut },
    ParamSpec { id: "output", name: "OUTPUT", min: -24.0, max: 24.0, default: 0.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
];

/// Low shelf, three bells, high shelf.
const BANDS: usize = 5;

pub struct Eq {
    params: Arc<ParamBank>,
    last_gen: u32,
    cuts: Cuts,
    cuts_on: bool,
    /// None: the band is at 0 dB.
    bands: [Option<Coefs>; BANDS],
    /// Compacted active bands (coefs, state index) so `process` skips per-sample Option checks.
    active: [(Coefs, usize); BANDS],
    active_len: usize,
    state: [[Bq; 2]; BANDS],
    out: f32,
    mono_synced: bool,
}

impl Eq {
    pub fn new(params: Arc<ParamBank>) -> Self {
        let mut s = Self {
            params,
            last_gen: 0,
            cuts: Cuts::default(),
            cuts_on: false,
            bands: [None; BANDS],
            active: [(Coefs::default(), 0); BANDS],
            active_len: 0,
            state: Default::default(),
            out: 1.0,
            mono_synced: true,
        };
        s.update();
        s
    }

    fn update(&mut self) {
        let g = self.params.generation();
        if g == self.last_gen { return; }
        self.last_gen = g;
        let v = |i: usize| self.params.get(i);
        let (low, high) = (v(p::LOW_CUT), v(p::HIGH_CUT));
        self.cuts.set(low, high);
        self.cuts_on = low > crate::dsp::LOW_CUT_OFF_HZ || high < crate::dsp::HIGH_CUT_OFF_HZ;
        let bell = |f: usize| (v(f + 1) != 0.0).then(|| Coefs::peak(v(f) as f64, v(f + 2) as f64, v(f + 1) as f64));
        let new = [
            (v(p::LOW_GAIN) != 0.0).then(|| Coefs::low_shelf(v(p::LOW_FREQ) as f64, v(p::LOW_GAIN) as f64)),
            bell(p::BELL1_FREQ),
            bell(p::BELL2_FREQ),
            bell(p::BELL3_FREQ),
            (v(p::HIGH_GAIN) != 0.0).then(|| Coefs::high_shelf(v(p::HIGH_FREQ) as f64, v(p::HIGH_GAIN) as f64)),
        ];
        for (b, st) in self.bands.iter().zip(self.state.iter_mut()) {
            if b.is_none() { *st = Default::default(); }
        }
        self.bands = new;
        self.active_len = 0;
        for (idx, b) in self.bands.iter().enumerate() {
            if let Some(c) = b {
                self.active[self.active_len] = (*c, idx);
                self.active_len += 1;
            }
        }
        self.out = db_to_gain(v(p::OUTPUT));
    }

    fn process_channel(&mut self, ch: usize, x: &mut [f32]) {
        const CHUNK: usize = tapehand_core::BLOCK_FRAMES;
        let mut buf = [0.0f64; CHUNK];
        for chunk in x.chunks_mut(CHUNK) {
            let k = chunk.len();
            let b = &mut buf[..k];
            for (dst, &s) in b.iter_mut().zip(chunk.iter()) { *dst = clean(s) as f64; }
            if self.cuts_on { self.cuts.run_slice(ch, b); }
            for &(c, idx) in &self.active[..self.active_len] {
                self.state[idx][ch].run_slice(&c, b);
            }
            if self.out == 1.0 {
                for (dst, &y) in chunk.iter_mut().zip(b.iter()) { *dst = y as f32; }
            } else {
                let out = self.out;
                for (dst, &y) in chunk.iter_mut().zip(b.iter()) { *dst = y as f32 * out; }
            }
        }
    }
}

impl AudioEffect for Eq {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.update();
        if !self.cuts_on && self.out == 1.0 && self.active_len == 0 { return; }
        let n = left.len().min(right.len());
        let is_mono = self.mono_synced
            && left[..n].iter().zip(&right[..n]).all(|(a, b)| a.to_bits() == b.to_bits());
        if is_mono {
            self.process_channel(0, &mut left[..n]);
            right[..n].copy_from_slice(&left[..n]);
        } else {
            if self.mono_synced {
                self.cuts.sync_mono();
                for st in &mut self.state { st[1] = st[0]; }
                self.mono_synced = false;
            }
            self.process_channel(0, &mut left[..n]);
            self.process_channel(1, &mut right[..n]);
        }
        self.cuts.flush();
        for b in self.state.iter_mut().flatten() { b.flush(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testing::*;

    fn eq(set: &[(usize, f32)]) -> Eq {
        let b = ParamBank::new(&EQ_PARAMS);
        for (i, v) in set { b.set(*i, *v); }
        Eq::new(b)
    }
    /// dB a sine at `f` changes by, once settled.
    fn gain_at(set: &[(usize, f32)], f: f64) -> f64 {
        let x = sine(f, 0.1, 96_000);
        let (l, r) = run(&mut eq(set), &x, &x, &[480]);
        assert!(l == r);
        20.0 * (level_at(&l[48_000..], f) / level_at(&x[48_000..], f)).log10()
    }

    #[test]
    fn flat_is_bit_exact_and_bands_do_what_they_say() {
        let x = noise(1, 0.7, 5000);
        assert!(run(&mut eq(&[(p::BELL1_FREQ, 50.0), (p::BELL2_Q, 9.0)]), &x, &x, &[480]).0 == x, "flat");
        let set = [
            (p::LOW_FREQ, 100.0), (p::LOW_GAIN, -6.0), (p::BELL1_FREQ, 400.0), (p::BELL1_GAIN, 9.0), (p::BELL1_Q, 4.0),
            (p::BELL2_FREQ, 2500.0), (p::BELL2_GAIN, -9.0), (p::BELL2_Q, 4.0), (p::HIGH_FREQ, 9000.0), (p::HIGH_GAIN, 4.0), (p::OUTPUT, 1.0),
        ];
        for (f, want) in [(25.0, -5.0), (400.0, 10.0), (1000.0, 1.0), (2500.0, -8.0), (18_000.0, 5.0)] {
            let got = gain_at(&set, f);
            assert!((got - want).abs() < 0.5, "{f} Hz: {got} dB, not {want}");
        }
        assert!(gain_at(&[(p::LOW_CUT, 200.0)], 50.0) < -23.0 && gain_at(&[(p::LOW_CUT, 200.0)], 2000.0).abs() < 0.05);
        assert!(gain_at(&[(p::HIGH_CUT, 2000.0)], 8000.0) < -23.0 && gain_at(&[(p::HIGH_CUT, 2000.0)], 100.0).abs() < 0.05);
    }

    #[test]
    fn blocks_of_any_size_and_the_extremes() {
        let all: Vec<(usize, f32)> = EQ_PARAMS.iter().enumerate().map(|(i, s)| (i, if s.id == "low_cut" { 80.0 } else { s.max })).collect();
        let b = all.clone();
        assert_split_invariant(move || Box::new(eq(&b)));
        let mut x = noise(2, 1.0, 48_000);
        x[100] = f32::NAN;
        x[200] = f32::INFINITY;
        assert!(run(&mut eq(&all), &x, &x, &[480]).0.iter().all(|v| v.is_finite()));
    }
}
