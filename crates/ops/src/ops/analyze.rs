//! `analyze`: measurements per track (source, optionally post-insert), for the rendered master,
//! the buses, and any audio files given (`tapehand-analysis` documents every method and threshold).

use tapehand_analysis::{self as an, Signal};
use tapehand_project::{Project, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::render::{LoudnessReport, Source};
use crate::signals::{self, SignalAnalysis};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Analyze;

fn yes() -> bool { true }
const DEFAULT_MAX_REGIONS: usize = 200;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Track ids to analyze (default: every track).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<String>>,
    /// Render the main mix in memory and analyze it (default true). With a loudness target the
    /// render is the two-pass normalized one.
    #[serde(default = "yes")]
    pub master: bool,
    /// Also analyze each track after its input mode and inserts (pre-fader).
    #[serde(default)]
    pub post_insert: bool,
    /// Also measure how far the music is ducked while someone speaks (three more renders in memory).
    #[serde(default)]
    pub ducking: bool,
    /// Also measure each bus on its own, and how wet each effect return makes the tracks that feed it (up to three more renders per bus in memory).
    #[serde(default)]
    pub buses: bool,
    /// Also report each signal's average spectrum in third octaves (where to use an eq).
    #[serde(default)]
    pub spectrum: bool,
    /// Audio files to analyze too (e.g. a render), relative to the project directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Activity regions listed per signal (default 200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regions: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub tracks: Vec<TrackAnalysis>,
    /// The rendered main mix (master: true).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master: Option<MasterAnalysis>,
    /// The music under speech, ducked against not ducked (ducking: true).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ducking: Option<crate::ducking::DuckingAnalysis>,
    /// Each bus on its own (buses: true).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<crate::buses::BusAnalysis>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAnalysis>,
    /// Bleed between voice tracks (every ordered pair of analyzed voice tracks).
    pub crosstalk: Vec<Crosstalk>,
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TrackAnalysis {
    pub id: String,
    pub role: Role,
    /// Channels in the file (a mono file is measured as played: on both sides).
    pub channels: u16,
    /// The edited source (output time), before mono mode, inserts and fader.
    pub source: SignalAnalysis,
    /// After the mono mode and inserts (post_insert).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_insert: Option<SignalAnalysis>,
    /// What each compressor and broadcast strip on the track takes off (post_insert).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gain_reduction: Vec<signals::Reduction>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct MasterAnalysis {
    #[serde(flatten)]
    pub analysis: SignalAnalysis,
    /// The loudness target and the two-pass result (measured on the f32 mix, not quantized).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalization: Option<LoudnessReport>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FileAnalysis {
    /// As given.
    pub file: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Analyzed at 48 kHz (resampled when needed).
    pub analysis: SignalAnalysis,
}

/// Bleed of one voice track into another (method: `tapehand-analysis` crate docs).
#[derive(Debug, Serialize, JsonSchema)]
pub struct Crosstalk {
    pub from: String,
    pub to: String,
    /// `to` carries an attenuated copy of `from`.
    pub detected: bool,
    /// Level of `to` relative to `from` while only `from` talks, dB (e.g. −20).
    pub level_db: Option<f64>,
    /// Correlation of the two level envelopes over those frames (≥ 0.6 for bleed).
    pub envelope_correlation: Option<f64>,
    /// Seconds of `from`-only speech measured.
    pub measured_s: f64,
}

impl Op for Analyze {
    const NAME: &'static str = "analyze";
    const DESCRIPTION: &'static str = "Measure the project's audio (read-only). Per track (the edited source at 48 kHz in output time, pre-fader; \
        with post_insert also after its mono mode and inserts), for the rendered main mix (master, default true; loudness-normalized when a target is set) \
        and for audio files given in files (relative to the project directory): integrated LUFS, loudness range (LU), max momentary and short-term LUFS, \
        true-peak dBTP, sample peak and RMS dBFS, clipped samples, DC offset, L/R correlation, balance, near_mono and silent_channel (a one-sided stereo file: \
        set the track's mono mode), noise floor (dBFS, 10 ms RMS 10th percentile), and activity regions (energy VAD with hysteresis) in samples and seconds; \
        plus crosstalk (bleed level and envelope correlation) between every pair of voice tracks. ducking=true also measures how far the music is really down while \
        someone speaks (attenuation_db: the whole signal; voice_band_db: its mid from 300 Hz to 3 kHz, the part the ducker lowers), so there is no need to render variants to find out. \
        buses=true measures each bus on its own; for an effect return wet_lu is how loud what it adds is against the tracks that feed it (about -15 is a touch of reverb, -5 a lot). \
        spectrum=true adds each signal's average level per third octave, 25 Hz to 20 kHz, as [Hz, dBFS] pairs (pink noise reads flat): a resonance sticks out of its neighbours, rumble shows under 80 Hz. \
        With post_insert, gain_reduction says how many dB each compressor and broadcast strip takes off (max_db, mean_db while working). null means no reading (silence, too short). \
        A mono file is measured as played (on both channels: +3 LU over a one-channel reading). Can take a while on long projects (it decodes and, for master, renders).";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let max = a.max_regions.unwrap_or(DEFAULT_MAX_REGIONS);
        let measure = |s: Signal| {
            let mut m = signals::analyze(s, max);
            if a.spectrum { m.0.spectrum = Some(an::spectrum::third_octaves(s)); }
            m
        };
        let sel = signals::select(p, a.tracks.as_deref(), |_| true)?;
        let want_buses = a.buses && !p.buses.is_empty();
        let need_all = a.master || want_buses || a.ducking;
        let loaded = crate::render::load(ctx, p, |t| need_all || sel.iter().any(|&i| p.tracks[i].id == t.id))?;
        let mut notes = loaded.notes_for(&sel);
        let post_plugins = crate::plugins::Session::new(ctx);
        let mut tracks = Vec::new();
        let mut voices: Vec<(String, Vec<f64>, an::Vad)> = Vec::new();
        for &i in &sel {
            let t = &p.tracks[i];
            let src: &Source = &loaded.sources[i];
            let (source, levels, vad) = measure(src.signal());
            let mut gain_reduction = Vec::new();
            let post_insert = if a.post_insert {
                let (pi, taken) = signals::through_inserts(&post_plugins, t, src)?;
                gain_reduction = taken;
                Some(measure(pi.signal()).0)
            } else {
                None
            };
            if t.role == Role::Voice { voices.push((t.id.clone(), levels, vad)); }
            tracks.push(TrackAnalysis { id: t.id.clone(), role: t.role, channels: if src.r.is_some() { 2 } else { 1 }, source, post_insert, gain_reduction });
        }
        let ran = post_plugins.notes();
        let mut crosstalk = Vec::new();
        for (fi, (from, fl, fv)) in voices.iter().enumerate() {
            for (ti, (to, tl, tv)) in voices.iter().enumerate() {
                if fi == ti { continue; }
                let b = an::bleed(fl, fv, tl, tv.floor_db);
                crosstalk.push(Crosstalk {
                    from: from.clone(),
                    to: to.clone(),
                    detected: b.detected,
                    level_db: b.level_db,
                    envelope_correlation: b.envelope_correlation,
                    measured_s: an::seconds((b.frames * an::FRAME) as u64),
                });
            }
        }
        let mut pre_master = None;
        let mut master_cmds = Vec::new();
        let mut captured_buses = None;
        let master = if a.master {
            let mut mx = crate::render::mix_loaded(ctx, p, &loaded, None, a.ducking, want_buses)?;
            let analysis = measure(Signal::stereo(&mx.out.left, &mx.out.right)).0;
            drop(mx.out);
            if let Some(l) = mx.loudness.as_mut() {
                l.finish_with(analysis.loudness.integrated_lufs, analysis.loudness.true_peak_dbtp);
            }
            for n in mx.notes { if !notes.contains(&n) { notes.push(n); } }
            pre_master = mx.pre_master;
            master_cmds = mx.master_cmds;
            if want_buses && mx.bus_outs.len() == p.buses.len() {
                captured_buses = Some(mx.bus_outs);
            }
            Some(MasterAnalysis { analysis, normalization: mx.loudness })
        } else {
            None
        };
        for n in ran { if !notes.contains(&n) { notes.push(n); } }
        let buses = if want_buses {
            p.validate()?;
            crate::buses::measure(ctx, p, &loaded, captured_buses, |s| measure(s).0)?
        } else {
            if a.buses { notes.push("the project has no buses".into()); }
            Vec::new()
        };
        let ducking = if a.ducking {
            let cached_vads: std::collections::HashMap<&str, &an::Vad> = voices.iter().map(|(id, _, v)| (id.as_str(), v)).collect();
            let pm = pre_master.as_ref().map(|pm| (pm, master_cmds.as_slice()));
            Some(crate::ducking::measure_loaded(ctx, p, &loaded, pm, &cached_vads)?)
        } else {
            None
        };
        let mut files = Vec::new();
        for f in &a.files {
            if f.trim().is_empty() { return Err(OpError::Usage("files: an empty path".into())); }
            let path = ctx.dir.join(f);
            let w = tapehand_media::decode_file(&path).map_err(|e| crate::render::wav_err("file", &path, e))?;
            let (source_rate, channels, file_notes) = (w.sample_rate, w.channels, w.notes);
            let mut planes = tapehand_wavio::resample_to_planar(w.samples, channels, source_rate, tapehand_wavio::SAMPLE_RATE)
                .map_err(|e| crate::render::wav_err("file", &path, e))?;
            let r = (planes.len() > 1).then(|| planes.pop()).flatten();
            let l = planes.pop().unwrap_or_default();
            let src = Source::from_vecs(l, r);
            notes.extend(file_notes.iter().map(|n| format!("{f}: {n}")));
            if source_rate != tapehand_wavio::SAMPLE_RATE { notes.push(format!("{f}: resampled from {source_rate} Hz for analysis")); }
            files.push(FileAnalysis { file: f.clone(), sample_rate: source_rate, channels, analysis: measure(src.signal()).0 });
        }
        Ok(Done::read(Report { tracks, master, ducking, buses, files, crosstalk, notes }))
    }
}
