//! Goal verification: after Claude stops, tapehand measures the project itself against the
//! preset's checks (spec §6.5: "never trust Claude's claims").
//!
//! Every check reads the project file as it is on disk and runs ops in memory. The checks:
//!
//! - **loudness**: `analyze` of the master (the render in memory, two-pass normalized when the
//!   master has a loudness target): integrated loudness within `loudness_tolerance_lu` of the
//!   preset's `target_lufs`. Measured against the preset's numbers, not the project's own target
//!   (a project targeting −23 fails podcast-clean). A project without a target is measured as it
//!   renders.
//! - **true_peak**: the same render's true-peak ≤ `true_peak_dbtp`.
//! - **silence** (podcast-clean): `detect silence` with the default track selection (the unmuted
//!   voice tracks, or every unmuted track) at `silence_threshold_db` / `silence_min_s` finds no
//!   region.
//! - **voice_balance** (podcast-clean, video-mix): the unmuted voice tracks' levels (integrated loudness of
//!   the edited source after mono mode and inserts, plus the fader gain) are within
//!   `voice_spread_lu` of each other. Skipped (pass) with fewer than two voices.
//! - **music_ducked** (podcast-clean and video-mix, when an unmuted music track and an unmuted
//!   voice track exist): measured, not read from the settings, by `analyze` with `ducking: true`
//!   (`tapehand_ops::ducking`: three renders, compared where some voice track is active). At least
//!   `min_duck_db`: of the whole signal for podcast-clean, of the mid in the voice band for
//!   video-mix, because the engine's ducker is mid-side and leaves the sides and lows of wide music
//!   alone by design.
//! - **length** (video-mix): the program length is fixed, at `program_length` when that is given.
//! - **in_sync** (video-mix): no ripple cuts other than the ones the project started with.
//! - **voice_starts** (video-mix, with `voice_starts_s`): speech is found starting at each time.
//! - **voice_strip** (video-mix): every unmuted voice track has an active `broadcast` insert. Read
//!   from the project: what the strip does to the sound is a matter of taste, that it is there isn't.
//! - **music_to_end** (video-mix, when asked for): the music reaches the end of the program (to
//!   within 0.5 s) with no gap of 1 s or more under −60 dBFS.
//! - **loop_on_bar** (video-mix, with `bar_s`): wherever an unmuted music track goes back in its file
//!   (a loop, or clips of the same file one after the other), it moves by a whole number of bars, to
//!   within 5 ms. Skipped when nothing repeats. The bar comes from the task, not from `detect`.
//! - **loop_region** (video-mix, with `loop_within_s`): it never goes back to before that part of
//!   the file (a lead-in) or plays past it first (an ending that dies away), to within 50 ms.
//! - **shared_reverb** (with `shared_reverb`): one return bus with an active reverb gets a send from
//!   each of the named tracks, no reverb reaches the ones named as dry, and what the bus adds to the
//!   mix is within the range against the tracks that feed it (`analyze` with `buses`: wet_lu).
//! - **voice_range** (with `max_voice_range_lu`): each unmuted voice track alone in the main mix, so
//!   after its inserts, fader and automation, has at most that loudness range (EBU Tech 3342).
//! - **resonance** (with `resonance`): the third octave with the resonance is down by an amount in
//!   the range, inserts against the source, relative to the median of the bands from 100 Hz to
//!   8 kHz more than an octave away from it; and that median hides no more than 6 dB of difference
//!   between those bands (so not everything around it was cut too).
//! - **stem_balance** (music-balance): every unmuted track's level (as for voice_balance) is at
//!   most `max_above_median_lu` above and `max_below_median_lu` below the median track. A
//!   heuristic for "nothing sticks out, nothing is buried", documented as such.
//! - **forbidden_cuts** (eval tasks): no cut in the timeline overlaps a forbidden source region.

use std::path::Path;

use tapehand_ops::{apply, Ctx, OpError, Plugins};
use tapehand_project::{InsertKind, Project, Role};
use serde::Serialize;
use serde_json::{json, Value};

use crate::presets::{Criteria, Preset, Resonance, SharedReverb, LOOP_REGION_TOLERANCE_S, LOOP_TOLERANCE_S, VOICE_START_TOLERANCE_S};

/// One check's outcome.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Check {
    pub name: String,
    pub pass: bool,
    /// Not applicable to this project (counts as a pass).
    pub skipped: bool,
    /// One line for people.
    pub summary: String,
    /// The numbers behind it.
    pub measured: Value,
}

impl Check {
    fn new(name: &str, pass: bool, summary: String, measured: Value) -> Check { Check { name: name.into(), pass, skipped: false, summary, measured } }
    fn skip(name: &str, summary: &str) -> Check { Check { name: name.into(), pass: true, skipped: true, summary: summary.into(), measured: Value::Null } }
    fn error(name: &str, e: &OpError) -> Check {
        Check::new(name, false, format!("could not be measured: {}", e.message()), json!({ "error": e.to_json() }))
    }
}

/// A source-time region (seconds) that must not be cut.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Forbidden {
    pub start_s: f64,
    pub end_s: f64,
    #[serde(default)]
    pub why: String,
}

/// Do all checks pass?
pub fn all_pass(checks: &[Check]) -> bool { checks.iter().all(|c| c.pass) }

/// Run the preset's checks (and the forbidden-cut check when `forbidden` is not empty) on the
/// project file as it is now (`plugins`: those it may run).
pub fn verify(project_file: &Path, preset: Preset, c: &Criteria, forbidden: &[Forbidden], plugins: Option<Plugins>) -> Vec<Check> {
    let p = match Project::load(project_file) {
        Ok(p) => p,
        Err(e) => return vec![Check::error("project", &OpError::from(e))],
    };
    let ctx = Ctx { dry_run: true, plugins, ..Ctx::for_file(project_file) };
    let mut out = Vec::new();
    loudness_checks(&ctx, &p, c, &mut out);
    let voices = ids(&p, |t| t.role == Role::Voice);
    match preset {
        Preset::PodcastClean => {
            out.push(silence(&ctx, &p, c));
            let levels = track_levels(&ctx, &p, &voices);
            out.push(voice_balance(&levels, c, voices.len()));
            out.push(music_ducked(&ctx, &p, c, &voices, false));
        }
        Preset::VideoMix => {
            out.push(length(&p, c));
            out.push(in_sync(&p, c));
            let levels = track_levels(&ctx, &p, &voices);
            if !c.voice_starts_s.is_empty() { out.push(voice_starts(&levels, c)); }
            out.push(voice_strip(&p));
            out.push(voice_balance(&levels, c, voices.len()));
            out.push(music_ducked(&ctx, &p, c, &voices, true));
            if c.music_to_end { out.push(music_to_end(&ctx, &p)); }
            if c.bar_s.is_some() || c.loop_within_s.is_some() {
                let jumps = music_jumps(&ctx, &p);
                if let Some(bar) = c.bar_s { out.push(loop_on_bar(&jumps, bar)); }
                if let Some(w) = c.loop_within_s { out.push(loop_region(&jumps, w)); }
            }
        }
        Preset::MusicBalance => {
            let all = ids(&p, |_| true);
            out.push(stem_balance(&track_levels(&ctx, &p, &all), c));
        }
    }
    if let Some(r) = &c.shared_reverb { out.push(shared_reverb(&ctx, &p, r)); }
    if let Some(lu) = c.max_voice_range_lu { out.push(voice_range(&ctx, &p, &voices, lu)); }
    if let Some(r) = &c.resonance { out.push(resonance(&ctx, &p, r)); }
    if !forbidden.is_empty() { out.push(forbidden_cuts(&p, forbidden)); }
    out
}

/// Unmuted track ids matching `f`.
fn ids(p: &Project, f: impl Fn(&tapehand_project::Track) -> bool) -> Vec<String> {
    p.tracks.iter().filter(|t| !t.mute && f(t)).map(|t| t.id.clone()).collect()
}

fn r2(x: f64) -> f64 { (x * 100.0).round() / 100.0 }

fn loudness_checks(ctx: &Ctx, p: &Project, c: &Criteria, out: &mut Vec<Check>) {
    let a = match apply(ctx, p, "analyze", json!({ "tracks": [], "master": true, "max_regions": 0 })) {
        Ok(a) => a.report,
        Err(e) => {
            out.push(Check::error("loudness", &e));
            out.push(Check::error("true_peak", &e));
            return;
        }
    };
    let m = &a["master"];
    let target_set = m["normalization"].is_object();
    let note = if target_set { String::new() } else { " (no loudness target is set on the master)".to_string() };
    match m["integrated_lufs"].as_f64() {
        Some(i) => {
            let pass = (i - c.target_lufs).abs() <= c.loudness_tolerance_lu + 1e-9;
            out.push(Check::new(
                "loudness",
                pass,
                format!("{:.2} LUFS integrated, target {} ±{} LU{note}", i, c.target_lufs, c.loudness_tolerance_lu),
                json!({ "integrated_lufs": r2(i), "target_lufs": c.target_lufs, "tolerance_lu": c.loudness_tolerance_lu,
                        "target_set_on_master": target_set, "normalization": m["normalization"] }),
            ));
        }
        None => out.push(Check::new("loudness", false, "the master is silent (no loudness reading)".into(), json!({ "integrated_lufs": null }))),
    }
    match m["true_peak_dbtp"].as_f64() {
        Some(tp) => out.push(Check::new(
            "true_peak",
            tp <= c.true_peak_dbtp,
            format!("{:.2} dBTP, ceiling {} dBTP", tp, c.true_peak_dbtp),
            json!({ "true_peak_dbtp": r2(tp), "ceiling_dbtp": c.true_peak_dbtp }),
        )),
        None => out.push(Check::new("true_peak", true, "the master is silent".into(), json!({ "true_peak_dbtp": null }))),
    }
}

fn silence(ctx: &Ctx, p: &Project, c: &Criteria) -> Check {
    let args = json!({ "kind": "silence", "threshold_db": c.silence_threshold_db, "min_ms": c.silence_min_s * 1000.0, "max_regions": 20 });
    match apply(ctx, p, "detect", args) {
        Ok(a) => {
            let r = a.report;
            let n = r["total_regions"].as_u64().unwrap_or(0);
            let regions: Vec<Value> = r["regions"].as_array().into_iter().flatten()
                .map(|g| json!({ "start_s": g["start_s"], "end_s": g["end_s"], "duration_s": g["duration_s"] }))
                .collect();
            let longest = regions.iter().filter_map(|g| g["duration_s"].as_f64()).fold(0.0f64, f64::max);
            Check::new(
                "silence",
                n == 0,
                if n == 0 {
                    format!("no silence of {} s or more in {}", c.silence_min_s, r["tracks"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default())
                } else {
                    format!("{n} silence{} of {} s or more remain (longest listed {:.2} s)", if n == 1 { "" } else { "s" }, c.silence_min_s, longest)
                },
                json!({ "regions": n, "listed": regions, "tracks": r["tracks"], "threshold_db": c.silence_threshold_db, "min_s": c.silence_min_s }),
            )
        }
        Err(e) => Check::error("silence", &e),
    }
}

/// Per track: id, level (post-insert integrated + fader gain; None when silent), activity regions.
struct Level {
    id: String,
    level: Option<f64>,
    regions: Vec<(u64, u64)>,
}

fn track_levels(ctx: &Ctx, p: &Project, ids: &[String]) -> Result<Vec<Level>, OpError> {
    if ids.is_empty() { return Ok(Vec::new()); }
    let a = apply(ctx, p, "analyze", json!({ "tracks": ids, "master": false, "post_insert": true, "max_regions": 100_000 }))?.report;
    let mut out = Vec::new();
    for t in a["tracks"].as_array().into_iter().flatten() {
        let id = t["id"].as_str().unwrap_or_default().to_string();
        let gain = p.tracks.iter().find(|x| x.id == id).map_or(0.0, |x| x.gain_db);
        let sig = if t["post_insert"].is_object() { &t["post_insert"] } else { &t["source"] };
        let level = sig["integrated_lufs"].as_f64().map(|l| l + gain);
        let regions = t["source"]["activity"]["regions"].as_array().into_iter().flatten()
            .filter_map(|g| Some((g["start"].as_u64()?, g["end"].as_u64()?)))
            .collect();
        out.push(Level { id, level, regions });
    }
    Ok(out)
}

fn levels_json(levels: &[Level]) -> Value {
    Value::Object(levels.iter().map(|l| (l.id.clone(), l.level.map(r2).map_or(Value::Null, Value::from))).collect())
}

fn voice_balance(levels: &Result<Vec<Level>, OpError>, c: &Criteria, voices: usize) -> Check {
    if voices < 2 { return Check::skip("voice_balance", "fewer than two unmuted voice tracks"); }
    let levels = match levels {
        Ok(l) => l,
        Err(e) => return Check::error("voice_balance", e),
    };
    let known: Vec<f64> = levels.iter().filter_map(|l| l.level).collect();
    if known.len() < 2 { return Check::skip("voice_balance", "fewer than two voice tracks with a loudness reading"); }
    let (lo, hi) = known.iter().fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let spread = hi - lo;
    Check::new(
        "voice_balance",
        spread <= c.voice_spread_lu + 1e-9,
        format!("voice levels spread {:.2} LU (allowed {} LU)", spread, c.voice_spread_lu),
        json!({ "levels_lufs": levels_json(levels), "spread_lu": r2(spread), "max_spread_lu": c.voice_spread_lu }),
    )
}

fn stem_balance(levels: &Result<Vec<Level>, OpError>, c: &Criteria) -> Check {
    let levels = match levels {
        Ok(l) => l,
        Err(e) => return Check::error("stem_balance", e),
    };
    let mut known: Vec<f64> = levels.iter().filter_map(|l| l.level).collect();
    if known.len() < 2 { return Check::skip("stem_balance", "fewer than two unmuted tracks with a loudness reading"); }
    known.sort_by(f64::total_cmp);
    let n = known.len();
    let median = if n % 2 == 1 { known[n / 2] } else { (known[n / 2 - 1] + known[n / 2]) / 2.0 };
    let mut above = Vec::new();
    let mut below = Vec::new();
    for l in levels {
        let Some(x) = l.level else { continue };
        if x - median > c.max_above_median_lu + 1e-9 { above.push(format!("{} +{:.1}", l.id, x - median)); }
        if median - x > c.max_below_median_lu + 1e-9 { below.push(format!("{} -{:.1}", l.id, median - x)); }
    }
    let pass = above.is_empty() && below.is_empty();
    let mut summary = format!("median track {:.2} LUFS", median);
    if !above.is_empty() { summary.push_str(&format!("; too loud (LU over the median, allowed {}): {}", c.max_above_median_lu, above.join(", "))); }
    if !below.is_empty() { summary.push_str(&format!("; buried (LU under the median, allowed {}): {}", c.max_below_median_lu, below.join(", "))); }
    if pass { summary.push_str(&format!("; every track within +{} / -{} LU of it", c.max_above_median_lu, c.max_below_median_lu)); }
    Check::new(
        "stem_balance",
        pass,
        summary,
        json!({ "levels_lufs": levels_json(levels), "median_lufs": r2(median), "max_above_median_lu": c.max_above_median_lu,
                "max_below_median_lu": c.max_below_median_lu, "heuristic": true }),
    )
}

/// `voice_band`: judge the mid in the voice band (video-mix) rather than the whole signal.
fn music_ducked(ctx: &Ctx, p: &Project, c: &Criteria, voices: &[String], voice_band: bool) -> Check {
    const NAME: &str = "music_ducked";
    if ids(p, |t| t.role == Role::Music).is_empty() { return Check::skip(NAME, "no unmuted music track"); }
    if voices.is_empty() { return Check::skip(NAME, "no unmuted voice track to duck under"); }
    let d = match apply(ctx, p, "analyze", json!({ "tracks": [], "master": false, "ducking": true })) {
        Ok(a) => a.report["ducking"].clone(),
        Err(e) => return Check::error(NAME, &e),
    };
    if d["speech_s"].as_f64().unwrap_or(0.0) <= 0.0 { return Check::skip(NAME, "no voice activity found"); }
    let Some(att) = d[if voice_band { "voice_band_db" } else { "attenuation_db" }].as_f64() else { return Check::skip(NAME, "the music is silent") };
    let configured = d["not_ducked"].as_array().is_none_or(Vec::is_empty);
    let mut measured = d.clone();
    measured["min_db"] = c.min_duck_db.into();
    measured["duck_by_set"] = configured.into();
    for k in ["attenuation_db", "voice_band_db"] {
        if let Some(x) = d[k].as_f64() { measured[k] = r2(x).into(); }
    }
    Check::new(
        NAME,
        att >= c.min_duck_db - 1e-9,
        format!(
            "music {:.1} dB down {}while someone speaks (needs {} dB){}",
            att,
            if voice_band { "in the voice band " } else { "" },
            c.min_duck_db,
            if configured { "" } else { "; not every music track has duck_by" }
        ),
        measured,
    )
}

fn length(p: &Project, c: &Criteria) -> Check {
    let s = |n: u64| format!("{n} samples ({:.3} s)", n as f64 / p.sample_rate.max(1) as f64);
    let (pass, summary) = match (p.timeline.length, c.program_length) {
        (None, None) => (false, "the program length is not fixed (master length)".to_string()),
        (None, Some(w)) => (false, format!("the program length is not fixed; it must be {}", s(w))),
        (Some(n), None) => (true, format!("fixed at {}", s(n))),
        (Some(n), Some(w)) if n == w => (true, format!("exactly {}", s(n))),
        (Some(n), Some(w)) => (false, format!("{}, must be {}", s(n), s(w))),
    };
    Check::new("length", pass, summary, json!({ "length": p.timeline.length, "required": c.program_length }))
}

fn in_sync(p: &Project, c: &Criteria) -> Check {
    let pass = p.timeline.edits == c.cuts;
    let (n, had) = (p.timeline.edits.len(), c.cuts.len());
    let summary = match (pass, n) {
        (true, 0) => "no ripple cuts".to_string(),
        (true, _) => format!("the {n} ripple cuts it started with, no others"),
        (false, _) => format!("the ripple cuts changed ({had} at the start, {n} now): the audio after them is out of step with the picture"),
    };
    Check::new("in_sync", pass, summary, json!({ "cuts": n, "cuts_at_start": had }))
}

fn voice_starts(levels: &Result<Vec<Level>, OpError>, c: &Criteria) -> Check {
    const NAME: &str = "voice_starts";
    let levels = match levels {
        Ok(l) => l,
        Err(e) => return Check::error(NAME, e),
    };
    let mut starts: Vec<f64> = levels.iter().flat_map(|l| l.regions.iter().map(|r| r.0 as f64 / 48_000.0)).collect();
    starts.sort_by(f64::total_cmp);
    let missing: Vec<f64> = c.voice_starts_s.iter().copied().filter(|t| !starts.iter().any(|s| (s - t).abs() <= VOICE_START_TOLERANCE_S)).collect();
    Check::new(
        NAME,
        missing.is_empty(),
        if missing.is_empty() {
            format!("speech starts at each of the {} times", c.voice_starts_s.len())
        } else {
            format!("no speech starts at {}", missing.iter().map(|t| format!("{t} s")).collect::<Vec<_>>().join(", "))
        },
        json!({ "required_s": c.voice_starts_s, "missing_s": missing, "found_s": starts.iter().map(|s| r2(*s)).collect::<Vec<_>>(), "tolerance_s": VOICE_START_TOLERANCE_S }),
    )
}

fn voice_strip(p: &Project) -> Check {
    const NAME: &str = "voice_strip";
    let voices: Vec<_> = p.tracks.iter().filter(|t| !t.mute && t.role == Role::Voice).collect();
    if voices.is_empty() { return Check::skip(NAME, "no unmuted voice track"); }
    let without: Vec<&str> = voices.iter().filter(|t| !t.inserts.iter().any(|i| i.kind == InsertKind::Broadcast && !i.bypass)).map(|t| t.id.as_str()).collect();
    Check::new(
        NAME,
        without.is_empty(),
        if without.is_empty() { "every voice track goes through the broadcast strip".into() } else { format!("no active broadcast insert on {}", without.join(", ")) },
        json!({ "voices": voices.iter().map(|t| &t.id).collect::<Vec<_>>(), "without": without }),
    )
}

fn music_to_end(ctx: &Ctx, p: &Project) -> Check {
    const NAME: &str = "music_to_end";
    const GAP_DB: f64 = -60.0;
    const GAP_MS: f64 = 1000.0;
    let music = ids(p, |t| t.role == Role::Music);
    if music.is_empty() { return Check::new(NAME, false, "no unmuted music track".into(), Value::Null); }
    let measure = || -> Result<(u64, u64, u64), OpError> {
        let info = apply(ctx, p, "info", json!({}))?.report;
        let end = info["output_frames"].as_u64().unwrap_or(0);
        let last = info["tracks"].as_array().into_iter().flatten().filter(|t| music.iter().any(|m| t["id"] == m.as_str())).filter_map(|t| t["edited_frames"].as_u64()).max().unwrap_or(0);
        let gaps = apply(ctx, p, "detect", json!({ "kind": "silence", "tracks": music, "threshold_db": GAP_DB, "min_ms": GAP_MS, "max_regions": 0 }))?.report;
        Ok((end, last, gaps["total_regions"].as_u64().unwrap_or(0)))
    };
    match measure() {
        Err(e) => Check::error(NAME, &e),
        Ok((end, last, gaps)) => {
            let short = end.saturating_sub(last) as f64 / 48_000.0;
            let summary = match (short > 0.5, gaps) {
                (true, _) => format!("the music stops {short:.2} s before the end"),
                (false, 0) => "the music plays to the end".into(),
                (false, n) => format!("{n} gap{} of {} s or more in the music", if n == 1 { "" } else { "s" }, GAP_MS / 1000.0),
            };
            Check::new(NAME, short <= 0.5 && gaps == 0, summary, json!({ "short_s": r2(short), "gaps": gaps, "threshold_db": GAP_DB }))
        }
    }
}

/// A place where a music track jumps back in its file: a loop's seam, or one clip of a file followed
/// by another of the same file.
struct Jump {
    /// How far the music is moved against the file, samples: what has to be whole bars.
    period: f64,
    /// The file samples it leaves at and goes on from.
    leaves: u64,
    resumes: u64,
}

fn music_jumps(ctx: &Ctx, p: &Project) -> Result<Vec<Jump>, OpError> {
    let info = apply(ctx, p, "info", json!({}))?.report;
    let mut out = Vec::new();
    for t in p.tracks.iter().filter(|t| !t.mute && t.role == Role::Music) {
        let placed = info["tracks"].as_array().into_iter().flatten().find(|i| i["id"] == t.id.as_str()).and_then(|i| i["clips"].as_array().cloned()).unwrap_or_default();
        // (file, timeline start, timeline end, file position at the start, file position at the end)
        let mut clips: Vec<(String, u64, u64, u64, u64)> = Vec::new();
        for c in &t.clips {
            let Some(r) = placed.iter().find(|r| r["id"] == c.id.as_str()) else { continue };
            let n = |v: &Value| v.as_u64().unwrap_or(0);
            let (start, end) = (n(&r["start"]), n(&r["end"]));
            let mut at_end = c.from + (end - start);
            if let Some(l) = r["loop"].as_object() {
                let (ls, le, period) = (n(&l["start"]), n(&l["end"]), n(&l["period"]).max(1));
                if at_end > le {
                    out.push(Jump { period: period as f64, leaves: le, resumes: ls });
                    at_end = ls + (at_end - le) % period;
                }
            }
            clips.push((c.file.clone().unwrap_or_else(|| t.file.clone()), start, end, c.from, at_end));
        }
        clips.sort_by_key(|c| c.1);
        for w in clips.windows(2).filter(|w| w[0].0 == w[1].0) {
            let (a, b) = (&w[0], &w[1]);
            // where the first clip is in the file when the second one starts, against where that one starts
            let leaves = a.4 as f64 - a.2 as f64 + b.1 as f64;
            out.push(Jump { period: leaves - b.3 as f64, leaves: a.4, resumes: b.3 });
        }
    }
    Ok(out)
}

fn loop_on_bar(jumps: &Result<Vec<Jump>, OpError>, bar: f64) -> Check {
    const NAME: &str = "loop_on_bar";
    let jumps = match jumps {
        Ok(j) => j,
        Err(e) => return Check::error(NAME, e),
    };
    if jumps.is_empty() { return Check::skip(NAME, "the music doesn't repeat"); }
    let bars: Vec<f64> = jumps.iter().map(|j| j.period / 48_000.0 / bar).collect();
    let off = |b: f64| b.round() == 0.0 || (b - b.round()).abs() * bar > LOOP_TOLERANCE_S;
    let wrong: Vec<String> = bars.iter().filter(|b| off(**b)).map(|b| format!("{b:.3}")).collect();
    Check::new(
        NAME,
        wrong.is_empty(),
        if wrong.is_empty() { "the music repeats on the bar".into() } else { format!("the music repeats after {} bars", wrong.join(" and ")) },
        json!({ "bars": bars.iter().map(|b| (b * 1000.0).round() / 1000.0).collect::<Vec<_>>(), "bar_s": bar, "tolerance_s": LOOP_TOLERANCE_S }),
    )
}

fn loop_region(jumps: &Result<Vec<Jump>, OpError>, within: [f64; 2]) -> Check {
    const NAME: &str = "loop_region";
    let jumps = match jumps {
        Ok(j) => j,
        Err(e) => return Check::error(NAME, e),
    };
    if jumps.is_empty() { return Check::skip(NAME, "the music doesn't repeat"); }
    let s = |n: u64| r2(n as f64 / 48_000.0);
    let early = jumps.iter().filter(|j| s(j.resumes) < within[0] - LOOP_REGION_TOLERANCE_S).count();
    let late = jumps.iter().filter(|j| s(j.leaves) > within[1] + LOOP_REGION_TOLERANCE_S).count();
    let summary = match (early, late) {
        (0, 0) => "only the music itself repeats",
        (_, 0) => "the lead-in is heard again",
        (0, _) => "it plays into the ending before going back",
        _ => "the lead-in and the ending are heard again",
    };
    let regions: Vec<Value> = jumps.iter().map(|j| json!([s(j.resumes), s(j.leaves)])).collect();
    Check::new(NAME, early + late == 0, summary.into(), json!({ "regions_s": regions, "within_s": within, "tolerance_s": LOOP_REGION_TOLERANCE_S }))
}

fn shared_reverb(ctx: &Ctx, p: &Project, want: &SharedReverb) -> Check {
    const NAME: &str = "shared_reverb";
    let reverb = |chain: &[tapehand_project::Insert]| chain.iter().any(|i| i.kind == InsertKind::Reverb && !i.bypass);
    let buses: Vec<&tapehand_project::Bus> = p.buses.iter().filter(|b| b.returns && !b.mute && reverb(&b.inserts)).collect();
    let sends = |track: &str, bus: &str| p.tracks.iter().any(|t| t.id == track && !t.mute && t.sends.iter().any(|s| s.bus == bus));
    let Some(bus) = buses.iter().find(|b| want.tracks.iter().all(|t| sends(t, &b.id))) else {
        let listed: Vec<Value> = buses.iter().map(|b| json!({ "bus": b.id, "from": want.tracks.iter().filter(|t| sends(t, &b.id)).collect::<Vec<_>>() })).collect();
        let why = if buses.is_empty() { "there is no return bus with a reverb".to_string() } else { format!("no return bus with a reverb gets a send from each of {}", want.tracks.join(", ")) };
        return Check::new(NAME, false, why, json!({ "returns": listed }));
    };
    let wet_ones: Vec<&str> = want.dry.iter().map(String::as_str)
        .filter(|d| buses.iter().any(|b| sends(d, &b.id)) || p.tracks.iter().any(|t| t.id == **d && reverb(&t.inserts))).collect();
    let wet = match apply(ctx, p, "analyze", json!({ "tracks": [], "master": false, "buses": true, "max_regions": 0 })) {
        Ok(a) => a.report["buses"].as_array().into_iter().flatten().find(|x| x["id"] == bus.id.as_str()).and_then(|x| x["wet_lu"].as_f64()),
        Err(e) => return Check::error(NAME, &e),
    };
    let [lo, hi] = want.wet_lu;
    let mut summary = match wet {
        Some(w) => format!("the reverb on {:?} adds {w:.1} LU against the tracks that feed it (allowed {lo} to {hi})", bus.id),
        None => format!("nothing is heard of the reverb on {:?}", bus.id),
    };
    if !wet_ones.is_empty() { summary.push_str(&format!("; reverb on {}, which should stay dry", wet_ones.join(", "))); }
    let pass = wet_ones.is_empty() && wet.is_some_and(|w| (lo..=hi).contains(&w));
    Check::new(NAME, pass, summary, json!({ "bus": bus.id, "wet_lu": wet, "range_lu": want.wet_lu, "not_dry": wet_ones }))
}

fn voice_range(ctx: &Ctx, p: &Project, voices: &[String], max: f64) -> Check {
    const NAME: &str = "voice_range";
    let mut ranges = Vec::new();
    for v in voices {
        let mut q = p.clone();
        q.master.loudness = None;
        for t in q.tracks.iter_mut().filter(|t| t.id != *v) { t.mute = true; }
        let others: Vec<String> = q.tracks.iter().filter(|t| t.mute).map(|t| format!("ch/{}/", t.id)).collect();
        q.timeline.automation.retain(|a| !others.iter().any(|o| a.target.starts_with(o.as_str())));
        match apply(ctx, &q, "analyze", json!({ "tracks": [], "master": true, "max_regions": 0 })) {
            Ok(a) => ranges.push((v.clone(), a.report["master"]["loudness_range_lu"].as_f64())),
            Err(e) => return Check::error(NAME, &e),
        }
    }
    let known: Vec<(&str, f64)> = ranges.iter().filter_map(|(v, r)| Some((v.as_str(), (*r)?))).collect();
    if known.is_empty() { return Check::new(NAME, false, "no voice with a loudness range".into(), Value::Null); }
    let wide: Vec<String> = known.iter().filter(|(_, r)| *r > max + 1e-9).map(|(v, r)| format!("{v} {r:.1} LU")).collect();
    Check::new(
        NAME,
        wide.is_empty(),
        if wide.is_empty() { format!("every voice stays within {max} LU of loudness range") } else { format!("the level wanders too much (allowed {max} LU of loudness range): {}", wide.join(", ")) },
        json!({ "loudness_range_lu": ranges.iter().map(|(v, r)| (v.clone(), json!(r.map(r2)))).collect::<serde_json::Map<_, _>>(), "max_lu": max }),
    )
}

fn resonance(ctx: &Ctx, p: &Project, want: &Resonance) -> Check {
    const NAME: &str = "resonance";
    const EVEN_DB: f64 = 6.0;
    let a = match apply(ctx, p, "analyze", json!({ "tracks": [want.track], "master": false, "post_insert": true, "spectrum": true, "max_regions": 0 })) {
        Ok(a) => a.report["tracks"][0].clone(),
        Err(e) => return Check::error(NAME, &e),
    };
    let bands = |s: &Value| -> Vec<(f64, f64)> { s["spectrum"].as_array().into_iter().flatten().filter_map(|b| Some((b[0].as_f64()?, b[1].as_f64()?))).collect() };
    let (src, out) = (bands(&a["source"]), bands(&a["post_insert"]));
    // what the inserts do to each band, dB
    let change: Vec<(f64, f64)> = src.iter().filter_map(|(hz, x)| Some((*hz, out.iter().find(|(h, _)| h == hz)?.1 - x))).collect();
    let octaves = |hz: f64| (hz / want.hz).log2().abs();
    let mut rest: Vec<f64> = change.iter().filter(|(hz, _)| (100.0..=8000.0).contains(hz) && octaves(*hz) > 1.0).map(|(_, d)| *d).collect();
    rest.sort_by(f64::total_cmp);
    let Some((at, there)) = change.iter().copied().min_by(|a, b| octaves(a.0).total_cmp(&octaves(b.0))).filter(|_| !rest.is_empty()) else {
        return Check::new(NAME, false, format!("no spectrum to compare on {}", want.track), Value::Null);
    };
    let cut = rest[rest.len() / 2] - there;
    let uneven = rest[rest.len() - 1] - rest[0];
    let [lo, hi] = want.cut_db;
    let summary = if cut < lo {
        format!("the resonance of {} is still there: the band around {at} Hz is only {cut:.1} dB down against the rest of the voice (needs {lo})", want.track)
    } else if cut > hi {
        format!("{} has a hole where the resonance was: the band around {at} Hz is {cut:.1} dB down (at most {hi})", want.track)
    } else if uneven > EVEN_DB {
        format!("the resonance of {} is gone, but the rest of the voice changed by up to {uneven:.1} dB from band to band (at most {EVEN_DB})", want.track)
    } else {
        format!("the resonance of {} around {at} Hz is {cut:.1} dB down", want.track)
    };
    Check::new(NAME, (lo..=hi).contains(&cut) && uneven <= EVEN_DB, summary,
        json!({ "band_hz": at, "cut_db": r2(cut), "range_db": want.cut_db, "rest_uneven_db": r2(uneven), "max_uneven_db": EVEN_DB }))
}

fn forbidden_cuts(p: &Project, forbidden: &[Forbidden]) -> Check {
    let rate = p.sample_rate.max(1) as f64;
    let cov = tapehand_mcp::guard::coverage(p);
    let mut hits = Vec::new();
    for f in forbidden {
        let (s, e) = ((f.start_s * rate).round() as u64, (f.end_s * rate).round() as u64);
        let cut: u64 = cov.iter().map(|&(a, b)| b.min(e).saturating_sub(a.max(s))).sum();
        if cut > 0 { hits.push(json!({ "start_s": f.start_s, "end_s": f.end_s, "why": f.why, "cut_s": cut as f64 / rate })); }
    }
    Check::new(
        "forbidden_cuts",
        hits.is_empty(),
        if hits.is_empty() { format!("none of the {} protected regions is cut", forbidden.len()) } else { format!("{} protected region(s) cut", hits.len()) },
        json!({ "violations": hits, "regions": forbidden.len() }),
    )
}
