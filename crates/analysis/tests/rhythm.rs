//! `rhythm`: tempo, bars and loop points on made-up music, whose bars are known. Everything is
//! checked within a tolerance: the maths library differs per platform.

use tapehand_analysis::rhythm::{loops, Grid, Hints, LoopPoint};
use tapehand_analysis::Signal;

const SR: f64 = 48_000.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drums {
    /// Kick on every beat, hat between.
    Four,
    /// Kick on 1 and 3 (and before 3), snare on 2 and 4, hats on eighths.
    Rock,
    /// Kick on 1, hats on the others (3/4).
    Waltz,
    /// Kick on 1 and the "and" of 3, snare on 2 and 4: at 174 BPM.
    Break,
    None,
}

#[derive(Clone, Debug)]
struct Song {
    bpm: f64,
    meter: usize,
    bars: usize,
    /// Swell before the first bar, s.
    lead: f64,
    /// Last chord ringing out, s.
    tail: f64,
    /// Part of one more bar before the file stops.
    cut: f64,
    drums: Drums,
    /// Everything in the sides (L = -R).
    wide: bool,
    /// Chords repeat after this many bars.
    phrase: usize,
    /// Chords struck on every beat (else held for the bar).
    struck: bool,
    /// Each hit is off by up to this, s.
    loose: f64,
}
impl Default for Song {
    fn default() -> Self {
        Self { bpm: 120.0, meter: 4, bars: 8, lead: 0.0, tail: 0.0, cut: 0.0, drums: Drums::Rock, wide: false, phrase: 4, struck: false, loose: 0.0 }
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

const CHORDS: [[f64; 4]; 8] = [
    [45.0, 57.0, 60.0, 64.0], [41.0, 57.0, 60.0, 65.0], [48.0, 55.0, 60.0, 64.0], [43.0, 55.0, 59.0, 62.0],
    [45.0, 57.0, 60.0, 64.0], [38.0, 57.0, 62.0, 65.0], [40.0, 56.0, 59.0, 64.0], [40.0, 55.0, 59.0, 64.0],
];

impl Song {
    fn beat(&self) -> f64 { 60.0 / self.bpm }
    fn bar(&self) -> f64 { self.beat() * self.meter as f64 }
    fn render(&self) -> [Vec<f32>; 2] {
        let len = self.lead + (self.bars as f64 + self.cut) * self.bar() + self.tail;
        let mut out = vec![0.0f64; (len * SR).round() as usize];
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let music_end = len - self.tail;
        let mut add = |at: f64, dur: f64, f: &mut dyn FnMut(f64) -> f64| {
            let a = (at * SR).round().max(0.0) as usize;
            for i in 0..(dur * SR) as usize {
                if let Some(o) = out.get_mut(a + i) { *o += f(i as f64 / SR); }
            }
        };
        let hz = |m: f64| 440.0 * 2f64.powf((m - 69.0) / 12.0);
        let tone = |t: f64, m: f64| {
            let w = std::f64::consts::TAU * hz(m) * t;
            w.sin() + 0.4 * (2.0 * w).sin() + 0.2 * (3.0 * w).sin()
        };
        if self.lead > 0.0 {
            let lead = self.lead;
            add(0.0, lead, &mut |t| 0.05 * (t / lead).powi(2) * CHORDS[0].iter().map(|m| tone(t, *m)).sum::<f64>());
        }
        for bar in 0.. {
            let start = self.lead + bar as f64 * self.bar();
            if start >= music_end - 1e-6 { break; }
            let chord = CHORDS[bar % self.phrase];
            let (n, each) = if self.struck { (self.meter, self.beat()) } else { (1, self.bar()) };
            for k in 0..n {
                let at = start + k as f64 * each + self.loose * rng.next();
                if at >= music_end - 1e-6 { break; }
                add(at, (each * 0.98).min(music_end - at), &mut |t| {
                    let env = (t / 0.005).min(1.0) * (-t / if self.struck { 0.25 } else { 1.5 }).exp() * ((each * 0.98 - t) / 0.01).clamp(0.0, 1.0);
                    0.05 * env * chord.iter().map(|m| tone(t, *m)).sum::<f64>()
                });
            }
            // in eighths
            let (kick, snare, hat): (&[usize], &[usize], bool) = match self.drums {
                Drums::Four => (&[0, 2, 4, 6], &[], true),
                Drums::Rock => (&[0, 3, 4], &[2, 6], true),
                Drums::Waltz => (&[0], &[], true),
                Drums::Break => (&[0, 5], &[2, 6], true),
                Drums::None => (&[], &[], false),
            };
            for e in 0..self.meter * 2 {
                let at = start + e as f64 * self.beat() / 2.0 + self.loose * rng.next();
                if at >= music_end - 1e-3 { break; }
                if kick.contains(&e) {
                    let mut ph = 0.0;
                    add(at, 0.25, &mut |t| {
                        ph += std::f64::consts::TAU * (50.0 + 100.0 * (-t / 0.02).exp()) / SR;
                        0.5 * (-t / 0.08).exp() * ph.sin()
                    });
                }
                if snare.contains(&e) { add(at, 0.2, &mut |t| 0.2 * (-t / 0.05).exp() * rng.next()); }
                if hat && (self.drums != Drums::Waltz || e % 2 == 0) {
                    let mut last = 0.0;
                    let gain = if e % 2 == 0 { 0.06 } else { 0.04 };
                    add(at, 0.06, &mut |t| {
                        let v = rng.next();
                        let hp = v - last;
                        last = v;
                        gain * (-t / 0.015).exp() * hp
                    });
                }
            }
        }
        if self.tail > 0.0 {
            let tail = self.tail;
            add(music_end, tail, &mut |t| 0.05 * (-t / (tail / 4.0)).exp() * CHORDS[0].iter().map(|m| tone(t, *m)).sum::<f64>());
        }
        let l: Vec<f32> = out.iter().map(|v| *v as f32).collect();
        let r = if self.wide { l.iter().map(|v| -v).collect() } else { l.clone() };
        [l, r]
    }

    fn found_with(&self, hints: Hints) -> Result<(Grid, Vec<LoopPoint>), String> {
        let [l, r] = self.render();
        loops(Signal { l: &l, r: &r }, hints)
    }

    /// What is wrong with the best loop (and how the grid looks).
    fn faults(&self, hints: Hints) -> (String, Vec<String>) {
        let (g, found) = match self.found_with(hints) {
            Ok(x) => x,
            Err(e) => return (e.clone(), vec![e]),
        };
        let mut bad = Vec::new();
        let first = g.first_downbeat / SR;
        let Some(b) = found.first() else { return (format!("{g:?}"), vec!["no loops".into()]) };
        let (start, end) = (b.start as f64 / SR, b.end as f64 / SR);
        let bars = (end - start) / self.bar();
        if (bars - bars.round()).abs() * self.bar() > 0.003 || bars < 0.9 { bad.push(format!("the loop is {bars:.4} bars")); }
        let at = (start - self.lead) / self.bar();
        if (at - at.round()).abs() * self.bar() > 0.012 { bad.push(format!("the loop starts at bar {at:.3}")); }
        if start < self.lead - 0.012 || end > self.lead + (self.bars as f64 + self.cut) * self.bar() + 0.012 { bad.push(format!("the loop runs {start:.3}..{end:.3} s, out of the music")); }
        let line = format!(
            "bpm {:.3} meter {} first {:.3} (bar {:.3}) conf {:.2}/{:.2}; best {:.3}..{:.3} = {} bars, score {}, sim {:?}, step {}; {} loops",
            g.bpm, g.beats_per_bar, first, (first - self.lead) / self.bar(), g.confidence, g.downbeat_confidence, start, end, b.bars, b.score, b.similarity, b.level_step_db, found.len()
        );
        (line, bad)
    }
}

/// The best loop is whole bars of the music, starting on a bar.
fn check(cases: &[(&str, Song)]) {
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(name, s)| {
            let (line, bad) = s.faults(Hints::default());
            (!bad.is_empty()).then(|| format!("{name}: {}\n  {line}", bad.join("; ")))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn song() -> Song { Song::default() }

#[test]
fn exact_loops() {
    check(&[
        ("rock 120", song()),
        ("four 128", Song { bpm: 128.0, bars: 12, drums: Drums::Four, ..song() }),
        ("rock 72, four different chords", Song { bpm: 72.0, bars: 4, ..song() }),
    ]);
    // made to be looped: all of it, to the last sample
    let s = Song { bpm: 97.3, ..song() };
    let (g, found) = s.found_with(Hints::default()).unwrap();
    assert_eq!((found[0].start, found[0].end as usize, found[0].bars), (0, s.render()[0].len(), 8), "{:?}", found[0]);
    assert_eq!((g.first_downbeat, found[0].similarity), (0.0, None));
}

/// Cut to a round length from anywhere in a piece: whole bars long, but not made to be looped.
#[test]
fn an_excerpt_is_not_a_made_loop() {
    let [l, _] = Song { bars: 12, ..song() }.render();
    let from = (0.21 * SR) as usize;
    let x = &l[from..from + 20 * SR as usize];
    let (g, found) = loops(Signal { l: x, r: x }, Hints::default()).unwrap();
    assert!(found[0].similarity.is_some() && found[0].end < x.len() as u64, "{:?}", found[0]);
    // on the beat of the piece it was cut from (0.5 s)
    let at = (found[0].start as f64 / SR + 0.21) / 0.5;
    assert!((at - at.round()).abs() * 0.5 < 0.012, "{g:?} {:?}", found[0]);
}

#[test]
fn another_tempo_is_mentioned_only_when_it_is_close() {
    let (g, _) = Song { lead: 0.5, tail: 1.0, ..song() }.found_with(Hints::default()).unwrap();
    assert_eq!(g.other_bpm, None, "{g:?}");
    // the same hits every 1.5 beats of 120 are the beats of 80
    let mut x = vec![0.0f32; (24.0 * SR) as usize];
    let mut rng = Rng(3);
    for (step, gain) in [(0.5, 0.3), (0.75, 0.3)] {
        for k in 0..(24.0 / step) as usize {
            let a = (k as f64 * step * SR) as usize;
            for i in 0..(0.05 * SR) as usize { if let Some(v) = x.get_mut(a + i) { *v += (gain * (-(i as f64) / SR / 0.01).exp() * rng.next()) as f32; } }
        }
    }
    let (g, _) = loops(Signal { l: &x, r: &x }, Hints::default()).unwrap();
    assert!(g.other_bpm.is_some_and(|b| [0.5, 1.0, 2.0].iter().all(|k| (b / g.bpm / k - 1.0).abs() > 0.02)), "{g:?}");
}

#[test]
fn lead_ins_and_endings() {
    check(&[
        ("rock 97.3", Song { bpm: 97.3, lead: 1.3, tail: 2.5, ..song() }),
        ("rock 137", Song { bpm: 137.0, lead: 0.7, tail: 2.0, ..song() }),
        ("8-bar phrase 84.7", Song { bpm: 84.7, bars: 12, phrase: 8, tail: 3.0, ..song() }),
        ("two chords 93", Song { bpm: 93.0, phrase: 2, bars: 9, tail: 1.0, ..song() }),
    ]);
}

#[test]
fn cut_mid_bar() {
    check(&[
        ("rock 118.6", Song { bpm: 118.6, bars: 7, lead: 0.43, cut: 0.37, ..song() }),
        ("four 124.5", Song { bpm: 124.5, bars: 11, cut: 0.6, drums: Drums::Four, ..song() }),
        ("break 172.4", Song { bpm: 172.4, bars: 13, lead: 0.9, cut: 0.3, drums: Drums::Break, ..song() }),
        ("one chord 113", Song { bpm: 113.0, phrase: 1, cut: 0.4, ..song() }),
    ]);
}

#[test]
fn hard_to_hear() {
    check(&[
        ("only in the sides", Song { bpm: 110.0, wide: true, lead: 0.4, cut: 0.4, ..song() }),
        ("loose playing", Song { bpm: 101.0, bars: 12, loose: 0.012, tail: 2.0, ..song() }),
        ("no drums, struck chords", Song { bpm: 103.0, drums: Drums::None, struck: true, lead: 0.6, tail: 1.5, ..song() }),
        ("no drums, held chords", Song { bpm: 100.0, drums: Drums::None, ..song() }),
    ]);
}

#[test]
fn three_beats_to_the_bar() {
    for (bpm, lead, tail) in [(90.0, 0.0, 0.0), (141.2, 0.5, 2.0)] {
        let s = Song { bpm, meter: 3, bars: 12, drums: Drums::Waltz, lead, tail, ..song() };
        check(&[("waltz", s.clone())]);
        let (g, _) = s.found_with(Hints::default()).unwrap();
        assert_eq!(g.beats_per_bar, 3, "{g:?}");
        assert!((g.bpm / bpm - 1.0).abs() < 1e-3, "{g:?}");
        assert!((g.first_downbeat / SR - lead).abs() < 0.012, "{g:?}");
    }
}

#[test]
fn the_grid_and_what_is_reported() {
    let s = Song { bpm: 118.6, bars: 8, lead: 0.43, tail: 2.0, ..song() };
    let (g, found) = s.found_with(Hints::default()).unwrap();
    assert!((g.bpm / s.bpm - 1.0).abs() < 1e-3 && g.beats_per_bar == 4, "{g:?}");
    assert!((g.first_downbeat / SR - s.lead).abs() < 0.012, "{g:?}");
    assert!(g.confidence > 0.4 && g.confidence <= 1.0, "{g:?}");
    // best first, one per length, whole bars, inside the file
    let frames = s.render()[0].len() as u64;
    for w in found.windows(2) { assert!(w[0].score >= w[1].score); }
    let mut lengths: Vec<usize> = found.iter().map(|l| l.bars).collect();
    lengths.sort_unstable();
    lengths.dedup();
    assert_eq!(lengths.len(), found.len());
    for l in &found {
        assert!(l.start < l.end && l.end <= frames && (0.0..=1.0).contains(&l.score), "{l:?}");
        assert!(((l.end - l.start) as f64 / SR / s.bar() - l.bars as f64).abs() * s.bar() < 0.004, "{l:?}");
    }
}

#[test]
fn hints_are_followed() {
    let s = Song { lead: 0.5, cut: 0.4, ..song() };
    let (g, _) = s.found_with(Hints { bpm: Some(61.0), beats_per_bar: None }).unwrap();
    assert!((g.bpm - 60.0).abs() < 0.1, "{g:?}");
    let (g, found) = s.found_with(Hints { bpm: Some(120.0), beats_per_bar: Some(2) }).unwrap();
    assert!((g.bpm - 120.0).abs() < 0.1 && g.beats_per_bar == 2, "{g:?}");
    assert!(found.iter().all(|l| ((l.end - l.start) as f64 / SR - l.bars as f64).abs() < 0.004), "{found:?}");
}

#[test]
fn no_beat_no_grid() {
    let n = (12.0 * SR) as usize;
    let mut rng = Rng(7);
    let noise: Vec<f32> = (0..n).map(|_| 0.2 * rng.next() as f32).collect();
    let tone: Vec<f32> = (0..n).map(|i| (0.3 * (std::f64::consts::TAU * 220.0 * i as f64 / SR).sin()) as f32).collect();
    let swell: Vec<f32> = noise.iter().enumerate().map(|(i, v)| v * (0.6 + 0.4 * (std::f64::consts::TAU * 0.13 * i as f64 / SR).sin()) as f32).collect();
    for (name, x) in [("noise", noise), ("tone", tone), ("swells", swell), ("silence", vec![0.0; n]), ("not a number", vec![f32::NAN; n])] {
        let r = loops(Signal { l: &x, r: &x }, Hints::default());
        assert!(r.as_ref().is_err_and(|e| e.contains("no steady beat")), "{name}: {r:?}");
    }
    let short = Song { bars: 1, ..song() }.found_with(Hints::default());
    assert!(short.as_ref().is_err_and(|e| e.contains("shorter than 4 s")), "{short:?}");
}
