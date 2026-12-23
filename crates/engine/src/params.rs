//! Shared parameter / meter contract for built-in processors.
//!
//! A built-in owns an `Arc<ParamBank>` (written by the UI thread, read by the DSP) and an
//! `Arc<MeterBank>` (written by the DSP, read by the UI). Both are plain atomics: no locks, no
//! allocation on the audio thread. The DSP polls [ParamBank::generation] once per block and only
//! recomputes coefficients when it changed.
//!
//! Persistence: [ParamBank::to_bytes] / [ParamBank::load_bytes] serialize values keyed by the
//! stable [ParamSpec::id] (unknown ids ignored, missing ids keep their default), so params can be
//! added later without breaking saved sessions.
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::AtomicF32;

/// How a knob maps its 0..1 travel to the value range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taper {
    Linear,
    /// Geometric (min must be > 0), e.g. frequencies.
    Log,
    /// On/off switch: 0.0 or 1.0.
    Toggle,
}

/// Static description of one parameter. `value` is always in the param's own units
/// (dial position 0..10, Hz, dB, ratio...); `format` renders the real-unit readout.
#[derive(Clone, Copy)]
pub struct ParamSpec {
    /// Stable persistence key. Never rename.
    pub id: &'static str,
    /// Panel label, e.g. "DRIVE".
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub taper: Taper,
    /// When true, value == min shows "OFF" and disables the section.
    pub off_at_min: bool,
    /// Real-unit readout for the UI (UI thread only; may allocate).
    pub format: fn(f32) -> String,
}

impl ParamSpec {
    pub fn clamp(&self, v: f32) -> f32 {
        if !v.is_finite() { return self.default; }
        v.clamp(self.min, self.max)
    }
    /// Knob travel 0..1 -> value.
    pub fn from_norm(&self, n: f32) -> f32 {
        let n = n.clamp(0.0, 1.0);
        match self.taper {
            Taper::Linear => self.min + n * (self.max - self.min),
            Taper::Log => self.min * (self.max / self.min).powf(n),
            Taper::Toggle => if n >= 0.5 { 1.0 } else { 0.0 },
        }
    }
    /// Value -> knob travel 0..1.
    pub fn to_norm(&self, v: f32) -> f32 {
        let v = self.clamp(v);
        match self.taper {
            Taper::Linear => if self.max > self.min { (v - self.min) / (self.max - self.min) } else { 0.0 },
            Taper::Log => (v / self.min).ln() / (self.max / self.min).ln(),
            Taper::Toggle => if v >= 0.5 { 1.0 } else { 0.0 },
        }
    }
    pub fn is_off(&self, v: f32) -> bool { self.off_at_min && v <= self.min }
}

/// Lock-free parameter values for one processor instance.
pub struct ParamBank {
    specs: &'static [ParamSpec],
    values: Box<[AtomicF32]>,
    generation: AtomicU32,
}

const STATE_VERSION: u16 = 1;

impl ParamBank {
    pub fn new(specs: &'static [ParamSpec]) -> Arc<Self> {
        let values: Box<[AtomicF32]> = specs.iter().map(|s| { let a = AtomicF32::zero(); a.store(s.default); a }).collect();
        Arc::new(Self { specs, values, generation: AtomicU32::new(1) })
    }
    pub fn specs(&self) -> &'static [ParamSpec] { self.specs }
    #[inline]
    pub fn get(&self, i: usize) -> f32 { self.values[i].load() }
    /// Clamped store; bumps the generation counter.
    pub fn set(&self, i: usize, v: f32) {
        self.values[i].store(self.specs[i].clamp(v));
        self.generation.fetch_add(1, Ordering::Release);
    }
    pub fn reset_defaults(&self) {
        for (i, s) in self.specs.iter().enumerate() { self.values[i].store(s.default); }
        self.generation.fetch_add(1, Ordering::Release);
    }
    /// Changes whenever any value changes. DSP: compare once per block.
    #[inline]
    pub fn generation(&self) -> u32 { self.generation.load(Ordering::Acquire) }
    pub fn index_of(&self, id: &str) -> Option<usize> { self.specs.iter().position(|s| s.id == id) }

    /// `magic` (8 bytes) | version u16 LE | count u16 LE | { id_len u8, id bytes, value f32 LE }*
    pub fn to_bytes(&self, magic: &[u8; 8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.specs.len() * 24);
        out.extend_from_slice(magic);
        out.extend_from_slice(&STATE_VERSION.to_le_bytes());
        out.extend_from_slice(&(self.specs.len() as u16).to_le_bytes());
        for (i, s) in self.specs.iter().enumerate() {
            out.push(s.id.len() as u8);
            out.extend_from_slice(s.id.as_bytes());
            out.extend_from_slice(&self.get(i).to_le_bytes());
        }
        out
    }
    /// Returns false (and changes nothing) if the magic/format doesn't match.
    pub fn load_bytes(&self, magic: &[u8; 8], bytes: &[u8]) -> bool {
        let Some(rest) = bytes.strip_prefix(magic.as_slice()) else { return false };
        if rest.len() < 4 { return false; }
        let count = u16::from_le_bytes([rest[2], rest[3]]) as usize;
        let mut p = &rest[4..];
        let mut parsed = Vec::with_capacity(count);
        for _ in 0..count {
            let Some((&n, r)) = p.split_first() else { return false };
            let n = n as usize;
            if r.len() < n + 4 { return false; }
            let id = std::str::from_utf8(&r[..n]).unwrap_or("");
            let v = f32::from_le_bytes([r[n], r[n + 1], r[n + 2], r[n + 3]]);
            parsed.push((id.to_string(), v));
            p = &r[n + 4..];
        }
        for (id, v) in parsed {
            if let Some(i) = self.index_of(&id) { self.values[i].store(self.specs[i].clamp(v)); }
        }
        self.generation.fetch_add(1, Ordering::Release);
        true
    }
}

/// DSP -> UI meter values (e.g. gain reduction in dB as a positive number, peaks as linear).
pub struct MeterBank {
    names: &'static [&'static str],
    slots: Box<[AtomicF32]>,
}

impl MeterBank {
    pub fn new(names: &'static [&'static str]) -> Arc<Self> {
        Arc::new(Self { names, slots: names.iter().map(|_| AtomicF32::zero()).collect() })
    }
    pub fn names(&self) -> &'static [&'static str] { self.names }
    #[inline]
    pub fn store(&self, i: usize, v: f32) { self.slots[i].store(v) }
    /// Max-accumulate (peak-hold until the UI takes it). Non-negative values only.
    #[inline]
    pub fn max(&self, i: usize, v: f32) { self.slots[i].fetch_max_pos(v) }
    #[inline]
    pub fn load(&self, i: usize) -> f32 { self.slots[i].load() }
    #[inline]
    pub fn take(&self, i: usize) -> f32 { self.slots[i].take() }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fmt(v: f32) -> String { format!("{v:.1}") }
    static SPECS: [ParamSpec; 2] = [
        ParamSpec { id: "a", name: "A", min: 0.0, max: 10.0, default: 3.0, taper: Taper::Linear, off_at_min: true, format: fmt },
        ParamSpec { id: "f", name: "F", min: 800.0, max: 10000.0, default: 4000.0, taper: Taper::Log, off_at_min: false, format: fmt },
    ];
    #[test]
    fn roundtrip_and_taper() {
        let b = ParamBank::new(&SPECS);
        b.set(0, 7.5); b.set(1, 99999.0);
        assert_eq!(b.get(1), 10000.0);
        let bytes = b.to_bytes(b"TESTPRM1");
        let c = ParamBank::new(&SPECS);
        assert!(c.load_bytes(b"TESTPRM1", &bytes));
        assert_eq!(c.get(0), 7.5);
        assert!(!c.load_bytes(b"WRONGMAG", &bytes));
        let s = &SPECS[1];
        assert!((s.from_norm(s.to_norm(4000.0)) - 4000.0).abs() < 0.5);
    }
}
