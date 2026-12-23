//! Tempo, bars and loop points of a piece of music (`detect kind=loop`).
//!
//! A loop stays on the beat when its length is a whole number of bars, so the first thing needed
//! is a **bar grid**: how long a beat is, and where the bars start. How well the music joins up at
//! the seam is judged second, on that grid. Everything here is in positions of the file given.
//!
//! 1. **Onsets.** Energy in six bands every 1 ms, added over both channels as energy, never as a
//!    mono sum: wide parts cancel in a sum. A band's onset curve is how fast its log energy rises.
//! 2. **Likely tempos.** Every tempo from 60 to 200 BPM, in 0.1% steps, with 4 or 3 beats to the
//!    bar, by how well the onset curves repeat after a beat, half a bar and 1, 2 and 4 bars.
//! 3. **Beat and bar.** The twelve best of those are measured over longer and longer stretches, up
//!    to two thirds of the file, so the error over a loop is that of one measurement (about 1 ms),
//!    not one per beat; a tempo within that error of a whole or half BPM is taken as that. The one
//!    whose bars repeat best in rhythm and in harmony wins, with a mild preference for about 105
//!    BPM. A runner-up that is nearly as good is named, unless its bars fit the winner's.
//! 4. **Phase.** Where the energy jumps up most, on average over all beats. Each beat then gets a
//!    description: the level of 60 semitones, the onsets in each quarter of the beat per band, and
//!    its level. The bar starts on the beat where the harmony changes most (and the low end hits
//!    hardest).
//! 5. **Loops.** Every stretch of whole bars whose first and last bar are at the music's usual
//!    level (not a lead-in or a fade) is scored on how alike the music is on both sides of the
//!    seam: what follows the end against what follows the start, and what leads up to each.
//!    Lengths at which the whole piece repeats, and longer loops, are preferred. A file that lasts
//!    a whole number of bars, at full level and with a hit at its start, was made to be looped: its
//!    bars start at 0, and the whole of it comes first.
//!
//! It assumes a steady tempo. Music without a clear beat gets no grid and no loops.

use crate::{round, Signal, SAMPLE_RATE};

/// Samples per step of the onset curve: 1 ms.
const STEP: usize = 48;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
/// The shortest music looked at, ms.
const MIN_MS: usize = 4000;
/// Below this there is no beat worth reporting.
pub const MIN_CONFIDENCE: f64 = 0.15;
/// An end this close to the end of the file is the end of the file, ms.
const SNAP_END_MS: f64 = 10.0;
/// How far below the usual level a beat of a loop's first and last bar may be, dB.
const BODY_RANGE_DB: f64 = 10.0;
const SEMITONES: usize = 60;
/// The least rise of the (natural) log energy in 10 ms that counts as an onset: about 0.5 dB.
const MIN_RISE: f64 = 0.12;
/// A tempo this much worse than the best is still a candidate.
const CLOSE: f64 = 0.12;
/// A beat this close to the start of the file is at the start, ms.
const ON_HIT_MS: f64 = 20.0;
/// Tempos compared bar by bar.
const CANDIDATES: usize = 12;
const MAX_LAG_MS: usize = 16_000;
const MAX_BARS: usize = 64;

/// The bars of a piece of music.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub bpm: f64,
    /// Samples per beat.
    pub beat: f64,
    pub beats_per_bar: usize,
    /// The first bar's start, samples.
    pub first_downbeat: f64,
    /// How clearly the music repeats on the beat, 0..=1.
    pub confidence: f64,
    /// How clearly one beat of the bar stands out as its start, 0..=1.
    pub downbeat_confidence: f64,
    /// Another tempo that fits nearly as well (not half or twice this one, which has the same bars).
    pub other_bpm: Option<f64>,
}

/// A stretch of whole bars that can repeat: samples `[start, end)`.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopPoint {
    pub start: u64,
    pub end: u64,
    pub bars: usize,
    /// 0..=1, for ranking.
    pub score: f64,
    /// How alike the music is on both sides of the seam, 0..=1 (None: nothing to compare, the loop
    /// is the whole file).
    pub similarity: Option<f64>,
    /// Level of the loop's first bar less its last bar's, dB.
    pub level_step_db: f64,
}

/// What the caller already knows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hints {
    pub bpm: Option<f64>,
    pub beats_per_bar: Option<usize>,
}

/// The bar grid and the loops found, best first (at most one per length in bars). No grid: the
/// reason why.
pub fn loops(s: Signal, hints: Hints) -> Result<(Grid, Vec<LoopPoint>), String> {
    let len_ms = s.frames() as f64 / STEP as f64;
    if s.frames() / STEP < MIN_MS { return Err(format!("shorter than {} s: loop all of it", MIN_MS / 1000)); }
    let bands = band_energy(s);
    let on = Onsets::new(&bands);
    let Tempo { beat, beats_per_bar: m, confidence, other } = tempo(s, &on, hints)?;
    let heard = phase(&on, &bands, beat);
    // A file that lasts a whole number of bars, at full level to both ends and with a hit (or half a
    // beat) at its start, was made to be looped.
    let from_hit = (heard / (beat / 2.0)).rem_euclid(1.0) * beat / 2.0;
    let on_hit = from_hit.min(beat / 2.0 - from_hit) <= ON_HIT_MS;
    let bars = (len_ms / (beat * m as f64)).round();
    let made = Some(len_ms / (bars * m as f64)).filter(|t| on_hit && bars >= 1.0 && (len_ms - bars * m as f64 * beat).abs() <= SNAP_END_MS && t.is_finite());
    let made = made.map(|t| (t, Beats::new(s, &on, &bands, 0.0, t))).filter(|(_, b)| b.whole(m));
    let is_made = made.is_some();
    let (beat, phase, beats) = match made {
        Some((t, b)) => (t, 0.0, b),
        None => (beat, heard, Beats::new(s, &on, &bands, heard, beat)),
    };
    if beats.n < 2 * m { return Err("fewer than two bars: loop all of it".into()); }
    let (first, downbeat_confidence) = match beats.downbeat(m) {
        // the length says so, whatever the music does
        (d, c) if is_made => (0, if d == 0 { c.max(0.5) } else { 0.5 }),
        x => x,
    };
    let grid = Grid {
        bpm: 60_000.0 / beat,
        beat: beat * STEP as f64,
        beats_per_bar: m,
        first_downbeat: ((phase + first as f64 * beat) * STEP as f64).max(0.0),
        confidence,
        downbeat_confidence,
        other_bpm: other,
    };
    let found = beats.loops(m, first, len_ms, s.frames() as u64);
    Ok((grid, found))
}

/// Second-order Butterworth low- or high-pass (RBJ), f64.
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}
impl Biquad {
    fn new(hz: f64, high: bool) -> Self {
        let (sin, cos) = (std::f64::consts::TAU * hz / f64::from(SAMPLE_RATE)).sin_cos();
        let alpha = sin / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let k = if high { 1.0 + cos } else { 1.0 - cos };
        Self { b: [k / 2.0 / a0, if high { -k } else { k } / a0, k / 2.0 / a0], a: [-2.0 * cos / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

fn channels<'a>(s: &Signal<'a>) -> Vec<&'a [f32]> { if s.is_mono() { vec![s.l] } else { vec![s.l, s.r] } }

/// Where the bands meet, Hz.
const EDGES: [f64; BANDS - 1] = [150.0, 400.0, 1000.0, 2500.0, 6000.0];
const BANDS: usize = 6;
type Bands = [Vec<f64>; BANDS];

/// Mean energy per 1 ms step in each band, added over the channels.
fn band_energy(s: Signal) -> Bands {
    let n = s.frames() / STEP;
    let mut out: Bands = std::array::from_fn(|_| vec![0.0; n]);
    for x in channels(&s) {
        for (b, out) in out.iter_mut().enumerate() {
            let mut below = EDGES.get(b).map(|hz| Biquad::new(*hz, false));
            let mut above = (b > 0).then(|| Biquad::new(EDGES[b - 1], true));
            for (o, block) in out.iter_mut().zip(x.chunks_exact(STEP)) {
                let mut e = 0.0;
                for &v in block {
                    let mut v = if v.is_finite() { f64::from(v) } else { 0.0 };
                    for f in [&mut below, &mut above].into_iter().flatten() { v = f.tick(v); }
                    e += v * v;
                }
                *o += e / STEP as f64;
            }
        }
    }
    out
}

fn mean(x: &[f64]) -> f64 { if x.is_empty() { 0.0 } else { x.iter().sum::<f64>() / x.len() as f64 } }

fn median(mut x: Vec<f64>) -> f64 {
    if x.is_empty() { return 0.0; }
    x.sort_by(f64::total_cmp);
    x[x.len() / 2]
}

/// Centred moving average over `2·half + 1` steps.
fn smooth(x: &[f64], half: usize) -> Vec<f64> {
    let mut sum = Vec::with_capacity(x.len() + 1);
    sum.push(0.0);
    for v in x { sum.push(sum.last().unwrap() + v); }
    (0..x.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(x.len()));
            (sum[b] - sum[a]) / (b - a) as f64
        })
        .collect()
}

struct Onsets {
    /// Per band, mean 1 (all zero: nothing there).
    bands: Bands,
    /// All bands, with loud hits limited and the local average taken off.
    all: Vec<f64>,
}
impl Onsets {
    fn new(e: &Bands) -> Self {
        let total: f64 = e.iter().map(|b| mean(b)).sum();
        let bands = std::array::from_fn(|b| {
            let m = mean(&e[b]);
            if m <= total * 1e-6 || m <= 0.0 { return vec![0.0; e[b].len()]; }
            // the lows need a longer average: their energy ripples at twice their pitch
            let x = smooth(&e[b], if b == 0 { 12 } else { 6 });
            let lg: Vec<f64> = x.iter().map(|v| (v + m * 1e-3).ln()).collect();
            let n = lg.len();
            let d: Vec<f64> = (0..n).map(|i| (lg[(i + 5).min(n - 1)] - lg[i.saturating_sub(5)]).max(0.0)).collect();
            // a held note has no onsets, only ripple
            if d.iter().filter(|v| **v > MIN_RISE).count() * 1000 < n { return vec![0.0; n]; }
            let md = mean(&d);
            if md > 0.0 { d.iter().map(|v| v / md).collect() } else { d }
        });
        let sum: Vec<f64> = (0..e[0].len()).map(|i| bands.iter().map(|b| b[i]).sum::<f64>()).collect();
        let m = mean(&sum);
        let sd = mean(&sum.iter().map(|v| (v - m) * (v - m)).collect::<Vec<_>>()).sqrt();
        let lim: Vec<f64> = smooth(&sum.iter().map(|v| v.min(m + 4.0 * sd)).collect::<Vec<_>>(), 3);
        let local = smooth(&lim, 500);
        let all = lim.iter().zip(&local).map(|(v, l)| v - l).collect();
        Self { bands, all }
    }
}

/// Autocorrelation of `x` at `lag`, over the overlap.
fn ac(x: &[f64], lag: usize) -> f64 {
    if lag >= x.len() { return 0.0; }
    x.iter().zip(&x[lag..]).map(|(a, b)| a * b).sum::<f64>() / (x.len() - lag) as f64
}

/// The peak of the autocorrelation within `w` steps of `lag`, to a fraction of a step (None: it
/// is at the edge, so there is no peak here).
fn peak(x: &[f64], lag: f64, w: usize) -> Option<(f64, f64)> {
    let c = lag.round() as usize;
    if c <= w + 1 { return None; }
    let v: Vec<f64> = (c - w - 1..=c + w + 1).map(|l| ac(x, l)).collect();
    let i = (1..v.len() - 1).max_by(|&a, &b| v[a].total_cmp(&v[b]))?;
    if v[i] <= v[i - 1] || v[i] < v[i + 1] { return None; }
    let d = v[i - 1] - 2.0 * v[i] + v[i + 1];
    let off = if d < 0.0 { 0.5 * (v[i - 1] - v[i + 1]) / d } else { 0.0 };
    Some(((c - w - 1 + i) as f64 + off, v[i]))
}

/// How well the onsets repeat after a time, per band and averaged over the bands.
struct Repeats {
    /// Per lag of 4 ms.
    r: Vec<f64>,
}
impl Repeats {
    const HOP: usize = 4;
    fn new(on: &Onsets) -> Self {
        let n = on.all.len();
        let max = (n * 2 / 3).min(MAX_LAG_MS) / Self::HOP;
        let mut r = vec![0.0; max + 2];
        let mut used = 0.0;
        for b in &on.bands {
            let x: Vec<f64> = smooth(b, 6).chunks_exact(Self::HOP).map(mean).collect();
            let m = mean(&x);
            let x: Vec<f64> = x.iter().map(|v| v - m).collect();
            let v = ac(&x, 0);
            if v <= 0.0 { continue; }
            used += 1.0;
            for (l, r) in r.iter_mut().enumerate() { *r += ac(&x, l) / v; }
        }
        if used > 0.0 { for v in &mut r { *v /= used; } }
        Self { r }
    }
    fn at(&self, ms: f64) -> Option<f64> {
        let i = (ms / Self::HOP as f64) as usize;
        (i + 1 < self.r.len()).then(|| self.r[i].max(self.r[i + 1]))
    }
    /// How well music with this beat and metre repeats: after 1 beat, 1 bar, 2, 4...
    fn beat(&self, t: f64, m: usize) -> f64 {
        let half = if m % 2 == 0 { m / 2 } else { m };
        let v: Vec<f64> = [1, half, m, 2 * m, 4 * m].iter().filter_map(|&k| self.at(k as f64 * t)).collect();
        if v.len() < 3 { 0.0 } else { mean(&v) }
    }
}

struct Tempo {
    /// Steps (ms).
    beat: f64,
    beats_per_bar: usize,
    confidence: f64,
    /// BPM.
    other: Option<f64>,
}

/// The tempo and metre whose bars repeat best.
fn tempo(s: Signal, on: &Onsets, hints: Hints) -> Result<Tempo, String> {
    const NONE: &str = "no steady beat found: to loop it anyway, pick a region by ear and give it a long crossfade";
    let metres = hints.beats_per_bar.map_or(vec![4, 3], |m| vec![m]);
    let (lo, hi) = hints.bpm.map_or((60_000.0 / MAX_BPM, 60_000.0 / MIN_BPM), |b| (60_000.0 / (b * 1.03), 60_000.0 / (b * 0.97)));
    // every tempo in 0.1% steps
    let rep = Repeats::new(on);
    let ts: Vec<f64> = (0..).map(|i| lo * 1.001f64.powi(i)).take_while(|t| *t <= hi).collect();
    let mut likely: Vec<(f64, f64)> = ts.iter().map(|&t| (metres.iter().map(|&m| rep.beat(t, m)).fold(0.0, f64::max), t)).collect();
    likely.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut found: Vec<f64> = Vec::new();
    for (v, t) in likely {
        if v <= 0.0 || found.len() == CANDIDATES { break; }
        if found.iter().all(|f| (f / t - 1.0).abs() > 0.015) { found.push(t); }
    }

    // the few that repeat best: bar by bar, with the harmony
    const HOP: f64 = 100.0;
    let n = on.all.len();
    let bands: Vec<(Vec<f64>, f64)> = on
        .bands
        .iter()
        .map(|b| {
            let x = smooth(b, 8);
            let m = mean(&x);
            let x: Vec<f64> = x.iter().map(|v| v - m).collect();
            let v = ac(&x, 0);
            (x, v)
        })
        .filter(|b| b.1 > 0.0)
        .collect();
    let harmony = semitones(s, (n as f64 / HOP) as usize, 0.0, HOP, 2.5);
    let rhythm = |lag: f64| mean(&bands.iter().map(|(x, v)| ac(x, lag.round() as usize) / v).collect::<Vec<_>>());
    let tune = |lag: f64| {
        let l = (lag / HOP).round() as usize;
        mean(&(0..harmony.len().saturating_sub(l)).map(|i| corr(&harmony[i], &harmony[i + l])).collect::<Vec<_>>())
    };
    let mut ranked: Vec<(f64, f64, usize)> = Vec::new();
    for t in found {
        let t = refine(&on.all, t);
        let bpm = 60_000.0 / t;
        for &m in &metres {
            let lags: Vec<f64> = (1..=8).map(|k| (k * m) as f64 * t).filter(|l| *l <= n as f64 * 0.6).collect();
            if lags.is_empty() { continue; }
            let bars = mean(&lags.iter().map(|&l| 0.5 * rhythm(l) + 0.5 * tune(l)).collect::<Vec<_>>());
            // the worst beat of the bar: a wrong ratio falls between the hits somewhere. Capped: twice
            // the beat always repeats a little better than the beat.
            let beats = (1..m).map(|k| rhythm(k as f64 * t)).fold(1.0, f64::min).clamp(-0.2, 0.3);
            let usual = ((bpm / 105.0).log2() / 0.6).powi(2) * -0.5;
            let score = bars + rep.beat(t, m) + 0.4 * beats + 0.2 * usual - if m == 3 { 0.03 } else { 0.0 };
            ranked.push((score, t, m));
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let &(score, t, m) = ranked.first().ok_or(NONE)?;
    // another tempo that is nearly as good, unless it is the same one counted in halves or doubles,
    // or a loop of these bars is one of its bars too
    let near = |x: f64, y: f64| (x / y - 1.0).abs() < 0.01;
    let same = |r: &(f64, f64, usize)| {
        let bars = t * m as f64 / (r.1 * r.2 as f64);
        [0.5, 1.0, 2.0].iter().any(|k| near(r.1 / t, *k)) || (bars > 0.99 && near(bars, bars.round()))
    };
    let other = ranked.iter().find(|r| !same(r)).filter(|r| score - r.0 < CLOSE).map(|r| 60_000.0 / r.1);
    let confidence = rep.beat(t, m).clamp(0.0, 1.0);
    if confidence < MIN_CONFIDENCE { return Err(NONE.into()); }
    Ok(Tempo { beat: t, beats_per_bar: m, confidence, other })
}

/// The beat measured over as much of the music as possible.
fn refine(x: &[f64], best: f64) -> f64 {
    // blurred, so that hits a few ms off the grid still make one peak
    let x = &smooth(x, 10)[..];
    let var = ac(x, 0);
    // Longer and longer stretches, each within reach of the last one's error.
    let longest = (x.len() as f64 * 0.67).min(x.len() as f64 - 1500.0);
    let (mut t, mut n) = (best, 1.0);
    if let Some((lag, _)) = peak(x, t, 12) { t = lag; }
    loop {
        let next = if n * 2.0 * t <= longest { n * 2.0 } else { (longest / t).floor() };
        if next <= n { break; }
        let Some((lag, v)) = peak(x, next * t, if n < 4.0 { 12 } else { 8 }) else { break };
        if v < 0.03 * var { break; }
        t = lag / next;
        n = next;
    }
    // A round tempo, if the measurement can't tell it from one.
    let bpm = 60_000.0 / t;
    for round in [bpm.round(), (bpm * 2.0).round() / 2.0] {
        if (60_000.0 / round - t).abs() * n < 1.0 {
            t = 60_000.0 / round;
            break;
        }
    }
    t
}

/// Where the first beat is, steps: from just below 0 to one beat.
fn phase(on: &Onsets, e: &Bands, t: f64) -> f64 {
    let n = on.all.len();
    let sum = |x: &[f64], p: f64| (0..).map(|b| (p + b as f64 * t).round() as usize).take_while(|&i| i < n).map(|i| x[i]).sum::<f64>();
    let low = smooth(&on.bands[0], 3);
    let coarse = (0..t.ceil() as usize).map(|p| p as f64).max_by(|&a, &b| {
        let f = |p| sum(&on.all, p) + 0.7 * sum(&low, p);
        f(a).total_cmp(&f(b))
    }).unwrap_or(0.0);
    // The onset curve is smeared by its averages: the attack itself is where the energy just after
    // is highest against the energy just before.
    let all: Vec<f64> = (0..n).map(|i| e.iter().map(|b| b[i]).sum()).collect();
    let mut acc = vec![0.0];
    for v in &all { acc.push(acc.last().unwrap() + v); }
    let floor = mean(&all) * 1e-3 + 1e-15;
    let win = |a: i64| {
        let (a, b) = (a.clamp(0, n as i64) as usize, (a + 10).clamp(0, n as i64) as usize);
        (acc[b] - acc[a]) / 10.0 + floor
    };
    let contrast = |p: f64| (0..).map(|b| (p + b as f64 * t).round() as i64).take_while(|&i| i < n as i64).map(|i| (win(i) / win(i - 10)).ln().clamp(0.0, 3.0)).sum::<f64>();
    let p = (-30..=30).map(|d| coarse + f64::from(d)).max_by(|&a, &b| contrast(a).total_cmp(&contrast(b))).unwrap_or(coarse);
    // a beat at the very start of the file, not one just before the second
    let p = p.rem_euclid(t);
    if t - p < 15.0 { p - t } else { p }
}

/// One description per whole beat.
struct Beats {
    n: usize,
    phase: f64,
    t: f64,
    harmony: Vec<Vec<f64>>,
    rhythm: Vec<Vec<f64>>,
    level: Vec<f64>,
    /// Onset strength at the beat itself.
    hit: Vec<f64>,
}

/// Correlation of two vectors, 0 when either is flat.
fn corr(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (mean(a), mean(b));
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        ab += (x - ma) * (y - mb);
        aa += (x - ma) * (x - ma);
        bb += (y - mb) * (y - mb);
    }
    if aa > 0.0 && bb > 0.0 { ab / (aa * bb).sqrt() } else { 0.0 }
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let dot = |x: &[f64], y: &[f64]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>();
    let (aa, bb) = (dot(a, a), dot(b, b));
    match (aa > 0.0, bb > 0.0) {
        (true, true) => dot(a, b) / (aa * bb).sqrt(),
        (false, false) => 1.0,
        _ => 0.0,
    }
}

impl Beats {
    fn new(s: Signal, on: &Onsets, e: &Bands, phase: f64, t: f64) -> Self {
        let steps = e[0].len();
        let n = ((steps as f64 - phase) / t + 0.02).floor().max(0.0) as usize;
        let edge = |b: f64| ((phase + b * t).round().max(0.0) as usize).min(steps);
        let harmony = semitones(s, n, phase, t, 1.0);
        let mut rhythm = Vec::with_capacity(n);
        let (mut level, mut hit) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for b in 0..n {
            let mut v = Vec::with_capacity(4 * BANDS);
            for q in 0..4 {
                // around each quarter of the beat, so a hit on it counts whole
                let (a, z) = (edge(b as f64 + (q as f64 - 0.5) / 4.0), edge(b as f64 + (q as f64 + 0.5) / 4.0));
                for band in &on.bands { v.push(mean(&band[a..z.max(a)])); }
            }
            hit.push(v[..BANDS].iter().sum());
            rhythm.push(v);
            let (a, z) = (edge(b as f64), edge(b as f64 + 1.0));
            level.push(10.0 * (e.iter().map(|x| mean(&x[a..z])).sum::<f64>() + 1e-20).log10());
        }
        Self { n, phase, t, harmony, rhythm, level, hit }
    }

    /// How alike beats `i` and `j` are, 0..=1.
    fn sim(&self, i: usize, j: usize) -> f64 {
        0.5 * corr(&self.harmony[i], &self.harmony[j]).max(0.0)
            + 0.3 * cosine(&self.rhythm[i], &self.rhythm[j])
            + 0.2 * (-(self.level[i] - self.level[j]).abs() / 4.0).exp()
    }

    /// Whether the first and the last bar are both at the usual level, and there are only whole bars.
    fn whole(&self, m: usize) -> bool {
        let body = self.body(m);
        self.n >= 2 * m && self.n % m == 0 && body[..m].iter().all(|b| *b) && body[self.n - m..].iter().all(|b| *b)
    }

    /// How alike the piece is to itself `lag` beats later.
    fn repeats(&self, lag: usize) -> f64 {
        if lag >= self.n { return 0.0; }
        mean(&(0..self.n - lag).map(|i| self.sim(i, i + lag)).collect::<Vec<_>>())
    }

    /// Which beats are at the music's usual level, not in a lead-in, a fade or a gap
    /// (against the beats at the same place in other bars: a quiet beat may be part of the pattern)
    fn body(&self, m: usize) -> Vec<bool> {
        let usual: Vec<f64> = (0..m).map(|p| median(self.level.iter().skip(p).step_by(m).copied().collect())).collect();
        self.level.iter().enumerate().map(|(b, l)| *l >= usual[b % m] - BODY_RANGE_DB).collect()
    }

    /// The first beat that starts a bar, and how clear that is.
    fn downbeat(&self, m: usize) -> (usize, f64) {
        let pair = |a: usize| -> Vec<f64> { self.harmony[a].iter().zip(&self.harmony[a + 1]).map(|(x, y)| x + y).collect() };
        let mut change = vec![Vec::new(); m];
        for b in 2..self.n.saturating_sub(1) { change[b % m].push(1.0 - corr(&pair(b - 2), &pair(b))); }
        let mut low = vec![Vec::new(); m];
        for b in 0..self.n { low[b % m].push(self.rhythm[b][0]); }
        let share = |v: &[Vec<f64>]| -> Vec<f64> {
            let a: Vec<f64> = v.iter().map(|x| mean(x)).collect();
            let sum: f64 = a.iter().sum();
            a.iter().map(|x| if sum > 1e-9 { x / sum } else { 1.0 / m as f64 }).collect()
        };
        let (c, l) = (share(&change), share(&low));
        // most pieces start on a downbeat: it decides when nothing else does
        let usual = median(self.hit.clone());
        let body = self.body(m);
        let start = (0..self.n).find(|&b| body[b] && self.hit[b] >= 0.4 * usual).unwrap_or(0) % m;
        let score: Vec<f64> = (0..m).map(|p| 0.7 * c[p] + 0.3 * l[p] + if p == start { 0.05 } else { 0.0 }).collect();
        let best = (0..m).max_by(|&a, &b| score[a].total_cmp(&score[b])).unwrap_or(0);
        let second = (0..m).filter(|&p| p != best).map(|p| score[p]).fold(0.0, f64::max);
        (best, ((score[best] - second) / score[best].max(1e-9)).clamp(0.0, 1.0))
    }

    fn loops(&self, m: usize, first: usize, len_ms: f64, frames: u64) -> Vec<LoopPoint> {
        let body = self.body(m);
        let bar_ok = |b: usize| (b..b + m).all(|i| i < self.n && body[i]);
        let avg = |i: Vec<f64>| if i.is_empty() { None } else { Some(mean(&i)) };
        let mut found: Vec<LoopPoint> = Vec::new();
        for bars in 1..=MAX_BARS.min(self.n / m) {
            let l = bars * m;
            let repeats = self.repeats(l);
            let mut best: Option<LoopPoint> = None;
            for s in (first..self.n).step_by(m) {
                let e = s + l;
                if e > self.n || !bar_ok(s) || !bar_ok(e - m) { continue; }
                let after = avg((0..m).filter(|j| e + j < self.n).map(|j| self.sim(e + j, s + j)).collect());
                let before = avg((1..=m).filter(|&j| s >= j).map(|j| self.sim(e - j, s - j)).collect());
                let similarity = match (after, before) {
                    (Some(a), Some(b)) => Some((a + b) / 2.0),
                    (a, b) => a.or(b),
                };
                let at = |b: usize| self.phase + b as f64 * self.t;
                let whole = at(s) < 5.0 && (len_ms - at(e)).abs() <= SNAP_END_MS;
                let step = mean(&self.level[s..s + m]) - mean(&self.level[e - m..e]);
                let long = ((bars as f64).log2() / 4.0).min(1.0);
                let phrase = if bars % 4 == 0 { 0.05 } else { 0.0 };
                let late = 0.05 * s as f64 / self.n as f64;
                let score = 0.5 * similarity.unwrap_or(if whole { 1.0 } else { 0.6 }) + 0.2 * if whole { 1.0 } else { repeats } + 0.1 * (-step.abs() / 6.0).exp() + 0.15 * long + phrase - late;
                if best.as_ref().is_some_and(|b| b.score >= score) { continue; }
                let start = if at(s) < 5.0 { 0.0 } else { at(s) };
                // whole samples, with the length rounded on its own
                let start = (start * STEP as f64).round() as u64;
                let end = if (len_ms - at(e)).abs() <= SNAP_END_MS { frames } else { start + (l as f64 * self.t * STEP as f64).round() as u64 };
                if end > frames { continue; }
                best = Some(LoopPoint { start, end, bars, score, similarity: similarity.map(|x| round(x, 3)), level_step_db: round(step, 2) });
            }
            found.extend(best);
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.bars.cmp(&b.bars)));
        for l in &mut found { l.score = round(l.score.clamp(0.0, 1.0), 3); }
        found
    }
}

/// The level of 60 semitones from 55 Hz up, in `n` stretches `t` ms apart and `wide` × `t` long
/// (log, against each one's strongest).
fn semitones(s: Signal, n: usize, phase: f64, t: f64, wide: f64) -> Vec<Vec<f64>> {
    const DECIMATE: usize = 8;
    let rate = f64::from(SAMPLE_RATE) / DECIMATE as f64;
    let mut power = vec![vec![0.0; SEMITONES]; n];
    for x in channels(&s) {
        let (mut a, mut b) = (Biquad::new(2200.0, false), Biquad::new(2200.0, false));
        let y: Vec<f64> = x.iter().map(|&v| b.tick(a.tick(if v.is_finite() { f64::from(v) } else { 0.0 }))).step_by(DECIMATE).collect();
        for (b, p) in power.iter_mut().enumerate() {
            let edge = |b: f64| (((phase + b * t) * rate / 1000.0).round().max(0.0) as usize).min(y.len());
            let seg = &y[edge(b as f64)..edge(b as f64 + wide)];
            if seg.len() < 16 { continue; }
            let w: Vec<f64> = seg.iter().enumerate().map(|(i, v)| v * (std::f64::consts::PI * (i as f64 + 0.5) / seg.len() as f64).sin().powi(2)).collect();
            for (k, p) in p.iter_mut().enumerate() {
                // Goertzel at the semitone's frequency
                let (sin, cos) = (std::f64::consts::TAU * 55.0 * 2f64.powf(k as f64 / 12.0) / rate).sin_cos();
                let (mut s1, mut s2) = (0.0, 0.0);
                for v in &w {
                    let s0 = v + 2.0 * cos * s1 - s2;
                    s2 = s1;
                    s1 = s0;
                }
                let (re, im) = (s1 - s2 * cos, s2 * sin);
                *p += re * re + im * im;
            }
        }
    }
    for p in &mut power {
        let max = p.iter().copied().fold(0.0, f64::max);
        if max > 0.0 { for v in p.iter_mut() { *v = (1.0 + 1000.0 * *v / max).ln(); } }
    }
    power
}
