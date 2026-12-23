//! Clips: parts of audio files placed on a track's timeline, optionally looped.
//!
//! A clip plays file samples `[from, to)` starting at timeline sample `start`. The timeline here
//! is the **pre-edit** one, the time ripple cuts are written in: a track's clips are laid out
//! first ([`mix_into`]) and the [`EditList`](crate::EditList) is applied to the result, exactly
//! as it is applied to a track that plays its whole file from 0. Clips on one track may overlap:
//! they are summed.
//!
//! # Loops
//!
//! With a [`Loop`] the clip plays from `from` up to the loop's `end`, then jumps back to the
//! loop's `start`, again and again, until exactly `length` samples have been played (the last
//! pass is cut short there). So `from < start` gives an intro that is heard once. The period is
//! exactly `end − start` samples whatever the crossfade, so a loop cut on the beat stays on the
//! beat for as long as it runs.
//!
//! # Crossfade at a seam
//!
//! At a seam the audio leading up to `end` meets the audio from `start`. The fade needs material
//! from outside the loop ("handles"): the file going on past `end`, and the file leading up to
//! `start`. For a seam at output sample `j`, over `k` in `−a..b`:
//!
//! `out[j + k] = x[end + k]·g_out + x[start + k]·g_in`
//!
//! - **Window.** `a + b` is the requested crossfade, at most one period (neighbouring fades never
//!   overlap). It is centred when both handles are long enough and shifted towards the longer one
//!   when not: `a ≤ min(start, end − from)`, `b ≤ file length − end`. A loop over the whole file
//!   has no handles, so its seam is hard (`a = b = 0`): right for a file made to loop, a click
//!   for most others.
//! - **Gains.** Equal-power gains `cos θ, sin θ` keep the level of unrelated material, but the two
//!   sides of a good loop are nearly the same music and would add up to +3 dB at each seam. The
//!   gains are therefore divided by `√(1 + ρ·sin 2θ)`, where `ρ` in `0..=1` is the measured
//!   correlation of the two sides over the window (all channels together, negative values as 0):
//!   constant power for unrelated material, constant gain for identical material.
//!
//! # Fades
//!
//! `fade_in` and `fade_out` are `sin θ` / `cos θ` ramps at the clip's own ends, so two clips
//! overlapping by their fades cross over at constant power.
//!
//! Everything is computed in `f64` and is deterministic.

use std::f64::consts::FRAC_PI_2;

/// A loop: file samples `[start, end)` repeated until the clip has played `length` samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loop {
    pub start: u64,
    pub end: u64,
    /// Length of the clip on the timeline, samples.
    pub length: u64,
    /// Requested crossfade at each seam, samples (the full length).
    pub crossfade: u64,
}

/// A clip ready to be placed: every position resolved to samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    /// Timeline sample where the clip starts.
    pub start: u64,
    /// First file sample played.
    pub from: u64,
    /// One past the last file sample played (not used by a looped clip: its loop's `end` is).
    pub to: u64,
    pub looped: Option<Loop>,
    /// Linear gain.
    pub gain: f64,
    /// Fade lengths, samples.
    pub fade_in: u64,
    pub fade_out: u64,
}

/// The seams of a looped clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seams {
    /// Seams inside the clip.
    pub count: u64,
    /// Samples between seams (the loop's length).
    pub period: u64,
    /// The crossfade used at each: samples before and after the seam (0 and 0: a hard seam).
    pub before: u64,
    pub after: u64,
}

impl Placed {
    /// Samples the clip takes on the timeline.
    pub fn len(&self) -> u64 {
        match &self.looped {
            Some(l) => l.length,
            None => self.to.saturating_sub(self.from),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One past the clip's last timeline sample.
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.len())
    }

    /// What is wrong with the clip for a file of `file_len` samples (None: it can be placed).
    pub fn problem(&self, file_len: u64) -> Option<String> {
        if self.from >= file_len {
            return Some(format!("from {} is at or past the end of the file ({file_len} samples)", self.from));
        }
        match &self.looped {
            None => {
                if self.to > file_len {
                    return Some(format!("to {} is past the end of the file ({file_len} samples)", self.to));
                }
                if self.to <= self.from {
                    return Some(format!("from {} must be before to {}", self.from, self.to));
                }
            }
            Some(l) => {
                if l.end > file_len {
                    return Some(format!("loop end {} is past the end of the file ({file_len} samples)", l.end));
                }
                if l.start >= l.end {
                    return Some(format!("loop start {} must be before loop end {}", l.start, l.end));
                }
                if self.from >= l.end {
                    return Some(format!("from {} must be before loop end {}", self.from, l.end));
                }
                if l.length == 0 {
                    return Some("loop length is 0".into());
                }
            }
        }
        if self.fade_in.saturating_add(self.fade_out) > self.len() {
            return Some(format!("the fades ({} + {} samples) are longer than the clip ({} samples)", self.fade_in, self.fade_out, self.len()));
        }
        None
    }

    /// The seams of a looped clip on a file of `file_len` samples (None: not looped, or the clip
    /// doesn't fit the file, see [`Placed::problem`]).
    pub fn seams(&self, file_len: u64) -> Option<Seams> {
        let l = self.looped.filter(|_| self.problem(file_len).is_none())?;
        let period = l.end - l.start;
        let first = l.end - self.from; // output position of the first seam
        let want = l.crossfade.min(period);
        let have_before = l.start.min(first);
        let have_after = file_len - l.end;
        let before = (want / 2).min(have_before);
        let after = (want - before).min(have_after);
        let before = (want - after).min(have_before);
        let count = if l.length > first { (l.length - first - 1) / period + 1 } else { 0 };
        Some(Seams { count, period, before, after })
    }

    /// The clip's audio: one output plane per plane of `x` (all the same length).
    /// Precondition: [`Placed::problem`] is None for that length (otherwise empty planes).
    pub fn render(&self, x: &[&[f32]]) -> Vec<Vec<f32>> {
        let file_len = x.iter().map(|p| p.len()).min().unwrap_or(0) as u64;
        if self.problem(file_len).is_some() {
            return vec![Vec::new(); x.len()];
        }
        let n = self.len() as usize;
        let from = self.from as usize;
        let mut out: Vec<Vec<f32>> = match &self.looped {
            None => x.iter().map(|p| p[from..self.to as usize].to_vec()).collect(),
            Some(l) => {
                let (ls, le) = (l.start as usize, l.end as usize);
                x.iter()
                    .map(|p| {
                        let mut o = Vec::with_capacity(n);
                        o.extend_from_slice(&p[from..le.min(from.saturating_add(n))]);
                        while o.len() < n {
                            let take = (n - o.len()).min(le - ls);
                            o.extend_from_slice(&p[ls..ls + take]);
                        }
                        o
                    })
                    .collect()
            }
        };
        if let (Some(l), Some(s)) = (&self.looped, self.seams(file_len)) {
            let gains = seam_gains(x, l, &s);
            let (ls, le) = (l.start as usize, l.end as usize);
            let (a, period) = (s.before as usize, s.period as usize);
            let first = le - from;
            // Only seams inside the clip: where it ends just before one, it ends on the loop's
            // own last samples.
            for q in 0..s.count as usize {
                let j = first + q * period;
                for (i, (g_out, g_in)) in gains.iter().enumerate() {
                    let at = j - a + i;
                    if at >= n {
                        break;
                    }
                    for (o, p) in out.iter_mut().zip(x) {
                        o[at] = (f64::from(p[le - a + i]) * g_out + f64::from(p[ls - a + i]) * g_in) as f32;
                    }
                }
            }
        }
        let (fi, fo) = (self.fade_in as usize, self.fade_out as usize);
        for o in &mut out {
            if self.gain != 1.0 {
                for v in o.iter_mut() {
                    *v = (f64::from(*v) * self.gain) as f32;
                }
            }
            for (i, v) in o[..fi].iter_mut().enumerate() {
                *v = (f64::from(*v) * ramp(i, fi).sin()) as f32;
            }
            for (i, v) in o[n - fo..].iter_mut().enumerate() {
                *v = (f64::from(*v) * ramp(i, fo).cos()) as f32;
            }
        }
        out
    }
}

/// `θ` in `(0, π/2)` at index `i` of a ramp of `n` samples.
fn ramp(i: usize, n: usize) -> f64 {
    FRAC_PI_2 * (i as f64 + 0.5) / n as f64
}

/// `(g_out, g_in)` over a seam's window (module docs).
fn seam_gains(x: &[&[f32]], l: &Loop, s: &Seams) -> Vec<(f64, f64)> {
    let w = (s.before + s.after) as usize;
    let (o, i) = ((l.end - s.before) as usize, (l.start - s.before) as usize);
    let (mut xy, mut xx, mut yy) = (0.0f64, 0.0f64, 0.0f64);
    for p in x {
        for (u, v) in p[o..o + w].iter().zip(&p[i..i + w]) {
            let (u, v) = (f64::from(*u), f64::from(*v));
            xy += u * v;
            xx += u * u;
            yy += v * v;
        }
    }
    let e = (xx * yy).sqrt();
    let rho = if e > 0.0 && e.is_finite() { (xy / e).clamp(0.0, 1.0) } else { 0.0 };
    (0..w)
        .map(|k| {
            let (sin, cos) = ramp(k, w).sin_cos();
            let norm = (1.0 + 2.0 * rho * sin * cos).sqrt();
            (cos / norm, sin / norm)
        })
        .collect()
}

/// Add `clip` planes into `track` planes from timeline sample `start`, growing the track with
/// silence as needed. A mono clip on a stereo track plays on both sides; a stereo clip needs a
/// stereo track (give `track` as many planes as its widest clip).
pub fn mix_into(track: &mut [Vec<f32>], clip: &[Vec<f32>], start: usize) {
    for (ti, t) in track.iter_mut().enumerate() {
        let Some(c) = clip.get(ti).or_else(|| clip.first()) else { continue };
        let end = start + c.len();
        if t.len() < end {
            t.resize(end, 0.0);
        }
        for (o, v) in t[start..end].iter_mut().zip(c) {
            *o += *v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(n: u64) -> Placed {
        Placed { start: 0, from: 0, to: n, looped: None, gain: 1.0, fade_in: 0, fade_out: 0 }
    }

    fn looped(from: u64, start: u64, end: u64, length: u64, crossfade: u64) -> Placed {
        Placed { looped: Some(Loop { start, end, length, crossfade }), from, ..whole(end) }
    }

    fn count(n: usize) -> Vec<f32> {
        (0..n).map(|i| i as f32).collect()
    }

    fn noise(n: usize, mut s: u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (f64::from(s) / f64::from(u32::MAX) - 0.5) as f32
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn a_plain_clip_is_the_file_slice_exactly() {
        let x = count(100);
        let c = Placed { from: 10, to: 30, ..whole(0) };
        assert_eq!(c.render(&[&x]), vec![x[10..30].to_vec()]);
        assert_eq!((c.len(), c.end()), (20, 20));
        assert_eq!(whole(100).render(&[&x])[0], x);
    }

    #[test]
    fn a_hard_loop_repeats_with_an_exact_period_and_length() {
        let x = count(10);
        // no handles on either side: a hard seam whatever crossfade is asked for
        let c = looped(0, 0, 10, 37, 8);
        let s = c.seams(10).unwrap();
        assert_eq!((s.count, s.period, s.before, s.after), (3, 10, 0, 0));
        let y = &c.render(&[&x])[0];
        assert_eq!(y.len(), 37);
        for (i, v) in y.iter().enumerate() {
            assert_eq!(*v, (i % 10) as f32);
        }
    }

    #[test]
    fn an_intro_plays_once_before_the_loop() {
        let x = count(20);
        let y = &looped(2, 10, 15, 21, 0).render(&[&x])[0];
        let want: Vec<f32> = (2..15).chain(10..15).chain(10..13).map(|v| v as f32).collect();
        assert_eq!(*y, want);
    }

    #[test]
    fn a_loop_shorter_than_its_first_pass_has_no_seam() {
        let x = count(20);
        let c = looped(0, 5, 20, 12, 4);
        assert_eq!(c.seams(20).unwrap().count, 0);
        assert_eq!(c.render(&[&x])[0], x[..12]);
        // ending exactly on the seam: still none
        assert_eq!(looped(0, 5, 20, 20, 4).seams(20).unwrap().count, 0);
        assert_eq!(looped(0, 5, 20, 21, 4).seams(20).unwrap().count, 1);
    }

    #[test]
    fn the_seam_window_uses_the_handles_there_are() {
        let win = |c: Placed, len| c.seams(len).map(|s| (s.before, s.after)).unwrap();
        assert_eq!(win(looped(0, 100, 900, 5000, 80), 1000), (40, 40), "centred");
        assert_eq!(win(looped(0, 0, 900, 5000, 80), 1000), (0, 80), "nothing before the start: all after");
        assert_eq!(win(looped(0, 100, 1000, 5000, 80), 1000), (80, 0), "nothing after the end: all before");
        assert_eq!(win(looped(0, 100, 990, 5000, 80), 1000), (70, 10), "shifted towards the longer handle");
        assert_eq!(win(looped(880, 100, 900, 5000, 80), 1000), (20, 60), "only 20 samples played before the first seam");
        assert_eq!(win(looped(0, 500, 520, 5000, 80), 1000), (10, 10), "at most one period");
    }

    /// The point of the correlation term: a periodic signal looped on its period is unchanged,
    /// where equal-power gains would bump it by up to 3 dB.
    #[test]
    fn a_perfect_loop_stays_itself_through_the_seams() {
        let p = 480.0;
        let x: Vec<f32> = (0..4800).map(|i| (std::f64::consts::TAU * i as f64 / p).sin() as f32 * 0.5).collect();
        let y = &looped(0, 960, 3840, 20_000, 480).render(&[&x])[0];
        for (i, v) in y.iter().enumerate() {
            let want = (std::f64::consts::TAU * i as f64 / p).sin() * 0.5;
            assert!((f64::from(*v) - want).abs() < 1e-6, "sample {i}: {v} vs {want}");
        }
    }

    #[test]
    fn unrelated_material_keeps_its_level_through_the_seam() {
        let x = noise(96_000, 7);
        let c = looped(0, 20_000, 70_000, 200_000, 9600);
        let y = &c.render(&[&x])[0];
        let mid = rms(&y[70_000 - 2400..70_000 + 2400]);
        let db = 20.0 * (mid / rms(&x)).log10();
        assert!(db.abs() < 0.4, "{db} dB at the seam");
    }

    /// No jump at the window's edges: the fade starts on the outgoing audio and ends on the
    /// incoming one.
    #[test]
    fn the_seam_is_continuous() {
        let x: Vec<f32> = (0..48_000).map(|i| (std::f64::consts::TAU * 97.3 * i as f64 / 48_000.0).sin() as f32).collect();
        let step = std::f64::consts::TAU * 97.3 / 48_000.0; // the largest step of the sine itself
        let hard = &looped(0, 10_000, 30_100, 60_000, 0).render(&[&x])[0];
        let soft = &looped(0, 10_000, 30_100, 60_000, 960).render(&[&x])[0];
        let jump = |y: &[f32]| y.windows(2).map(|w| f64::from((w[1] - w[0]).abs())).fold(0.0, f64::max);
        assert!(jump(hard) > 10.0 * step, "the material does click when spliced hard: {}", jump(hard));
        assert!(jump(soft) < 2.0 * step, "{} vs {step}", jump(soft));
    }

    #[test]
    fn channels_share_the_seam_gains() {
        let l = noise(4000, 3);
        let r: Vec<f32> = l.iter().map(|v| v * 0.25).collect();
        let y = looped(0, 1000, 3000, 9000, 400).render(&[&l, &r]);
        for (a, b) in y[0].iter().zip(&y[1]) {
            assert!((a * 0.25 - b).abs() < 1e-6, "the stereo image doesn't move at a seam");
        }
    }

    #[test]
    fn fades_and_gain() {
        let x = vec![1.0f32; 1000];
        let c = Placed { gain: 0.5, fade_in: 100, fade_out: 200, ..whole(1000) };
        let y = &c.render(&[&x])[0];
        assert!(y[0] < 0.01 && y[999] < 0.01);
        assert!((y[100] - 0.5).abs() < 1e-6 && (y[799] - 0.5).abs() < 1e-6);
        assert!(y[..100].windows(2).all(|w| w[0] < w[1]) && y[800..].windows(2).all(|w| w[0] > w[1]));
        // an overlap by equal fades keeps the power: in² + out² = 1
        let f = Placed { fade_in: 100, fade_out: 100, ..whole(1000) };
        let z = &f.render(&[&x])[0];
        for i in 0..100 {
            assert!((z[i].powi(2) + z[900 + i].powi(2) - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn problems_are_named() {
        let has = |c: Placed, len: u64, what: &str| {
            let p = c.problem(len).unwrap_or_else(|| panic!("no problem found, expected {what:?}"));
            assert!(p.contains(what), "{p:?} should mention {what:?}");
            assert!(c.render(&[&count(len as usize)])[0].is_empty(), "renders nothing");
        };
        has(Placed { from: 100, to: 200, ..whole(0) }, 100, "from 100");
        has(Placed { from: 10, to: 101, ..whole(0) }, 100, "to 101");
        has(Placed { from: 50, to: 50, ..whole(0) }, 100, "must be before to");
        has(looped(0, 10, 101, 500, 0), 100, "loop end 101");
        has(looped(0, 60, 60, 500, 0), 100, "loop start 60");
        has(looped(70, 10, 60, 500, 0), 100, "must be before loop end");
        has(looped(0, 10, 60, 0, 0), 100, "loop length is 0");
        has(Placed { fade_in: 60, fade_out: 60, ..whole(100) }, 100, "fades");
        assert_eq!(whole(100).problem(100), None);
    }

    #[test]
    fn mixing_places_sums_and_widens() {
        let mut t = vec![Vec::new(), Vec::new()];
        mix_into(&mut t, &[vec![1.0, 1.0]], 3); // mono on both sides
        mix_into(&mut t, &[vec![0.5, 0.5], vec![0.25, 0.25]], 4);
        assert_eq!(t[0], vec![0.0, 0.0, 0.0, 1.0, 1.5, 0.5]);
        assert_eq!(t[1], vec![0.0, 0.0, 0.0, 1.0, 1.25, 0.25]);
    }
}
