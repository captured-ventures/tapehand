//! `diff`: compare two audio files (two renders, or a render and an expected output).

use tapehand_analysis::{self as an, Signal};
use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Diff;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The first audio file, relative to the project directory.
    pub a: String,
    /// The second audio file, relative to the project directory.
    pub b: String,
    /// A 10 ms frame counts as changed when some |a − b| in it is above this, dBFS (default: any
    /// difference at all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_db: Option<f64>,
    /// Changed regions listed (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regions: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FileInfo {
    /// As given.
    pub file: String,
    pub sha256: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub a: FileInfo,
    pub b: FileInfo,
    /// The two files are byte-for-byte equal.
    pub same_bytes: bool,
    #[serde(flatten)]
    pub diff: an::Diff,
    /// Integrated loudness of a and b, LUFS, and b − a, LU (48 kHz files only).
    pub lufs_a: Option<f64>,
    pub lufs_b: Option<f64>,
    pub lufs_delta: Option<f64>,
    /// True-peak of a and b, dBTP, and b − a, dB (48 kHz files only).
    pub true_peak_a: Option<f64>,
    pub true_peak_b: Option<f64>,
    pub true_peak_delta: Option<f64>,
    pub notes: Vec<String>,
}

fn hash_file(ctx: &Ctx, f: &str) -> Result<(std::path::PathBuf, String), OpError> {
    if f.trim().is_empty() { return Err(OpError::Usage("empty file path".into())); }
    let path = ctx.dir.join(f);
    let sha256 = crate::render::sha256_file(&path).map_err(|e| OpError::Io(format!("{}: {e}", path.display())))?;
    Ok((path, sha256))
}

fn read(path: &std::path::Path, f: &str, sha256: String) -> Result<(FileInfo, tapehand_media::Audio), OpError> {
    let w = tapehand_media::decode_file(path).map_err(|e| crate::render::wav_err("file", path, e))?;
    let info = FileInfo { file: f.to_string(), sha256, sample_rate: w.sample_rate, channels: w.channels, frames: w.frames() as u64 };
    Ok((info, w))
}

fn planar(w: tapehand_media::Audio) -> (Vec<f32>, Option<Vec<f32>>) {
    let mut planes = w.into_planar();
    let r = (planes.len() > 1).then(|| planes.pop()).flatten();
    let l = planes.pop().unwrap_or_default();
    (l, r)
}

fn sig<'a>(p: &'a (Vec<f32>, Option<Vec<f32>>)) -> Signal<'a> {
    match &p.1 {
        None => Signal::mono(&p.0),
        Some(r) => Signal::stereo(&p.0, r),
    }
}

impl Op for Diff {
    const NAME: &'static str = "diff";
    const DESCRIPTION: &'static str = "Compare two audio files a and b (WAV, MP3, FLAC, AAC; paths relative to the project directory; read-only): identical (sample-exact), same_bytes, \
        lengths, max |a-b| (linear and dBFS, and where), RMS of a-b, differing sample count, changed regions (10 ms frames over threshold_db dBFS, default any \
        difference; samples and seconds; a length difference is a changed region), and LUFS and true-peak of both with deltas (b - a). A mono file is compared as \
        L = R against a stereo one. Both must have the same sample rate.";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, _p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        if a.threshold_db.is_some_and(|t| !t.is_finite()) { return Err(OpError::Usage("threshold_db: not a finite number".into())); }
        let (path_a, sha_a) = hash_file(ctx, &a.a)?;
        let (path_b, sha_b) = hash_file(ctx, &a.b)?;
        let same_bytes = sha_a == sha_b;
        let delta = |x: Option<f64>, y: Option<f64>| x.zip(y).map(|(x, y)| an::round(y - x, 3));
        if same_bytes {
            let (ia, wa) = read(&path_a, &a.a, sha_a)?;
            let ib = FileInfo { file: a.b.clone(), sha256: sha_b, sample_rate: ia.sample_rate, channels: ia.channels, frames: ia.frames };
            let mut notes: Vec<String> = [(&a.a, &wa.notes), (&a.b, &wa.notes)]
                .iter()
                .flat_map(|(f, ns)| ns.iter().map(move |n| format!("{f}: {n}")))
                .collect();
            let pa = planar(wa);
            let sa = sig(&pa);
            let la = if ia.sample_rate == tapehand_wavio::SAMPLE_RATE {
                an::loudness(sa)
            } else {
                notes.push(format!("{} Hz: loudness and true-peak are measured at 48 kHz only", ia.sample_rate));
                an::Loudness::default()
            };
            let d = an::Diff {
                identical: true,
                frames_a: ia.frames,
                frames_b: ib.frames,
                compared_frames: ia.frames,
                max_abs_diff: 0.0,
                max_abs_diff_dbfs: None,
                max_abs_diff_at: None,
                rms_diff: 0.0,
                rms_diff_dbfs: None,
                differing_samples: 0,
                changed_regions: Vec::new(),
                regions_truncated: false,
            };
            return Ok(Done::read(Report {
                same_bytes: true,
                a: ia,
                b: ib,
                diff: d,
                lufs_delta: delta(la.integrated_lufs, la.integrated_lufs),
                lufs_a: la.integrated_lufs,
                lufs_b: la.integrated_lufs,
                true_peak_delta: delta(la.true_peak_dbtp, la.true_peak_dbtp),
                true_peak_a: la.true_peak_dbtp,
                true_peak_b: la.true_peak_dbtp,
                notes,
            }));
        }
        let (ia, wa) = read(&path_a, &a.a, sha_a)?;
        let (ib, wb) = read(&path_b, &a.b, sha_b)?;
        if ia.sample_rate != ib.sample_rate {
            return Err(OpError::Invalid(format!("{} is {} Hz and {} is {} Hz: resample one first", a.a, ia.sample_rate, a.b, ib.sample_rate)));
        }
        let mut notes: Vec<String> = [(&a.a, &wa), (&a.b, &wb)].iter().flat_map(|(f, w)| w.notes.iter().map(move |n| format!("{f}: {n}"))).collect();
        if ia.channels != ib.channels { notes.push("one file is mono: compared as L = R".into()); }
        let (pa, pb) = (planar(wa), planar(wb));
        let (sa, sb) = (sig(&pa), sig(&pb));
        let threshold = a.threshold_db.map_or(0.0, |t| 10f64.powf(t / 20.0));
        let d = an::diff(sa, sb, threshold, a.max_regions.unwrap_or(100));
        let (la, lb) = if ia.sample_rate == tapehand_wavio::SAMPLE_RATE {
            (an::loudness(sa), an::loudness(sb))
        } else {
            notes.push(format!("{} Hz: loudness and true-peak are measured at 48 kHz only", ia.sample_rate));
            (an::Loudness::default(), an::Loudness::default())
        };
        Ok(Done::read(Report {
            same_bytes: false,
            a: ia,
            b: ib,
            diff: d,
            lufs_delta: delta(la.integrated_lufs, lb.integrated_lufs),
            lufs_a: la.integrated_lufs,
            lufs_b: lb.integrated_lufs,
            true_peak_delta: delta(la.true_peak_dbtp, lb.true_peak_dbtp),
            true_peak_a: la.true_peak_dbtp,
            true_peak_b: lb.true_peak_dbtp,
            notes,
        }))
    }
}
