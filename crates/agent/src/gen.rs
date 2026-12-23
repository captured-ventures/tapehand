//! Small deterministic generators for eval task inputs: a speech-like podcast multitrack (voices
//! taking turns, a room-noise floor, mic bleed, an optional music bed), music stems (drums,
//! bass, chords, lead, pad) and the parts of a video's audio (voiceover lines, a short music file). Generated at run time (WAVs are git-ignored), from the task file's
//! parameters and a seed; the same parameters give the same files on a given platform.

use std::f64::consts::TAU;
use std::path::Path;

use tapehand_ops::OpError;
use tapehand_wavio::{SampleFormat, WavSpec};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SR: usize = 48_000;

/// What to generate (`input` in a task file).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    /// Voices taking turns. Each voice is a mono track (role voice) that also hears the others
    /// `bleed_db` down, over a noise floor at `floor_db` dBFS.
    Podcast {
        seconds: f64,
        voices: Vec<Voice>,
        /// A stereo music bed (role music) under the whole programme.
        #[serde(default)]
        music: Option<Bed>,
        #[serde(default = "default_floor")]
        floor_db: f64,
        #[serde(default = "default_bleed")]
        bleed_db: f64,
        #[serde(default)]
        seed: u32,
    },
    /// Music stems, one stereo track each (role music).
    Music {
        seconds: f64,
        stems: Vec<Stem>,
        #[serde(default = "default_bpm")]
        bpm: f64,
        #[serde(default)]
        seed: u32,
    },
    /// Parts for a video: one mono file per voiceover line, and a music file.
    Video {
        lines: Vec<Line>,
        music: VideoMusic,
        #[serde(default)]
        seed: u32,
    },
}

/// A voiceover line, `audio/<id>.wav`. The lines with `at_s` are placed there on one voice track
/// `vo`; for the others only the file is written (the goal says where they go).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub id: String,
    pub seconds: f64,
    pub level_db: f64,
    #[serde(default)]
    pub f0: Option<f64>,
    #[serde(default)]
    pub at_s: Option<f64>,
}

/// A stereo music track `music`: `bars` bars of 4/4 from a downbeat, then a part of the next
/// (`cut_after`) or, with `tail_s`, a last chord dying away.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoMusic {
    pub bars: u32,
    #[serde(default = "default_bpm")]
    pub bpm: f64,
    pub level_db: f64,
    /// Put a part this loud on the sides only (out of phase left to right): wide music.
    #[serde(default)]
    pub sides_db: Option<f64>,
    /// A noise swell this long before the first downbeat.
    #[serde(default)]
    pub lead_in_s: f64,
    /// Where in the bar after the last whole one the file stops, 0..1.
    #[serde(default = "default_cut_after")]
    pub cut_after: f64,
    /// End on a hit and a chord dying away over this long, instead of stopping in a bar.
    #[serde(default)]
    pub tail_s: Option<f64>,
}

fn default_floor() -> f64 { -70.0 }
fn default_bleed() -> f64 { -30.0 }
fn default_bpm() -> f64 { 100.0 }
fn default_cut_after() -> f64 { 0.5 }

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    pub id: String,
    /// Speech level, dBFS (roughly the RMS while talking).
    pub level_db: f64,
    /// When this voice talks, `[start, end]` seconds.
    pub talk: Vec<[f64; 2]>,
    /// Pitch, Hz (default 140).
    #[serde(default)]
    pub f0: Option<f64>,
    /// A level per talk span, dB on top of `level_db`: a speaker who moves about at the mic.
    #[serde(default)]
    pub span_db: Vec<f64>,
    /// A resonance in the whole voice, as a small or boxy room gives it.
    #[serde(default)]
    pub resonance: Option<Peak>,
    /// A steady 50 Hz rumble this loud under it, dBFS.
    #[serde(default)]
    pub rumble_db: Option<f64>,
}

/// A peak filter (a bell).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peak {
    pub hz: f64,
    pub db: f64,
    pub q: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bed {
    #[serde(default = "default_music_id")]
    pub id: String,
    pub level_db: f64,
}
fn default_music_id() -> String { "music".into() }

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StemKind {
    Drums,
    Bass,
    Chords,
    Lead,
    Pad,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stem {
    pub id: String,
    pub kind: StemKind,
    /// Level, dBFS (roughly the RMS).
    pub level_db: f64,
}

/// xorshift32 noise in [-1, 1).
struct Noise(u32);
impl Noise {
    fn new(seed: u32) -> Self { Noise(seed.wrapping_mul(2_654_435_761).max(1)) }
    fn next(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x as f64 / u32::MAX as f64 * 2.0 - 1.0
    }
}

fn db(x: f64) -> f64 { 10f64.powf(x / 20.0) }

/// One voice, alone: a buzzy pitched source plus breath noise, shaped into syllables (about 4 a
/// second, with short dips between them) inside the talk spans, scaled to about `level_db` RMS.
fn voice(v: &Voice, n: usize, seed: u32) -> Vec<f64> {
    let mut nz = Noise::new(seed);
    let f0 = v.f0.unwrap_or(140.0);
    let mut phase = 0.0f64;
    let mut out = vec![0.0; n];
    for (i, o) in out.iter_mut().enumerate() {
        let t = i as f64 / SR as f64;
        let Some(&[s, _]) = v.talk.iter().find(|[s, e]| t >= *s && t < *e) else { continue };
        // a slow pitch drift and syllables
        let f = f0 * (1.0 + 0.06 * (TAU * 0.7 * t).sin());
        phase += TAU * f / SR as f64;
        let mut buzz = 0.0;
        for h in 1..=8 {
            buzz += (h as f64 * phase).sin() / h as f64;
        }
        let syl = (TAU * 3.7 * (t - s)).sin().abs().powf(0.6);
        // fade in and out over 30 ms at the span edges
        let edge = ((t - s) / 0.03).min(1.0);
        *o = (0.55 * buzz * 0.5 + 0.45 * nz.next()) * syl * edge;
    }
    // ends of spans: fade out
    for [_, e] in &v.talk {
        let end = ((e * SR as f64) as usize).min(n);
        let fade = (0.03 * SR as f64) as usize;
        for k in 0..fade.min(end) {
            out[end - 1 - k] *= k as f64 / fade as f64;
        }
    }
    if let Some(p) = &v.resonance { peak(&mut out, p); }
    normalize_active(&mut out, v.level_db);
    for ([s, e], g) in v.talk.iter().zip(&v.span_db) {
        let at = |t: f64| ((t * SR as f64) as usize).min(n);
        for x in &mut out[at(*s)..at(*e)] { *x *= db(*g); }
    }
    out
}

/// RBJ peaking filter, in place.
fn peak(x: &mut [f64], p: &Peak) {
    let a = 10f64.powf(p.db / 40.0);
    let (sin, cos) = (TAU * p.hz / SR as f64).sin_cos();
    let alpha = sin / (2.0 * p.q);
    let a0 = 1.0 + alpha / a;
    let (b0, b1, b2) = ((1.0 + alpha * a) / a0, -2.0 * cos / a0, (1.0 - alpha * a) / a0);
    let a2 = (1.0 - alpha / a) / a0;
    let (mut z1, mut z2) = (0.0, 0.0);
    for v in x.iter_mut() {
        let y = b0 * *v + z1;
        z1 = b1 * *v - b1 * y + z2;
        z2 = b2 * *v - a2 * y;
        *v = y;
    }
}

/// Scale so the RMS over the non-silent samples is `level_db`.
fn normalize_active(x: &mut [f64], level_db: f64) {
    let (mut sum, mut cnt) = (0.0, 0usize);
    for v in x.iter().filter(|v| v.abs() > 1e-9) {
        sum += v * v;
        cnt += 1;
    }
    if cnt == 0 { return; }
    let k = db(level_db) / (sum / cnt as f64).sqrt();
    for v in x.iter_mut() { *v *= k; }
}

fn note(semitones_from_a4: f64) -> f64 { 440.0 * 2f64.powf(semitones_from_a4 / 12.0) }

/// A stem, stereo (left, right).
fn stem(s: &Stem, n: usize, bpm: f64, seed: u32) -> (Vec<f64>, Vec<f64>) {
    let mut nz = Noise::new(seed);
    let beat = 60.0 / bpm;
    let bar = 4.0 * beat;
    // A minor, F, C, G (roots in semitones from A4)
    let roots = [-12.0, -16.0, -9.0, -14.0];
    let triads: [[f64; 3]; 4] = [[0.0, 3.0, 7.0], [-4.0, 0.0, 3.0], [3.0, 7.0, 10.0], [-2.0, 2.0, 5.0]];
    let scale = [0.0, 3.0, 5.0, 7.0, 10.0, 12.0];
    let mut melody = Noise::new(seed ^ 0x5a5a);
    let lead_notes: Vec<f64> = (0..((n as f64 / SR as f64 / (beat / 2.0)) as usize + 2)).map(|_| scale[((melody.next() + 1.0) * 3.0) as usize % 6]).collect();
    let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
    for i in 0..n {
        let t = i as f64 / SR as f64;
        let b = (t / bar) as usize % 4;
        let in_beat = t % beat;
        let (x, pan): (f64, f64) = match s.kind {
            StemKind::Drums => {
                let kick = (-in_beat * 18.0).exp() * (TAU * (50.0 + 60.0 * (-in_beat * 30.0).exp()) * in_beat).sin();
                let off = (t + beat / 2.0) % beat;
                let hat = (-off * 60.0).exp() * nz.next() * 0.4;
                (kick + hat, 0.0)
            }
            StemKind::Bass => {
                let f = note(roots[b] - 12.0);
                ((TAU * f * t).sin() * (0.6 + 0.4 * (-in_beat * 4.0).exp()), 0.0)
            }
            StemKind::Chords => {
                let tri = &triads[b];
                let x: f64 = tri.iter().map(|st| (TAU * note(st - 12.0) * t).sin()).sum::<f64>() / 3.0;
                (x * (0.5 + 0.5 * (-(t % (beat * 2.0)) * 2.0).exp()), -0.3)
            }
            StemKind::Lead => {
                let k = (t / (beat / 2.0)) as usize;
                let f = note(lead_notes[k % lead_notes.len()]);
                let in_note = t % (beat / 2.0);
                ((TAU * f * t).sin() * (-in_note * 5.0).exp().max(0.2), 0.35)
            }
            StemKind::Pad => {
                let tri = &triads[b];
                let x: f64 = tri.iter().map(|st| (TAU * note(*st) * t).sin() + (TAU * note(*st) * 1.003 * t).sin()).sum::<f64>() / 6.0;
                (x * (0.7 + 0.3 * (TAU * 0.25 * t).sin()), 0.0)
            }
        };
        l[i] = x * (1.0 - pan).min(1.0);
        r[i] = x * (1.0 + pan).min(1.0);
    }
    // scale to level_db RMS (both channels)
    let rms = ((l.iter().chain(&r).map(|v| v * v).sum::<f64>()) / (2 * n).max(1) as f64).sqrt();
    if rms > 0.0 {
        let k = db(s.level_db) / rms;
        for v in l.iter_mut().chain(r.iter_mut()) { *v *= k; }
    }
    (l, r)
}

fn write(path: &Path, channels: u16, samples: &[f64]) -> Result<(), OpError> {
    let spec = WavSpec { channels, sample_rate: SR as u32, format: SampleFormat::F32 };
    let s: Vec<f32> = samples.iter().map(|&x| x.clamp(-1.0, 1.0) as f32).collect();
    tapehand_wavio::write_file(path, &spec, &s).map_err(|e| OpError::Io(format!("cannot write {}: {e}", path.display())))
}

fn interleave(l: &[f64], r: &[f64]) -> Vec<f64> { l.iter().zip(r).flat_map(|(a, b)| [*a, *b]).collect() }

/// Generate the input's audio under `<dir>/audio/` and a project `<dir>/<name>.tapeh.json` with
/// one track per file (through the ops, so hashes are recorded). Returns the project file.
pub fn generate(input: &Input, dir: &Path, name: &str) -> Result<std::path::PathBuf, OpError> {
    let audio = dir.join("audio");
    std::fs::create_dir_all(&audio).map_err(|e| OpError::Io(format!("cannot create {}: {e}", audio.display())))?;
    let project = dir.join(format!("{name}.tapeh.json"));
    tapehand_ops::run_file(&project, "init", json!({ "force": true }), false)?;
    let add = |id: &str, role: &str| tapehand_ops::run_file(&project, "add-track", json!({ "file": format!("audio/{id}.wav"), "id": id, "role": role }), false);
    match input {
        Input::Podcast { seconds, voices, music, floor_db, bleed_db, seed } => {
            let n = (seconds * SR as f64) as usize;
            let dry: Vec<Vec<f64>> = voices.iter().enumerate().map(|(k, v)| voice(v, n, seed.wrapping_add(17 * k as u32 + 1))).collect();
            for (k, v) in voices.iter().enumerate() {
                let mut nz = Noise::new(seed.wrapping_add(1000 + k as u32));
                let fl = db(*floor_db);
                let bl = db(*bleed_db);
                let rumble = v.rumble_db.map_or(0.0, |d| db(d) * std::f64::consts::SQRT_2);
                let x: Vec<f64> = (0..n)
                    .map(|i| dry[k][i] + bl * dry.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, d)| d[i]).sum::<f64>() + fl * nz.next() + rumble * (TAU * 50.0 * i as f64 / SR as f64).sin())
                    .collect();
                write(&audio.join(format!("{}.wav", v.id)), 1, &x)?;
                add(&v.id, "voice")?;
            }
            if let Some(m) = music {
                let a = Stem { id: m.id.clone(), kind: StemKind::Pad, level_db: m.level_db };
                let b = Stem { id: m.id.clone(), kind: StemKind::Bass, level_db: m.level_db - 6.0 };
                let (pl, pr) = stem(&a, n, 90.0, seed.wrapping_add(77));
                let (bl, br) = stem(&b, n, 90.0, seed.wrapping_add(78));
                let (l, r): (Vec<f64>, Vec<f64>) = (0..n).map(|i| (pl[i] + bl[i], pr[i] + br[i])).unzip();
                write(&audio.join(format!("{}.wav", m.id)), 2, &interleave(&l, &r))?;
                add(&m.id, "music")?;
            }
        }
        Input::Music { seconds, stems, bpm, seed } => {
            let n = (seconds * SR as f64) as usize;
            for (k, s) in stems.iter().enumerate() {
                let (l, r) = stem(s, n, *bpm, seed.wrapping_add(31 * k as u32 + 5));
                write(&audio.join(format!("{}.wav", s.id)), 2, &interleave(&l, &r))?;
                add(&s.id, "music")?;
            }
        }
        Input::Video { lines, music, seed } => {
            let mut placed = false;
            for (k, line) in lines.iter().enumerate() {
                let n = (line.seconds * SR as f64) as usize;
                let v = Voice { id: line.id.clone(), level_db: line.level_db, talk: vec![[0.0, line.seconds]], f0: line.f0, ..Voice::default() };
                let mut nz = Noise::new(seed.wrapping_add(1000 + k as u32));
                let x: Vec<f64> = voice(&v, n, seed.wrapping_add(17 * k as u32 + 1)).iter().map(|s| s + db(default_floor()) * nz.next()).collect();
                let file = format!("audio/{}.wav", line.id);
                write(&dir.join(&file), 1, &x)?;
                let Some(at) = line.at_s else { continue };
                let start = (at * SR as f64).round() as u64;
                if placed {
                    tapehand_ops::run_file(&project, "clip", json!({ "action": "add", "track": "vo", "file": file, "start": start }), false)?;
                } else {
                    tapehand_ops::run_file(&project, "add-track", json!({ "file": file, "id": "vo", "role": "voice", "start": start }), false)?;
                }
                placed = true;
            }
            let bar = 4.0 * 60.0 / music.bpm;
            let body = (music.bars as f64 * bar * SR as f64) as usize;
            let n = match music.tail_s {
                Some(t) => body + (t * SR as f64) as usize,
                None => ((music.bars as f64 + music.cut_after) * bar * SR as f64) as usize,
            };
            let part = |kind, level_db| stem(&Stem { id: "music".into(), kind, level_db }, n, music.bpm, seed.wrapping_add(77));
            let (chords, bass, drums) = (part(StemKind::Chords, music.level_db), part(StemKind::Bass, music.level_db - 4.0), part(StemKind::Drums, music.level_db - 6.0));
            let mut l: Vec<f64> = (0..n).map(|i| chords.0[i] + bass.0[i] + drums.0[i]).collect();
            let mut r: Vec<f64> = (0..n).map(|i| chords.1[i] + bass.1[i] + drums.1[i]).collect();
            if let Some(s) = music.sides_db {
                let pad = part(StemKind::Pad, s).0;
                for i in 0..n {
                    l[i] += pad[i];
                    r[i] -= pad[i];
                }
            }
            if let Some(t) = music.tail_s {
                let beat = (bar / 4.0 * SR as f64) as usize;
                for i in body..n {
                    let g = (-5.0 * (i - body) as f64 / (t * SR as f64)).exp();
                    // only the first hit: no more drums after it
                    let d = if i - body < beat / 2 { 0.0 } else { drums.0[i] };
                    l[i] = (l[i] - d) * g;
                    r[i] = (r[i] - d) * g;
                }
            }
            let lead = (music.lead_in_s * SR as f64) as usize;
            if lead > 0 {
                let mut nz = Noise::new(seed.wrapping_add(4711));
                let swell: Vec<f64> = (0..lead).map(|i| db(music.level_db) * (i as f64 / lead as f64).powi(2) * nz.next()).collect();
                l = swell.iter().copied().chain(l).collect();
                r = swell.iter().map(|x| -x * 0.5).chain(r).collect();
            }
            write(&audio.join("music.wav"), 2, &interleave(&l, &r))?;
            add("music", "music")?;
        }
    }
    Ok(project)
}
