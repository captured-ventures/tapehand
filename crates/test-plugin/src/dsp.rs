//! What the plugins do, whatever their format.

use std::cell::{Cell, RefCell};
use std::{ptr, slice};

/// Gain, -20..=20 dB.
pub const GAIN: u32 = 48;
/// Look-ahead, 0..=1000 samples.
pub const LOOKAHEAD: u32 = 7;
/// What it does wrong ([FAULTS]).
pub const FAULT: u32 = 1000;
/// Read-only and hidden ones, which a host should not offer.
pub const METER: u32 = 2000;
pub const HIDDEN: u32 = 2001;

pub const FAULTS: [&str; 6] = ["None", "Crash", "Hang", "Print", "Fail", "NaN"];
/// Gain, look-ahead, fault, 0..=1.
pub const DEFAULTS: [f64; 3] = [0.5, 0.0, 0.0];
pub const MAX_LOOKAHEAD: f64 = 1000.0;
pub const TAIL: u32 = 9600;

pub fn slot(id: u32) -> Option<usize> {
    match id { GAIN => Some(0), LOOKAHEAD => Some(1), FAULT => Some(2), _ => None }
}

/// Values 0..=1 in the units they are in.
pub fn plain(v: [f64; 3]) -> [f64; 3] { [v[0] * 40.0 - 20.0, v[1] * MAX_LOOKAHEAD, (v[2] * (FAULTS.len() - 1) as f64).round()] }

#[derive(Clone, Copy, PartialEq)]
pub enum Shape { Stereo, Mono, Synth }

pub struct Dsp {
    /// Gain in dB, look-ahead in samples, number of the fault.
    pub values: Cell<[f64; 3]>,
    /// Look-ahead lines, taken up at activation.
    lines: RefCell<[Vec<f32>; 2]>,
    at: Cell<usize>,
    /// The gain now: it glides from 0 dB at each activation, and to a new value, so one that
    /// arrives late is heard.
    gain: Cell<f32>,
    /// It has processed nothing yet.
    cold: Cell<bool>,
}

impl Default for Dsp {
    fn default() -> Self { Self { values: Cell::new(plain(DEFAULTS)), lines: RefCell::default(), at: Cell::new(0), gain: Cell::new(1.0), cold: Cell::new(true) } }
}

impl Dsp {
    pub fn activate(&self) {
        let n = self.values.get()[1].round() as usize;
        *self.lines.borrow_mut() = [vec![0.0; n], vec![0.0; n]];
        self.at.set(0);
        self.gain.set(1.0);
    }

    pub fn latency(&self) -> u32 { self.lines.borrow()[0].len() as u32 }

    /// One block; false: it failed.
    ///
    /// # Safety
    /// Every pointer is to `n` samples.
    pub unsafe fn process(&self, ins: &[*mut f32], outs: &[*mut f32], n: usize) -> bool {
        let warm = !self.cold.replace(false);
        let sound = ins.iter().any(|x| slice::from_raw_parts(*x, n).iter().any(|v| *v != 0.0));
        let fault = FAULTS[self.values.get()[2] as usize];
        match fault {
            _ if !sound => {}
            "Crash" => ptr::write_volatile(8 as *mut u32, 1),
            "Hang" => loop { std::thread::sleep(std::time::Duration::from_secs(1)) },
            "Print" => println!("Loading preset bank..."),
            "Fail" => return false,
            _ => {}
        }
        let mut lines = self.lines.borrow_mut();
        let (len, target) = (lines[0].len(), 10f32.powf(self.values.get()[0] as f32 / 20.0));
        for s in 0..n {
            // the last bit in one step: in f32 the glide stops short of its target
            let left = target - self.gain.get();
            let g = if left.abs() < 1e-4 { target } else { self.gain.get() + left * 0.001 };
            self.gain.set(g);
            for (c, (x, y)) in ins.iter().zip(outs).enumerate() {
                let mut v = *x.add(s);
                if len > 0 { std::mem::swap(&mut v, &mut lines[c][self.at.get()]); }
                *y.add(s) = if fault == "NaN" && sound { f32::NAN } else if warm { v * g } else { 0.0 };
            }
            if len > 0 { self.at.set((self.at.get() + 1) % len); }
        }
        true
    }
}
