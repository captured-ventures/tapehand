//! Ripple edits for tapehand: cut lists, the output/source sample mapping, and
//! equal-power crossfaded joins.
//!
//! This crate is pure: no engine, no I/O, and every function is deterministic
//! and total (no panics for any input, including hostile cut lists). It does
//! allocate (normalization, the join list, the output buffer): it is meant to
//! run once per track before rendering, not in the per-block DSP path.
//!
//! # Times
//!
//! All times are **integer source samples at 48 kHz** ([`SAMPLE_RATE`]), as in
//! the project file (spec §6.3). A [`Cut`] `[start, end)` removes the source
//! samples `start, start + 1, …, end − 1`. [`ms_to_samples`] converts a duration
//! in milliseconds (used only for the crossfade length) to samples.
//!
//! # Where edits apply
//!
//! Edits are applied to **each track's source buffer before any DSP** (spec
//! §6.2): the removed regions never reach filters, dynamics or meters, so their
//! state never sees removed audio. Edits are **ripple** edits: the same
//! [`EditList`] applies to every track, so the tracks stay aligned after the
//! cut. Each track is clipped to its own length: a cut (or the part of a cut)
//! past the end of a shorter track removes nothing from that track.
//!
//! # Normalization
//!
//! [`normalize`] turns an arbitrary cut list into a canonical one: empty or
//! inverted cuts (`start >= end`) are dropped, the rest are sorted by start, and
//! overlapping **or adjacent** cuts (`next.start <= cur.end`) are merged. The
//! result is sorted, every cut is non-empty, and consecutive cuts are separated
//! by at least one kept sample (`cur.end < next.start`). Normalization is
//! idempotent. [`EditList`] holds a normalized list; its constructor
//! normalizes, so the invariant holds by construction.
//!
//! # Mapping
//!
//! Removing the cuts leaves the kept samples in order. Output (post-edit)
//! sample `o` is the `o`-th kept source sample: [`EditList::out_to_src`]. The
//! mapping is strictly increasing (until it saturates at `u64::MAX`, see that
//! method). [`EditList::src_to_out`] is its inverse on kept samples and returns
//! `None` for a sample inside a cut. For a source of `len` samples the output
//! has [`EditList::output_len`] `= len − removed(len)` samples, where
//! [`EditList::removed`] is the sum of the cut lengths clipped to `[0, len)`.
//!
//! # Crossfades at joins
//!
//! A hard splice of two unrelated waveforms clicks, so each join gets a short
//! equal-power crossfade (default [`DEFAULT_CROSSFADE_MS`] = 10 ms = 480
//! samples). The rules:
//!
//! - **The output length never changes.** It is exactly `len − Σ removed`,
//!   with or without crossfades: the fade uses "handles" taken from inside
//!   the removed region instead of overlapping the kept audio.
//! - **A join exists only where there is kept audio on both sides** of the cut
//!   inside `[0, len)`, i.e. `start > 0 && end < len`. A cut starting at 0 has
//!   no join (the output simply starts at `cut.end`), nor does a cut reaching
//!   `len` or beyond (the output simply ends at `cut.start`). Cuts entirely
//!   past `len` remove nothing for that source.
//! - **Shape.** For the cut `[a, b)` whose post-cut audio starts at output
//!   sample `j`, with half-width `h`, for `k` in `−h..h`:
//!
//!   `out[j + k] = x[a + k]·cos θ + x[b + k]·sin θ`, with
//!   `θ = (π/2)·(k + h + 0.5)/(2h)`
//!
//!   computed in `f64` and rounded once to `f32`. For `k < 0`, `x[a + k]` is
//!   the kept audio before the cut and `x[b + k]` is the cut's tail handle; for
//!   `k ≥ 0`, `x[a + k]` is the cut's head handle and `x[b + k]` is the kept
//!   audio after it. The fade is centred on the join and nothing outside
//!   `[j − h, j + h)` differs from a hard cut. `θ` runs from just above 0 to
//!   just below π/2 in steps of `π/(4h)`; the half-sample offset makes the
//!   fade symmetric about the join.
//! - **Half-width.** `crossfade` is the full requested fade length in samples
//!   and `h = min(⌊crossfade/2⌋, cut length, ⌊kept run before/2⌋, ⌊kept run
//!   after/2⌋)`, where the kept runs are measured between the neighbouring
//!   cuts (or 0 / `len`). So a cut shorter than the crossfade gets a shorter
//!   crossfade (both handles stay inside the cut), and neighbouring fades
//!   never overlap. An odd `crossfade` rounds down to the even length `2h`.
//!   `h == 0` is a hard join (it is still reported by [`EditList::joins`]).
//!   With `crossfade == 0` every join is hard and
//!   `apply(x, 0)[o] == x[out_to_src(o)]` exactly.
//! - **Level.** Equal-power gains satisfy `cos²θ + sin²θ = 1`, so uncorrelated
//!   material keeps its power through the fade. Correlated material (the same
//!   signal on both sides, e.g. DC or a steady tone in phase) sums to
//!   `cos θ + sin θ ≤ √2`, a bump of up to +3 dB at the centre. That is the
//!   standard trade-off: an equal-gain fade (`(1 − t) + t = 1`) would avoid the
//!   bump but dip by up to −3 dB on uncorrelated material, which is the common
//!   case at an edit.
//!
//! # Clips
//!
//! A track can be built from placed, trimmed and looped parts of audio files before the edits
//! apply: see [`clips`].
//!
//! # Overflow
//!
//! Sample positions are `u64`; arithmetic that could overflow saturates at
//! `u64::MAX` instead of panicking (see [`EditList::out_to_src`]). Buffers in
//! [`EditList::apply`] are bounded by memory, so their arithmetic cannot
//! overflow.

use std::f64::consts::FRAC_PI_2;

pub mod clips;

/// The fixed project sample rate (spec §6.3).
pub const SAMPLE_RATE: u32 = 48_000;

/// The default full crossfade length at a join, in milliseconds (spec §6.2).
pub const DEFAULT_CROSSFADE_MS: f64 = 10.0;

/// Milliseconds to samples at 48 kHz, rounded to nearest (halves away from
/// zero). Negative, zero and non-finite inputs give 0; values too large for
/// `usize` saturate at `usize::MAX`.
pub fn ms_to_samples(ms: f64) -> usize {
    if !ms.is_finite() || ms <= 0.0 {
        return 0;
    }
    // `as` saturates for finite values beyond usize::MAX.
    (ms * f64::from(SAMPLE_RATE) / 1000.0).round() as usize
}

/// A ripple cut: source samples `[start, end)` are removed. Integer samples at
/// 48 kHz. A cut with `start >= end` is empty and is dropped by [`normalize`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cut {
    pub start: u64,
    pub end: u64,
}

impl Cut {
    pub const fn new(start: u64, end: u64) -> Self {
        Cut { start, end }
    }

    /// Number of samples removed (0 for an empty or inverted cut).
    pub const fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// True if the cut removes nothing (`start >= end`).
    pub const fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// True if `src` lies inside the cut.
    pub const fn contains(&self, src: u64) -> bool {
        self.start <= src && src < self.end
    }

    /// Length of `self ∩ [0, len)`.
    pub fn clipped_len(&self, len: u64) -> u64 {
        self.end.min(len).saturating_sub(self.start.min(len))
    }
}

/// Sort by start, merge overlapping **or adjacent** cuts (`next.start <=
/// cur.end`), drop empty ones (`start >= end`).
///
/// Idempotent. The result is sorted, every cut is non-empty, and consecutive
/// cuts are separated by at least one kept sample (`cur.end < next.start`).
pub fn normalize(cuts: &[Cut]) -> Vec<Cut> {
    let mut v: Vec<Cut> = cuts.iter().copied().filter(|c| !c.is_empty()).collect();
    v.sort_unstable();
    let mut out: Vec<Cut> = Vec::with_capacity(v.len());
    for c in v {
        match out.last_mut() {
            Some(cur) if c.start <= cur.end => cur.end = cur.end.max(c.end),
            _ => out.push(c),
        }
    }
    out
}

/// A join: the place in the output where kept audio before a cut meets kept
/// audio after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Join {
    /// Output sample where the post-cut audio starts (the first sample that
    /// a hard cut would take from `cut.end`).
    pub out: u64,
    /// The cut that was removed here.
    pub cut: Cut,
    /// Crossfade half-width actually used: the fade covers output samples
    /// `[out − half, out + half)`. 0 means a hard join.
    pub half: usize,
}

/// A normalized cut list (the invariant holds by construction).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditList {
    cuts: Vec<Cut>,
}

impl EditList {
    /// Build from any cut list; the cuts are normalized (see [`normalize`]).
    pub fn new(cuts: &[Cut]) -> Self {
        EditList {
            cuts: normalize(cuts),
        }
    }

    /// The normalized cuts.
    pub fn cuts(&self) -> &[Cut] {
        &self.cuts
    }

    /// True if there are no cuts.
    pub fn is_empty(&self) -> bool {
        self.cuts.is_empty()
    }

    /// Samples removed from a source of `len` samples: `Σ |cut ∩ [0, len)|`.
    pub fn removed(&self, len: u64) -> u64 {
        // Disjoint and clipped to [0, len), so the sum is ≤ len.
        self.cuts.iter().map(|c| c.clipped_len(len)).sum()
    }

    /// `len − removed(len)`.
    pub fn output_len(&self, len: u64) -> u64 {
        len - self.removed(len)
    }

    /// Output (post-edit) sample → source sample: the source index of the
    /// `out`-th kept sample.
    ///
    /// Defined for every `u64`, independent of any source length (past the end
    /// of a source it keeps counting kept samples). Strictly increasing as long
    /// as the result does not overflow; if it would exceed `u64::MAX` it
    /// saturates at `u64::MAX` (which is then not a meaningful position).
    pub fn out_to_src(&self, out: u64) -> u64 {
        let mut src = out;
        for c in &self.cuts {
            if c.start <= src {
                src = src.saturating_add(c.len());
            } else {
                break;
            }
        }
        src
    }

    /// Source sample → output sample, `None` if it falls inside a cut.
    pub fn src_to_out(&self, src: u64) -> Option<u64> {
        let mut removed = 0u64;
        for c in &self.cuts {
            if src < c.start {
                break;
            }
            if src < c.end {
                return None;
            }
            removed += c.len();
        }
        Some(src - removed)
    }

    /// The joins for a source of `len` samples, in output order, with the
    /// half-width a fade of `crossfade` samples (full length) gets at each.
    ///
    /// Only cuts with kept audio on both sides inside `[0, len)` produce a
    /// join (`start > 0 && end < len`). See the crate docs for the half-width
    /// rule.
    pub fn joins(&self, len: u64, crossfade: usize) -> Vec<Join> {
        let want = (crossfade / 2) as u64;
        let mut joins = Vec::new();
        let mut removed_before = 0u64; // Σ lengths of earlier cuts (all inside [0, len) here)
        let mut prev_end = 0u64; // end of the previous cut, or 0
        for (i, c) in self.cuts.iter().enumerate() {
            if c.start >= len {
                break;
            }
            if c.start > 0 && c.end < len {
                let next_start = self.cuts.get(i + 1).map_or(len, |n| n.start.min(len));
                let run_before = c.start - prev_end;
                let run_after = next_start - c.end;
                let half = want.min(c.len()).min(run_before / 2).min(run_after / 2);
                joins.push(Join {
                    out: c.start - removed_before,
                    cut: *c,
                    // half ≤ crossfade / 2, so it fits in usize.
                    half: half as usize,
                });
            }
            removed_before += c.clipped_len(len);
            prev_end = c.end;
        }
        joins
    }

    /// Apply to one plane (mono channel) of audio: remove the cuts, then
    /// crossfade each join (see the crate docs). `crossfade` is the full fade
    /// length in samples, e.g. `ms_to_samples(DEFAULT_CROSSFADE_MS)`.
    ///
    /// The output length is exactly `output_len(x.len())`. Pure and
    /// deterministic.
    pub fn apply(&self, x: &[f32], crossfade: usize) -> Vec<f32> {
        let len = x.len() as u64;
        let mut out = Vec::with_capacity(self.output_len(len) as usize);
        // Hard cut: gather the kept runs.
        let mut pos = 0usize;
        for c in &self.cuts {
            if c.start >= len {
                break;
            }
            let s = c.start as usize; // < len
            out.extend_from_slice(&x[pos..s]);
            pos = c.end.min(len) as usize;
        }
        out.extend_from_slice(&x[pos..]);

        // Crossfades: overwrite [j − h, j + h), reading only from x. The
        // regions are disjoint, so the order does not matter. Cache the trig
        // table for the nominal half-width so many cuts don't recompute sin/cos.
        let joins = self.joins(len, crossfade);
        let nominal_h = crossfade / 2;
        let cached: Vec<(f64, f64)> = if joins.iter().any(|j| j.half == nominal_h && nominal_h > 0) {
            (0..2 * nominal_h).map(|i| equal_power_gains(i, nominal_h)).collect()
        } else {
            Vec::new()
        };
        for jn in joins {
            let h = jn.half;
            if h == 0 {
                continue;
            }
            let j = jn.out as usize;
            let a = jn.cut.start as usize;
            let b = jn.cut.end as usize;
            // h ≤ run before ⇒ a − h ≥ 0; h ≤ cut length ⇒ a + h ≤ b and
            // b − h ≥ a; h ≤ run after ⇒ b + h ≤ len; h ≤ output run before
            // ⇒ j − h ≥ 0.
            for i in 0..2 * h {
                let (g_out, g_in) = if h == nominal_h { cached[i] } else { equal_power_gains(i, h) };
                let y = f64::from(x[a - h + i]) * g_out + f64::from(x[b - h + i]) * g_in;
                out[j - h + i] = y as f32;
            }
        }
        out
    }

    /// Like [`EditList::apply`], but mutates `x` in place without allocating a second full buffer.
    /// Produces bit-for-bit identical samples to [`EditList::apply`].
    pub fn apply_in_place(&self, x: &mut Vec<f32>, crossfade: usize) {
        if self.cuts.is_empty() { return; }
        let len = x.len() as u64;
        // Step 1: blend each join into its kept boundary slices [a - h..a) and [b..b + h).
        // Because h <= min(cut_len, run_before/2, run_after/2), all written boundary slices are
        // strictly outside every cut [a..b) and disjoint across joins, so the handles inside each
        // cut remain untouched while every join reads them.
        let joins = self.joins(len, crossfade);
        let nominal_h = crossfade / 2;
        let cached: Vec<(f64, f64)> = if joins.iter().any(|j| j.half == nominal_h && nominal_h > 0) {
            (0..2 * nominal_h).map(|i| equal_power_gains(i, nominal_h)).collect()
        } else {
            Vec::new()
        };
        for jn in joins {
            let h = jn.half;
            if h == 0 { continue; }
            let a = jn.cut.start as usize;
            let b = jn.cut.end as usize;
            for i in 0..h {
                let (g_out, g_in) = if h == nominal_h { cached[i] } else { equal_power_gains(i, h) };
                x[a - h + i] = (f64::from(x[a - h + i]) * g_out + f64::from(x[b - h + i]) * g_in) as f32;
            }
            for m in 0..h {
                let (g_out, g_in) = if h == nominal_h { cached[h + m] } else { equal_power_gains(h + m, h) };
                x[b + m] = (f64::from(x[a + m]) * g_out + f64::from(x[b + m]) * g_in) as f32;
            }
        }
        // Step 2: compact kept runs leftward in place.
        let mut dst = 0usize;
        let mut pos = 0usize;
        for c in &self.cuts {
            if c.start >= len { break; }
            let s = c.start as usize;
            if dst != pos { x.copy_within(pos..s, dst); }
            dst += s - pos;
            pos = c.end.min(len) as usize;
        }
        let total = x.len();
        if dst != pos { x.copy_within(pos..total, dst); }
        dst += total - pos;
        x.truncate(dst);
    }
}

/// The equal-power gains `(cos θ, sin θ)` at fade index `i` in `0..2h`
/// (`i = k + h`), with `θ = (π/2)·(i + 0.5)/(2h)`.
fn equal_power_gains(i: usize, h: usize) -> (f64, f64) {
    let theta = FRAC_PI_2 * (i as f64 + 0.5) / (2 * h) as f64;
    (theta.cos(), theta.sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = SAMPLE_RATE as u64;

    fn cuts(v: &[(u64, u64)]) -> Vec<Cut> {
        v.iter().map(|&(s, e)| Cut::new(s, e)).collect()
    }

    #[test]
    fn ms_conversion() {
        assert_eq!(ms_to_samples(DEFAULT_CROSSFADE_MS), 480);
        assert_eq!(ms_to_samples(1000.0), 48_000);
        assert_eq!(ms_to_samples(0.01), 0); // 0.48 rounds down
        assert_eq!(ms_to_samples(1.0 / 96.0), 1); // exactly 0.5 rounds up
        assert_eq!(ms_to_samples(0.0), 0);
        assert_eq!(ms_to_samples(-5.0), 0);
        assert_eq!(ms_to_samples(f64::NAN), 0);
        assert_eq!(ms_to_samples(f64::INFINITY), 0);
        assert_eq!(ms_to_samples(f64::NEG_INFINITY), 0);
        assert_eq!(ms_to_samples(f64::MAX), usize::MAX);
    }

    #[test]
    fn normalize_merges_sorts_and_drops() {
        let n = normalize(&cuts(&[
            (50, 60),
            (10, 20),
            (20, 30),
            (5, 5),
            (9, 3),
            (25, 40),
            (61, 62),
        ]));
        assert_eq!(n, cuts(&[(10, 40), (50, 60), (61, 62)]));
        assert_eq!(normalize(&n), n);
        assert!(normalize(&[]).is_empty());
    }

    #[test]
    fn one_second_cut_from_three_seconds() {
        let e = EditList::new(&[Cut::new(S, 2 * S)]);
        let x: Vec<f32> = (0..3 * S).map(|i| i as f32).collect();
        assert_eq!(e.removed(3 * S), S);
        assert_eq!(e.output_len(3 * S), 2 * S);
        for cf in [0, 480, 481, 10_000] {
            assert_eq!(e.apply(&x, cf).len() as u64, 2 * S);
        }
        assert_eq!(e.out_to_src(S - 1), S - 1);
        assert_eq!(e.out_to_src(S), 2 * S);
        assert_eq!(e.src_to_out(2 * S), Some(S));
        assert_eq!(e.src_to_out(S), None);
        assert_eq!(e.src_to_out(2 * S - 1), None);
        let j = e.joins(3 * S, 480);
        assert_eq!(
            j,
            vec![Join {
                out: S,
                cut: Cut::new(S, 2 * S),
                half: 240
            }]
        );
        // Odd crossfade rounds down.
        assert_eq!(e.joins(3 * S, 481)[0].half, 240);
        // Hard cut is a pure gather.
        let y = e.apply(&x, 0);
        assert_eq!(y[(S - 1) as usize], (S - 1) as f32);
        assert_eq!(y[S as usize], (2 * S) as f32);
    }

    #[test]
    fn cuts_at_the_edges_have_no_join() {
        let len = 1000;
        let x: Vec<f32> = (0..len).map(|i| i as f32).collect();
        // Start.
        let e = EditList::new(&[Cut::new(0, 100)]);
        assert!(e.joins(len as u64, 480).is_empty());
        let y = e.apply(&x, 480);
        assert_eq!(y, x[100..].to_vec());
        // End (exactly len, and beyond).
        for end in [len as u64, 5000] {
            let e = EditList::new(&[Cut::new(900, end)]);
            assert!(e.joins(len as u64, 480).is_empty());
            assert_eq!(e.apply(&x, 480), x[..900].to_vec());
        }
        // Entirely past the end removes nothing.
        let e = EditList::new(&[Cut::new(2000, 3000)]);
        assert_eq!(e.removed(len as u64), 0);
        assert!(e.joins(len as u64, 480).is_empty());
        assert_eq!(e.apply(&x, 480), x);
        // Ends one sample before len: one kept sample after it, a join with h = 0.
        let e = EditList::new(&[Cut::new(500, 999)]);
        let j = e.joins(len as u64, 480);
        assert_eq!(
            j,
            vec![Join {
                out: 500,
                cut: Cut::new(500, 999),
                half: 0
            }]
        );
    }

    #[test]
    fn short_cut_gets_short_crossfade() {
        let e = EditList::new(&[Cut::new(10_000, 10_100)]); // 100 samples < 240
        let j = e.joins(20_000, 480);
        assert_eq!(j[0].half, 100);
        let e = EditList::new(&[Cut::new(10_000, 10_001)]);
        assert_eq!(e.joins(20_000, 480)[0].half, 1);
    }

    #[test]
    fn neighbouring_joins_do_not_overlap() {
        // Kept runs: [0,1000) 1000, [2000,2100) 100, [3000,3301) 301, [4000,5000) 1000.
        let e = EditList::new(&cuts(&[(1000, 2000), (2100, 3000), (3301, 4000)]));
        let j = e.joins(5000, 480);
        let halves: Vec<usize> = j.iter().map(|j| j.half).collect();
        assert_eq!(halves, vec![50, 50, 150]);
        let outs: Vec<u64> = j.iter().map(|j| j.out).collect();
        assert_eq!(outs, vec![1000, 1100, 1401]);
        for w in j.windows(2) {
            assert!(w[0].out + w[0].half as u64 <= w[1].out - w[1].half as u64);
        }
    }

    #[test]
    fn dc_through_a_join_bumps_by_cos_plus_sin() {
        let c = 0.5f32;
        let x = vec![c; 30_000];
        let e = EditList::new(&[Cut::new(10_000, 20_000)]);
        let h = 240usize;
        let y = e.apply(&x, 2 * h);
        let j = 10_000usize;
        let mut peak = 0f64;
        for i in 0..2 * h {
            let theta = FRAC_PI_2 * (i as f64 + 0.5) / (2 * h) as f64;
            let expect = (f64::from(c) * theta.cos() + f64::from(c) * theta.sin()) as f32;
            assert_eq!(y[j - h + i], expect, "i = {i}");
            peak = peak.max(f64::from(y[j - h + i]));
        }
        // Centre (k = −1 and k = 0): cos θ + sin θ = √2·cos(π/(8h)), just under √2.
        let centre = std::f64::consts::SQRT_2 * (std::f64::consts::PI / (8.0 * h as f64)).cos();
        assert!((f64::from(y[j - 1]) - f64::from(c) * centre).abs() < 1e-7);
        assert!((f64::from(y[j]) - f64::from(c) * centre).abs() < 1e-7);
        assert!(peak <= f64::from(c) * std::f64::consts::SQRT_2);
        assert!(peak > f64::from(c) * 1.414);
        // The ends of the fade are back at (almost) unity: cos(π/(8h)) + sin(π/(8h)).
        let edge = (std::f64::consts::PI / (8.0 * h as f64)).cos()
            + (std::f64::consts::PI / (8.0 * h as f64)).sin();
        assert!((f64::from(y[j - h]) - f64::from(c) * edge).abs() < 1e-7);
        // Outside the fade: untouched.
        assert_eq!(y[j - h - 1], c);
        assert_eq!(y[j + h], c);
    }

    #[test]
    fn ramp_through_a_join_matches_the_formula() {
        // Asymmetric input pins the fade direction and both handle indices.
        let x: Vec<f32> = (0..100).map(|n| n as f32).collect();
        let (a, b) = (40i64, 60i64);
        let e = EditList::new(&[Cut::new(a as u64, b as u64)]);
        let jn = e.joins(100, 8);
        assert_eq!(jn.len(), 1);
        let h = jn[0].half as i64;
        assert_eq!(h, 4);
        let j = jn[0].out as i64;
        assert_eq!(j, a);
        let y = e.apply(&x, 8);
        for k in -h..h {
            // θ = (π/2)·(k + h + 0.5)/(2h)
            let theta = FRAC_PI_2 * ((k + h) as f64 + 0.5) / (2 * h) as f64;
            let before = f64::from(x[(a + k) as usize]);
            let after = f64::from(x[(b + k) as usize]);
            let expect = (before * theta.cos() + after * theta.sin()) as f32;
            assert_eq!(y[(j + k) as usize].to_bits(), expect.to_bits(), "k = {k}");
        }
        // First fade sample is mostly the pre-cut audio, last mostly the post-cut audio.
        let (first, last) = (y[(j - h) as usize], y[(j + h - 1) as usize]);
        assert!((first - x[(a - h) as usize]).abs() < (first - x[(b - h) as usize]).abs());
        assert!((last - x[(b + h - 1) as usize]).abs() < (last - x[(a + h - 1) as usize]).abs());
        assert_eq!(y[(j - h - 1) as usize], x[(a - h - 1) as usize]);
        assert_eq!(y[(j + h) as usize], x[(b + h) as usize]);
    }

    #[test]
    fn hostile_values_do_not_panic() {
        let m = u64::MAX;
        let e = EditList::new(&cuts(&[(m - 1, m), (0, m - 3), (5, 2), (m, m)]));
        assert_eq!(e.cuts(), &cuts(&[(0, m - 3), (m - 1, m)])[..]);
        assert_eq!(e.out_to_src(0), m - 3);
        assert_eq!(e.out_to_src(1), m - 2);
        assert_eq!(e.out_to_src(2), m); // saturated
        assert_eq!(e.out_to_src(m), m);
        assert_eq!(e.src_to_out(m - 2), Some(1));
        assert_eq!(e.src_to_out(m - 1), None);
        assert_eq!(e.src_to_out(m), Some(2));
        assert_eq!(e.removed(m), m - 3 + 1);
        assert_eq!(e.removed(0), 0);
        assert!(e.joins(m, usize::MAX).len() <= 1);
        assert!(e.apply(&[1.0; 10], usize::MAX).is_empty());
        let e = EditList::new(&[Cut::new(3, 5)]);
        assert_eq!(e.apply(&[], usize::MAX), Vec::<f32>::new());
        assert_eq!(e.joins(0, 480), vec![]);
    }

    #[test]
    fn apply_in_place_is_bit_identical_to_apply() {
        let x: Vec<f32> = (0..5000).map(|i| ((i as f64) * 0.137).sin() as f32).collect();
        let cases = [
            vec![Cut::new(1000, 2000)],
            vec![Cut::new(0, 100), Cut::new(1000, 1050), Cut::new(1100, 1200), Cut::new(4800, 5500)],
            vec![Cut::new(1000, 2000), Cut::new(2100, 3000), Cut::new(3301, 4000)],
            vec![Cut::new(0, 5000)],
            vec![Cut::new(6000, 7000)],
        ];
        for c in cases {
            let e = EditList::new(&c);
            for cf in [0, 1, 8, 480, 10_000] {
                let want = e.apply(&x, cf);
                let mut got = x.clone();
                e.apply_in_place(&mut got, cf);
                assert_eq!(got.len(), want.len());
                for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                    assert_eq!(a.to_bits(), b.to_bits(), "cf={cf} i={i}");
                }
            }
        }
    }
}
