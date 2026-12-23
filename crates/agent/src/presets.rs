//! Presets: explicit, machine-checkable goals (spec §6.5), the numbers [crate::verify] checks
//! and the text the prompt gives Claude.

use tapehand_project::Edit;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A goal preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// Spoken word: −16 LUFS / −1 dBTP, no silence over 1.5 s in the voice tracks, voices level
    /// with each other, a music bed ducked under speech.
    PodcastClean,
    /// Music stems: −14 LUFS / −1 dBTP, no stem far above (or buried under) the others.
    MusicBalance,
    /// Audio for a video or motion piece: exactly the picture's length and in sync with it (no
    /// ripple cuts), voices through the broadcast strip, music ducked under them by the mid-side
    /// ducker, −14 LUFS / −1 dBTP.
    VideoMix,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::PodcastClean, Preset::MusicBalance, Preset::VideoMix];

    pub fn name(self) -> &'static str {
        match self {
            Preset::PodcastClean => "podcast-clean",
            Preset::MusicBalance => "music-balance",
            Preset::VideoMix => "video-mix",
        }
    }

    pub fn parse(s: &str) -> Option<Preset> { Preset::ALL.into_iter().find(|p| p.name() == s.trim()) }

    /// The preset's criteria (spec O5 loudness defaults).
    pub fn criteria(self) -> Criteria {
        match self {
            Preset::PodcastClean => Criteria { target_lufs: -16.0, ..Criteria::base() },
            Preset::MusicBalance => Criteria { target_lufs: -14.0, ..Criteria::base() },
            // min_duck_db is measured in the voice band of the mid here, where the ducker works.
            Preset::VideoMix => Criteria { target_lufs: -14.0, min_duck_db: 6.0, ..Criteria::base() },
        }
    }

    /// The checks, as the prompt states them (what tapehand will verify afterwards).
    pub fn checks_text(self, c: &Criteria) -> String {
        let mut v = vec![format!(
            "loudness: the main mix renders at {} LUFS integrated, within ±{} LU (set the target with the `master` tool: target_lufs {}, \
             true_peak_dbtp {}; render normalizes in two passes).",
            c.target_lufs, c.loudness_tolerance_lu, c.target_lufs, c.true_peak_dbtp
        )];
        v.push(format!("true_peak: the main mix's true-peak is at or below {} dBTP.", c.true_peak_dbtp));
        match self {
            Preset::PodcastClean => {
                v.push(format!(
                    "silence: `detect` kind silence (default settings: the unmuted voice tracks, below {} dBFS for at least {} s) finds no \
                     region. Trim each long silence to about 0.5 s (detect's suggested_ops do exactly that); don't cut speech.",
                    c.silence_threshold_db, c.silence_min_s
                ));
                v.push(format!(
                    "voice_balance: the unmuted voice tracks are within {} LU of each other (integrated loudness after their inserts, plus \
                     the fader gain).",
                    c.voice_spread_lu
                ));
                v.push(format!(
                    "music_ducked: if there is an unmuted music track, it is ducked under the voices (the `duck` tool) by at least {} dB on \
                     average while someone speaks (`analyze` with ducking: true, attenuation_db).",
                    c.min_duck_db
                ));
            }
            Preset::MusicBalance => {
                v.push(format!(
                    "stem_balance: every unmuted track's level (integrated loudness after its inserts, plus the fader gain) is at most {} LU \
                     above and at most {} LU below the median track (a heuristic for \"nothing sticks out, nothing is buried\"; the goal \
                     text can ask for something else, but this check still applies).",
                    c.max_above_median_lu, c.max_below_median_lu
                ));
            }
            Preset::VideoMix => {
                v.push(match c.program_length {
                    Some(n) => format!(
                        "length: the program length (`master` length) is exactly {n} samples, {:.3} s: the picture's length.",
                        n as f64 / 48_000.0
                    ),
                    None => "length: the program length is fixed (`master` length) at the picture's length, as the goal gives it.".to_string(),
                });
                v.push(
                    "in_sync: the timeline's cuts are the ones it had at the start (none, in most projects). An `edit` cut moves everything after it, out of step with the picture; place, trim and loop \
                     audio with `clip` instead."
                        .to_string(),
                );
                if !c.voice_starts_s.is_empty() {
                    v.push(format!(
                        "voice_starts: speech starts at {} in the render, within {VOICE_START_TOLERANCE_S} s.",
                        c.voice_starts_s.iter().map(|t| format!("{t} s")).collect::<Vec<_>>().join(", ")
                    ));
                }
                v.push(
                    "voice_strip: every unmuted voice track goes through a `broadcast` insert (the channel strip: compressor, de-esser, low and high \
                     detail, expander), not bypassed."
                        .to_string(),
                );
                v.push(format!(
                    "voice_balance: the unmuted voice tracks are within {} LU of each other (integrated loudness after their inserts, plus the \
                     fader gain).",
                    c.voice_spread_lu
                ));
                v.push(format!(
                    "music_ducked: if there is an unmuted music track, it is ducked under the voices (the `duck` tool) by at least {} dB on \
                     average while someone speaks, measured where the mid-side ducker works: `analyze` with ducking: true, voice_band_db.",
                    c.min_duck_db
                ));
                if c.music_to_end {
                    v.push(
                        "music_to_end: the music plays through to the end of the program, with no gap of 1 s or more (loop it with `clip`; a \
                         fade-out over the last seconds is fine)."
                            .to_string(),
                    );
                }
                if c.bar_s.is_some() {
                    v.push(format!("loop_on_bar: where the music repeats, it repeats a whole number of bars, to within {:.0} ms.", LOOP_TOLERANCE_S * 1000.0));
                }
                if c.loop_within_s.is_some() {
                    v.push(
                        "loop_region: only the music itself repeats, not a lead-in before its first downbeat or an ending where it dies away."
                            .to_string(),
                    );
                }
            }
        }
        if let Some(r) = &c.shared_reverb {
            let dry = if r.dry.is_empty() { String::new() } else { format!("; {} without reverb", r.dry.join(", ")) };
            v.push(format!(
                "shared_reverb: {} all send to the same return bus with a reverb on it, and what it adds is {} to {} LU against them (`analyze` with buses: true, \
                 wet_lu){dry}.",
                r.tracks.join(", "), r.wet_lu[0], r.wet_lu[1]
            ));
        }
        if let Some(lu) = c.max_voice_range_lu {
            v.push(format!(
                "voice_range: each voice on its own, as it sits in the mix (inserts, fader and automation), has a loudness range of at most {lu} LU (`analyze` with \
                 post_insert: true, loudness_range_lu, shows it before the fader)."
            ));
        }
        if let Some(r) = &c.resonance {
            v.push(format!(
                "resonance: the narrow band that sticks out of {} (`analyze` with spectrum: true, and post_insert: true for the result) is down to about the level \
                 of its neighbours, and the rest of the voice is left as it was.",
                r.track
            ));
        }
        v.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n")
    }
}

/// How far a line may start from its time in `voice_starts_s`, seconds.
pub const VOICE_START_TOLERANCE_S: f64 = 0.1;

/// How far a loop's period may be from a whole number of bars, seconds.
pub const LOOP_TOLERANCE_S: f64 = 0.005;

/// How far a loop may reach into the lead-in or the ending, seconds.
pub const LOOP_REGION_TOLERANCE_S: f64 = 0.05;

/// The numbers a preset's checks use. Eval tasks can override any of them (`criteria` in the
/// task file).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Criteria {
    /// Integrated loudness target of the main mix, LUFS.
    pub target_lufs: f64,
    /// Pass band around the target, LU (spec §6.4: 0.5).
    pub loudness_tolerance_lu: f64,
    /// True-peak ceiling, dBTP.
    pub true_peak_dbtp: f64,
    /// Podcast: silences at least this long (s) fail.
    pub silence_min_s: f64,
    /// Podcast: silence threshold, dBFS (detect's default).
    pub silence_threshold_db: f64,
    /// Podcast: the largest allowed spread of the voice tracks' levels, LU.
    pub voice_spread_lu: f64,
    /// Podcast: the least average attenuation of the music while someone speaks, dB (the whole
    /// signal). Video: the same, in the voice band of the mid.
    pub min_duck_db: f64,
    /// Video: the program length, samples (`tapeh auto` fills in the project's own when it has
    /// one, so the picture's length can't be changed to make things fit; null: any fixed length).
    pub program_length: Option<u64>,
    /// Video: the cuts the project may have (`tapeh auto` fills in the ones it started with; any
    /// other moves audio out of step with the picture).
    pub cuts: Vec<Edit>,
    /// Video: the music must play to the end of the program.
    pub music_to_end: bool,
    /// Video: the length of a bar of the music, seconds; loops must be a whole number of bars. The
    /// agent is told the rule, not the number.
    pub bar_s: Option<f64>,
    /// Video: the part of the music file, seconds, that may repeat (without a lead-in before the
    /// first downbeat and an ending that dies away).
    pub loop_within_s: Option<[f64; 2]>,
    /// Video: when speech must start, seconds into the render.
    pub voice_starts_s: Vec<f64>,
    /// A reverb some tracks share, on an effect return (any preset).
    pub shared_reverb: Option<SharedReverb>,
    /// The largest loudness range a voice may have as it sits in the mix, LU (any preset).
    pub max_voice_range_lu: Option<f64>,
    /// A resonance in one track that has to go (any preset).
    pub resonance: Option<Resonance>,
    /// Music: a track may be at most this far above the median track, LU.
    pub max_above_median_lu: f64,
    /// Music: a track may be at most this far below the median track, LU.
    pub max_below_median_lu: f64,
}

/// Which tracks share a reverb, which stay dry, and how wet it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedReverb {
    pub tracks: Vec<String>,
    #[serde(default)]
    pub dry: Vec<String>,
    /// `analyze`'s wet_lu of the return: [least, most].
    pub wet_lu: [f64; 2],
}

/// A resonance the generator put into a track (`resonance` of a voice).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resonance {
    pub track: String,
    pub hz: f64,
    /// How far its third octave has to come down against the rest of the voice, dB: [least, most].
    pub cut_db: [f64; 2],
}

impl Criteria {
    fn base() -> Self {
        Criteria {
            target_lufs: -16.0,
            loudness_tolerance_lu: 0.5,
            true_peak_dbtp: -1.0,
            silence_min_s: 1.5,
            silence_threshold_db: -50.0,
            voice_spread_lu: 3.0,
            min_duck_db: 4.0,
            program_length: None,
            cuts: Vec::new(),
            music_to_end: false,
            bar_s: None,
            loop_within_s: None,
            voice_starts_s: Vec::new(),
            shared_reverb: None,
            max_voice_range_lu: None,
            resonance: None,
            max_above_median_lu: 6.0,
            max_below_median_lu: 12.0,
        }
    }

    /// These criteria with the fields in `overrides` (a JSON object) replaced.
    pub fn with_overrides(&self, overrides: &Map<String, Value>) -> Result<Criteria, String> {
        let mut v = serde_json::to_value(self).expect("criteria serialize");
        for (k, x) in overrides {
            if v.get(k).is_none() { return Err(format!("criteria: unknown field {k:?}")); }
            v[k] = x.clone();
        }
        serde_json::from_value(v).map_err(|e| format!("criteria: {e}"))
    }
}

/// The prompt template (`prompt.md`), filled in by [prompt].
pub const PROMPT_TEMPLATE: &str = include_str!("prompt.md");

/// The prompt for one run.
pub fn prompt(preset: Preset, criteria: &Criteria, goal: &str, project_name: &str, max_cut_seconds: f64, max_cut_total_seconds: f64, yes: bool, plugins: bool) -> String {
    let gate = if yes {
        "The approval gate is off for this run (the user passed --yes): full renders and long cuts run directly. Still render the final \
         full mix only once, at the end."
            .to_string()
    } else {
        format!(
            "The approval gate is on. A full render (render without `range`, or a range covering most of the program), a cut longer than \
             {max_cut_seconds} s and cutting more than {max_cut_total_seconds} s in total return status \"needs_approval\" instead of \
             running: they are queued for the user, who approves them after you stop. That is expected, not an error: don't retry them \
             and don't try to get around the gate. Request the final full render once, at the end."
        )
    };
    let plugins = if plugins {
        " The plugins installed on this computer can be used too (`plugins` lists them and their parameters, `insert` with kind `vst3` or `clap` adds one): \
         use one when the goal asks for it, or for something no built-in effect does."
    } else {
        ""
    };
    PROMPT_TEMPLATE
        .replace("{{plugins}}", plugins)
        .replace("{{preset}}", preset.name())
        .replace("{{goal}}", goal.trim())
        .replace("{{project}}", project_name)
        .replace("{{checks}}", &preset.checks_text(criteria))
        .replace("{{gate}}", &gate)
        .replace("{{target_lufs}}", &criteria.target_lufs.to_string())
        .replace("{{true_peak_dbtp}}", &criteria.true_peak_dbtp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_parse_and_fill_the_prompt() {
        for p in Preset::ALL {
            assert_eq!(Preset::parse(p.name()), Some(p));
            let c = p.criteria();
            let text = prompt(p, &c, "  make it sound good ", "show.tapeh.json", 30.0, 120.0, false, false);
            assert!(!text.contains("plugin") && prompt(p, &c, "x", "p", 30.0, 120.0, false, true).contains("kind `vst3` or `clap` adds one): use one"));
            assert!(!text.contains("{{"), "unfilled placeholder in the {} prompt", p.name());
            assert!(text.contains("make it sound good"));
            assert!(text.contains(&format!("Preset: {}", p.name())));
            assert!(text.contains(&format!("{} LUFS", c.target_lufs)));
            assert!(text.contains("needs_approval"));
        }
        assert_eq!(Preset::parse("nope"), None);
        assert_eq!(Preset::MusicBalance.criteria().target_lufs, -14.0);
        assert_eq!(Preset::PodcastClean.criteria().target_lufs, -16.0);
        assert_eq!(Preset::VideoMix.criteria().target_lufs, -14.0);
    }

    #[test]
    fn criteria_overrides() {
        let c = Preset::PodcastClean.criteria();
        let m = serde_json::json!({ "voice_spread_lu": 2.0 });
        assert_eq!(c.with_overrides(m.as_object().unwrap()).unwrap().voice_spread_lu, 2.0);
        let m = serde_json::json!({ "program_length": 864864, "music_to_end": true, "voice_starts_s": [1.5, 7.0] });
        let v = Preset::VideoMix.criteria().with_overrides(m.as_object().unwrap()).unwrap();
        let text = Preset::VideoMix.checks_text(&v);
        for s in ["exactly 864864 samples, 18.018 s", "1.5 s, 7 s", "music_to_end"] { assert!(text.contains(s), "{s:?} missing in {text}"); }
        let m = serde_json::json!({ "shared_reverb": { "tracks": ["lead", "drums"], "dry": ["bass"], "wet_lu": [-20, -8] }, "max_voice_range_lu": 5,
            "resonance": { "track": "guest", "hz": 330, "cut_db": [6, 16] } });
        let v = Preset::MusicBalance.criteria().with_overrides(m.as_object().unwrap()).unwrap();
        let text = Preset::MusicBalance.checks_text(&v);
        for s in ["lead, drums all send to the same return bus", "-20 to -8 LU", "bass without reverb", "at most 5 LU", "sticks out of guest"] { assert!(text.contains(s), "{s:?} missing in {text}"); }
        assert!(!text.contains("330"), "where it is, is for the agent to find");
        let bad = serde_json::json!({ "nope": 1 });
        assert!(c.with_overrides(bad.as_object().unwrap()).is_err());
        let bad = serde_json::json!({ "voice_spread_lu": "x" });
        assert!(c.with_overrides(bad.as_object().unwrap()).is_err());
    }
}
