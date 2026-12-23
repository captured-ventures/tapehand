//! What `tapeh` and `tapeh-plugin-host` say to each other: frames over the helper's stdin and
//! stdout. `tapeh` asks, the helper answers each request with one frame.
//!
//! A frame is `[MAGIC u32][kind u8][length u32][payload]`, little-endian. [JSON] payloads are a
//! [Request] or a [Reply]. [AUDIO] payloads are planar stereo: `[frames u32][left f32 ..][right
//! f32 ..]`, answered with as many frames, or with a [Reply::Failed]. The magic number finds a
//! plugin that writes to stdout past the helper's redirection of it.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAGIC: u32 = 0x5058_494D; // "MIXP"
pub const JSON: u8 = 1;
pub const AUDIO: u8 = 2;
/// Nothing real is longer (a parameter list, or one block).
const MAX_LEN: u32 = 64 << 20;

/// A plugin format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Vst3,
    Clap,
}
impl Format {
    pub const ALL: [Format; 2] = [Format::Vst3, Format::Clap];

    /// As it is written everywhere: also the extension of its files.
    pub fn as_str(self) -> &'static str { match self { Format::Vst3 => "vst3", Format::Clap => "clap" } }

    /// That of a file, by its extension.
    pub fn of(file: &Path) -> Option<Format> { Self::ALL.into_iter().find(|f| file.extension().is_some_and(|e| e.eq_ignore_ascii_case(f.as_str()))) }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Request {
    /// Which plugins are in this file? -> [Reply::Scanned]
    Scan { file: PathBuf },
    /// Make one ready to process stereo at this rate -> [Reply::Loaded]
    Load {
        file: PathBuf,
        class: String,
        sample_rate: u32,
        max_block: u32,
        /// A preset file to start from.
        preset: Option<PathBuf>,
        /// Parameter values ([Param::value]).
        params: Vec<(u32, f64)>,
    },
    /// Every parameter -> [Reply::Params]
    Params,
    /// Selected parameters, or all shown parameters with optional text and scale -> [Reply::Params]
    ParamsOf {
        /// Empty: every shown parameter. Non-empty: these ids, in order.
        #[serde(default)]
        ids: Vec<u32>,
        #[serde(default)]
        scale: bool,
        #[serde(default)]
        text: bool,
    },
    /// The value a text means to this parameter -> [Reply::Parsed]
    Parse { param: u32, text: String },
    /// Set values and say how they read -> [Reply::Params], these only
    Set { params: Vec<(u32, f64)> },
    /// Restart the loaded plugin so it settles its latency, and report it -> [Reply::Latency]
    Latency,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Scanned { classes: Vec<ClassInfo> },
    Loaded(Loaded),
    Params { params: Vec<Param> },
    Parsed { value: Option<f64> },
    Latency { latency: u32 },
    Failed { error: String },
}

/// A plugin class in a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassInfo {
    /// VST3: the class id, 32 hex digits, upper case. CLAP: the plugin's id, e.g.
    /// `org.surge-synth-team.surge-xt`; case matters.
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// What it says it is, e.g. `Fx|Reverb` or `Instrument|Synth` (VST3), `audio-effect|reverb`
    /// (CLAP).
    pub categories: String,
}

/// A plugin ready to process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Loaded {
    pub class: ClassInfo,
    /// Samples it delays the sound.
    pub latency: u32,
    /// Samples it goes on sounding after its input ends (None: without end, or it can't say).
    pub tail: Option<u32>,
    /// Things to know, for the user.
    pub notes: Vec<String>,
}

/// A parameter and how its value reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub id: u32,
    pub title: String,
    pub units: String,
    /// What its values go from and to: 0 and 1 for VST3; CLAP's are in the plugin's own terms,
    /// often decibels or hertz.
    pub min: f64,
    pub max: f64,
    /// Only whole numbers are values.
    pub whole: bool,
    pub value: f64,
    /// The value as the plugin writes it (without the units if it leaves them out).
    pub text: String,
    /// How the values at positions spread evenly over 0..=1 read: each one of a parameter with up
    /// to 25, else 0, 0.25, 0.5, 0.75 and 1.
    pub scale: Vec<String>,
    /// 0: continuous; n: n + 1 positions (1: a switch).
    pub steps: i32,
}

/// The value at a position, 0..=1, between these.
pub fn value_at(min: f64, max: f64, whole: bool, position: f64) -> f64 {
    let v = (min + position * (max - min)).clamp(min, max);
    if whole { v.round() } else { v }
}

impl Param {
    pub fn value_at(&self, position: f64) -> f64 { value_at(self.min, self.max, self.whole, position) }

    /// The position of a value, 0..=1.
    pub fn position(&self, value: f64) -> f64 { if self.max > self.min { ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) } else { 0.0 } }
}

pub fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 9];
    head[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    head[4] = kind;
    head[5..9].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

/// Write a stereo block as an [AUDIO] frame directly, without an intermediate copy.
pub fn write_audio(w: &mut impl Write, left: &[f32], right: &[f32]) -> io::Result<()> {
    let n = left.len().min(right.len());
    let payload_len = 4u32 + (n as u32) * 8;
    let mut head = [0u8; 13];
    head[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    head[4] = AUDIO;
    head[5..9].copy_from_slice(&payload_len.to_le_bytes());
    head[9..13].copy_from_slice(&(n as u32).to_le_bytes());
    w.write_all(&head)?;
    #[cfg(target_endian = "little")]
    {
        // SAFETY: f32 has no padding and every bit pattern is valid u8; on little-endian targets
        // its in-memory bytes match `to_le_bytes`.
        let l = unsafe { std::slice::from_raw_parts(left.as_ptr().cast::<u8>(), n * 4) };
        let r = unsafe { std::slice::from_raw_parts(right.as_ptr().cast::<u8>(), n * 4) };
        w.write_all(l)?;
        w.write_all(r)?;
    }
    #[cfg(not(target_endian = "little"))]
    {
        for ch in [&left[..n], &right[..n]] {
            for v in ch { w.write_all(&v.to_le_bytes())?; }
        }
    }
    w.flush()
}

/// Read a frame into `buf` and return its kind.
pub fn read_frame(r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<u8> {
    let mut head = [0u8; 9];
    r.read_exact(&mut head)?;
    let magic = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]);
    if magic != MAGIC || len > MAX_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a frame"));
    }
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(head[4])
}

pub fn write_json(w: &mut impl Write, v: &impl Serialize) -> io::Result<()> {
    write_frame(w, JSON, &serde_json::to_vec(v).map_err(io::Error::other)?)
}

/// A block as an [AUDIO] payload.
pub fn put_audio(left: &[f32], right: &[f32], buf: &mut Vec<u8>) {
    let n = left.len().min(right.len());
    buf.clear();
    buf.reserve(4 + n * 8);
    buf.extend_from_slice(&(n as u32).to_le_bytes());
    #[cfg(target_endian = "little")]
    {
        // SAFETY: as in `write_audio`.
        let l = unsafe { std::slice::from_raw_parts(left.as_ptr().cast::<u8>(), n * 4) };
        let r = unsafe { std::slice::from_raw_parts(right.as_ptr().cast::<u8>(), n * 4) };
        buf.extend_from_slice(l);
        buf.extend_from_slice(r);
    }
    #[cfg(not(target_endian = "little"))]
    for ch in [&left[..n], &right[..n]] {
        for v in ch { buf.extend_from_slice(&v.to_le_bytes()); }
    }
}

/// An [AUDIO] payload into two channels of its length; None if it is malformed.
pub fn frames(payload: &[u8]) -> Option<usize> {
    let n = u32::from_le_bytes(payload.get(..4)?.try_into().ok()?) as usize;
    (payload.len() == 4 + n.checked_mul(8)?).then_some(n)
}

/// Copy an [AUDIO] payload of exactly `left.len()` frames out.
pub fn get_audio(payload: &[u8], left: &mut [f32], right: &mut [f32]) -> bool {
    let n = left.len();
    if frames(payload) != Some(n) || right.len() != n { return false; }
    #[cfg(target_endian = "little")]
    {
        let bytes = n * 4;
        // SAFETY: `frames(payload) == Some(n)` guarantees `payload.len() == 4 + 8 * n`, and
        // every 32-bit pattern is a valid little-endian `f32`; byte copy has no alignment constraint.
        unsafe {
            std::ptr::copy_nonoverlapping(payload.as_ptr().add(4), left.as_mut_ptr().cast::<u8>(), bytes);
            std::ptr::copy_nonoverlapping(payload.as_ptr().add(4 + bytes), right.as_mut_ptr().cast::<u8>(), bytes);
        }
    }
    #[cfg(not(target_endian = "little"))]
    for (ch, from) in [(left, 4), (right, 4 + 4 * n)] {
        for (v, b) in ch.iter_mut().zip(payload[from..].chunks_exact(4)) { *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]); }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_positions() {
        let p = |min, max, whole| Param { min, max, whole, ..Default::default() };
        let gain = p(-70.0, 6.0, false);
        assert_eq!((gain.value_at(0.0), gain.value_at(1.0), gain.value_at(0.5), gain.position(-32.0)), (-70.0, 6.0, -32.0, 0.5));
        let list = p(0.0, 3.0, true);
        assert_eq!([0.0, 0.3, 0.6, 1.0].map(|x| list.value_at(x)), [0.0, 1.0, 2.0, 3.0]);
        // VST3's are the positions, to the bit
        let vst = p(0.0, 1.0, false);
        for x in [0.0, 0.1, 1.0 / 3.0, 0.7, 1.0] { assert_eq!((vst.value_at(x), vst.position(x)), (x, x)); }
        assert_eq!(p(2.0, 2.0, true).position(2.0), 0.0);
        let of = |f: &str| Format::of(Path::new(f));
        assert_eq!((of("/a/B.VST3"), of("b.clap"), of("clap"), of("c.so")), (Some(Format::Vst3), Some(Format::Clap), None, None));
    }

    #[test]
    fn frames_round_trip_and_noise_is_told_apart() {
        let (l, r) = ([0.5f32, -1.0, f32::MIN_POSITIVE], [0.0f32, 2.0, -0.25]);
        let (mut payload, mut wire) = (Vec::new(), Vec::new());
        put_audio(&l, &r, &mut payload);
        write_frame(&mut wire, AUDIO, &payload).unwrap();
        write_json(&mut wire, &Request::Params).unwrap();
        let mut from = wire.as_slice();
        let mut buf = Vec::new();
        assert_eq!(read_frame(&mut from, &mut buf).unwrap(), AUDIO);
        let (mut a, mut b) = ([0f32; 3], [0f32; 3]);
        assert!(get_audio(&buf, &mut a, &mut b));
        assert_eq!((a, b), (l, r));
        assert!(!get_audio(&buf, &mut [0f32; 2], &mut [0f32; 2]), "another length");
        assert_eq!(read_frame(&mut from, &mut buf).unwrap(), JSON);
        assert!(matches!(serde_json::from_slice(&buf).unwrap(), Request::Params));
        assert_eq!(read_frame(&mut from, &mut buf).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let e = read_frame(&mut b"Loading preset bank...".as_slice(), &mut buf).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // write_audio produces the exact same frame bytes as put_audio + write_frame
        let mut direct = Vec::new();
        write_audio(&mut direct, &l, &r).unwrap();
        let mut via_buf = Vec::new();
        write_frame(&mut via_buf, AUDIO, &payload).unwrap();
        assert_eq!(direct, via_buf);
    }
}
