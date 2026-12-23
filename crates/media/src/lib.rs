//! tapehand-media: decode the audio files a project can use.
//!
//! [decode] looks at the content, never at the file name:
//!
//! | Content | Read by |
//! |---|---|
//! | WAV (RIFF) | `tapehand-wavio`, unchanged |
//! | MP3 (MPEG-1/2/2.5 layer III), also behind ID3 tags | symphonia |
//! | FLAC | symphonia; the samples are those of the WAV it was made from, to the bit |
//! | AAC-LC in MP4 (M4A, MP4, MOV: the first audio track) or as an ADTS stream (`.aac`) | symphonia |
//!
//! Mono or stereo, 8 to 384 kHz, as for WAV. The result is at the file's own rate; resampling is
//! the caller's job (`tapehand_wavio::resample`). HE-AAC is refused: the decoder would return only
//! the lower half of its spectrum ([aac]).
//!
//! **Timing.** Lossy encoders put silence in front (1105 samples for a LAME MP3, 1024 to 2112 for
//! AAC) and pad the end. Where the file says how much, it is taken off to the sample, so the audio
//! starts and ends where the original did: the LAME tag of an MP3; the edit list of an MP4 ([mp4];
//! also when it delays or trims the audio of a video), or else its iTunes tag. An MP3 without a
//! LAME tag, an ADTS stream or an MP4 without either doesn't say; it is left as it is, as ffmpeg
//! does, and [Audio::notes] says so.
//!
//! **Damage.** Packets go where their timestamps say. Where one is missing or can't be decoded
//! there is silence, so what follows stays in sync, and a note says where. A file that ends early
//! gives a note; one where more than a tenth can't be decoded is an error.
//!
//! No SIMD, no threads: the same file gives the same samples in every run of the same build. MP3
//! and AAC are decoded in floating point, so other platforms can differ in the last bits.
//!
//! Hostile input returns a [MediaError]; a panic in a decoder is caught and returned as one too.

use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use tapehand_wavio::{WavError, MAX_SOURCE_RATE, MIN_SOURCE_RATE};
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_AC3, CODEC_ID_ALAC, CODEC_ID_EAC3, CODEC_ID_FLAC, CODEC_ID_MP3, CODEC_ID_OPUS};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

pub mod aac;
pub mod mp4;

/// Longer audio than this is refused (compressed silence can hide a very long file).
pub const MAX_SECONDS: u64 = 6 * 3600;
/// The most silence put in for missing packets or a late start. (A broken timestamp can ask for
/// hours, and every second takes memory.)
pub const MAX_SILENCE_SECONDS: u64 = 600;

/// Header metadata of an audio file at its own rate (format, channels, rate, frames, and any
/// decoder notes), obtained without decoding samples when the container carries exact lengths.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    /// `pcm16`, `pcm24`, `f32` (WAV), `mp3`, `flac` or `aac`.
    pub format: &'static str,
    pub channels: u16,
    pub sample_rate: u32,
    pub frames: usize,
    pub notes: Vec<String>,
}

/// A decoded file: interleaved f32 samples at the file's own rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    /// `pcm16`, `pcm24`, `f32` (WAV), `mp3`, `flac` or `aac`.
    pub format: &'static str,
    pub channels: u16,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
    /// What is worth knowing about the file: unknown encoder delay, damage, an early end.
    pub notes: Vec<String>,
}

impl Audio {
    /// Number of frames (samples per channel).
    pub fn frames(&self) -> usize { self.samples.len() / self.channels.max(1) as usize }
    /// One channel's samples.
    pub fn channel(&self, c: usize) -> Vec<f32> {
        let n = self.channels as usize;
        if c >= n { return Vec::new(); }
        self.samples.iter().skip(c).step_by(n).copied().collect()
    }
    /// Split into planar channels: moves `samples` with zero copy for mono, single-pass
    /// deinterleave for stereo.
    pub fn into_planar(self) -> Vec<Vec<f32>> {
        if self.channels <= 1 { return vec![self.samples]; }
        let frames = self.samples.len() / 2;
        let mut l = Vec::with_capacity(frames);
        let mut r = Vec::with_capacity(frames);
        for f in self.samples.chunks_exact(2) {
            l.push(f[0]);
            r.push(f[1]);
        }
        vec![l, r]
    }
}

#[derive(Debug)]
pub enum MediaError {
    /// From the WAV reader (or its resampler).
    Wav(WavError),
    /// Recognised, but damaged beyond use.
    Malformed(String),
    /// Not a format, codec or channel count this crate reads.
    Unsupported(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Wav(e) => write!(f, "{e}"),
            MediaError::Malformed(m) => write!(f, "malformed {m}"),
            MediaError::Unsupported(m) => write!(
                f,
                "unsupported audio: {m} (supported: WAV, MP3, FLAC, and AAC-LC in M4A, MP4, MOV or ADTS; mono or stereo). Convert it first, e.g. ffmpeg -i <file> -ac 2 out.wav"
            ),
        }
    }
}

impl std::error::Error for MediaError {}

impl From<WavError> for MediaError {
    fn from(e: WavError) -> Self { MediaError::Wav(e) }
}

fn malformed<T>(m: impl Into<String>) -> Result<T, MediaError> { Err(MediaError::Malformed(m.into())) }
fn unsupported<T>(m: impl Into<String>) -> Result<T, MediaError> { Err(MediaError::Unsupported(m.into())) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Mp3,
    Flac,
    Adts,
    Mp4,
}

impl Kind {
    fn name(self) -> &'static str {
        match self { Kind::Mp3 => "MP3", Kind::Flac => "FLAC", Kind::Adts => "AAC", Kind::Mp4 => "MP4" }
    }
}

/// `b` without ID3v2 tags and zero padding in front and an ID3v1 tag at the end. (Cover art can
/// hold bytes that look like an MPEG frame.)
fn without_tags(mut b: &[u8]) -> &[u8] {
    while let [b'I', b'D', b'3', _, _, flags, s0, s1, s2, s3, ..] = *b {
        let size = [s0, s1, s2, s3].iter().fold(0usize, |n, s| n << 7 | (s & 0x7F) as usize);
        let footer = if flags & 0x10 != 0 { 10 } else { 0 };
        b = b.get(10 + size + footer..).unwrap_or(&[]);
    }
    if b.first() == Some(&0) && !is_mp4(b) {
        b = &b[b.iter().position(|x| *x != 0).unwrap_or(b.len())..];
    }
    match b.len().checked_sub(128) {
        Some(k) if b[k..].starts_with(b"TAG") => &b[..k],
        _ => b,
    }
}

fn is_mp4(b: &[u8]) -> bool {
    b.get(4..8).is_some_and(|t| [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide"].iter().any(|k| t == *k))
}

fn sniff(b: &[u8]) -> Result<Kind, MediaError> {
    if b.starts_with(b"fLaC") { return Ok(Kind::Flac); }
    if is_mp4(b) { return Ok(Kind::Mp4); }
    let other: [(&[u8], &str); 8] = [
        (b"OggS", "Ogg (Vorbis or Opus)"), (b"\x1A\x45\xDF\xA3", "Matroska or WebM"), (b"FORM", "AIFF"), (b"caff", "CAF"),
        (b"RF64", "RF64 (a WAV over 4 GiB)"), (b"RIFX", "big-endian WAV"), (b"riff", "Wave64"), (b"ADIF", "AAC as ADIF"),
    ];
    if let Some((_, name)) = other.iter().find(|(magic, _)| b.starts_with(magic)) { return unsupported(*name); }
    if let [0xFF, b1, b2, ..] = *b {
        // MPEG audio or ADTS: 11 or 12 sync bits, then the layer (00 is ADTS)
        if b1 & 0xF6 == 0xF0 { return Ok(Kind::Adts); }
        if b1 & 0xE0 == 0xE0 && b1 & 0x18 != 0x08 && b2 & 0xF0 != 0xF0 && b2 & 0x0C != 0x0C {
            match b1 >> 1 & 3 { 1 => return Ok(Kind::Mp3), 2 => return unsupported("MPEG layer II (MP2)"), _ => {} }
        }
    }
    unsupported(if b.is_empty() { "an empty file" } else { "not an audio file tapehand knows" })
}

/// Decode an audio file held in memory, at its own rate.
pub fn decode(bytes: &[u8]) -> Result<Audio, MediaError> {
    if bytes.starts_with(b"RIFF") {
        let w = tapehand_wavio::decode_any_rate(bytes)?;
        return Ok(Audio { format: w.spec.format.name(), channels: w.spec.channels, sample_rate: w.spec.sample_rate, samples: w.samples, notes: Vec::new() });
    }
    let b = without_tags(bytes);
    let kind = sniff(b)?;
    let head = &b[..b.len().min(200)];
    let len = b.len() as u64;
    let source = Box::new(Cursor::new(b.to_vec()));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compressed_source(source, head, len, kind, |id| mp4::timing(b, id))
    }))
    .unwrap_or_else(|_| malformed(format!("{}: the decoder gave up on it", kind.name())))
}

/// A sub-range `[start, end)` of a `File`, so symphonia streams directly from disk without
/// reading ID3 tags or loading giant files (such as MP4 videos) into RAM.
struct SliceFile {
    file: File,
    start: u64,
    end: u64,
    pos: u64,
}

impl Read for SliceFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rem = self.end.saturating_sub(self.pos);
        if rem == 0 { return Ok(0); }
        let take = buf.len().min(rem as usize);
        let n = self.file.read(&mut buf[..take])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SliceFile {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let len = self.end - self.start;
        let rel = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => len as i128 + n as i128,
            SeekFrom::Current(n) => (self.pos - self.start) as i128 + n as i128,
        };
        if rel < 0 { return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start")); }
        let target = self.start.saturating_add(rel as u64);
        self.pos = self.file.seek(SeekFrom::Start(target))?;
        Ok(self.pos.saturating_sub(self.start))
    }
}

impl MediaSource for SliceFile {
    fn is_seekable(&self) -> bool { true }
    fn byte_len(&self) -> Option<u64> { Some(self.end - self.start) }
}

/// Locate the `[start, end)` byte span of `file` matching [`without_tags`], without reading the
/// whole file into memory.
fn file_span(file: &mut File, len: u64) -> io::Result<(u64, u64)> {
    let mut start = 0u64;
    let mut hdr = [0u8; 10];
    while len.saturating_sub(start) >= 10 {
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut hdr)?;
        if &hdr[..3] != b"ID3" { break; }
        let size = [hdr[6], hdr[7], hdr[8], hdr[9]].iter().fold(0u64, |n, s| n << 7 | (s & 0x7F) as u64);
        let footer = if hdr[5] & 0x10 != 0 { 10u64 } else { 0 };
        start = start.saturating_add(10).saturating_add(size).saturating_add(footer).min(len);
    }
    if start < len {
        let mut probe = [0u8; 8];
        let want = (len - start).min(8) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut probe[..want])?;
        if probe[0] == 0 && !is_mp4(&probe[..want]) {
            let mut buf = [0u8; 4096];
            file.seek(SeekFrom::Start(start))?;
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 { start = len; break; }
                if let Some(i) = buf[..n].iter().position(|&x| x != 0) {
                    start += i as u64;
                    break;
                }
                start += n as u64;
            }
        }
    }
    let mut end = len;
    if end.saturating_sub(start) >= 128 {
        let mut tag = [0u8; 3];
        file.seek(SeekFrom::Start(end - 128))?;
        file.read_exact(&mut tag)?;
        if &tag == b"TAG" { end -= 128; }
    }
    Ok((start, end))
}

/// Read an audio file's metadata (format, channels, sample rate, frame count, notes). For WAV
/// and standard FLAC files this inspects only the headers (~64 bytes) without decoding audio;
/// lossy formats (MP3, AAC/MP4) and non-standard FLAC streams fall back to [decode_file] so
/// encoder delay trimming and diagnostic notes remain exact.
pub fn probe_file(path: impl AsRef<Path>) -> Result<AudioInfo, MediaError> {
    let path = path.as_ref();
    let mut file = File::open(path).map_err(WavError::Io)?;
    let len = file.metadata().map_err(WavError::Io)?.len();
    let mut magic = [0u8; 4];
    if len >= 4 {
        file.read_exact(&mut magic).map_err(WavError::Io)?;
        if &magic == b"RIFF" {
            let h = tapehand_wavio::probe_file(path)?;
            return Ok(AudioInfo { format: h.spec.format.name(), channels: h.spec.channels, sample_rate: h.spec.sample_rate, frames: h.frames, notes: Vec::new() });
        }
    }
    let (start, end) = file_span(&mut file, len).map_err(WavError::Io)?;
    if end.saturating_sub(start) >= 42 {
        let mut head = [0u8; 42];
        file.seek(SeekFrom::Start(start)).map_err(WavError::Io)?;
        file.read_exact(&mut head).map_err(WavError::Io)?;
        if &head[0..4] == b"fLaC" && (head[4] & 0x7F) == 0 && u32::from_be_bytes([0, head[5], head[6], head[7]]) == 34 {
            let s = &head[8..42];
            let sample_rate = ((s[10] as u32) << 12) | ((s[11] as u32) << 4) | ((s[12] as u32) >> 4);
            let channels = (((s[12] >> 1) & 0x07) + 1) as u16;
            let total_samples = (((s[13] & 0x0F) as u64) << 32) | (u32::from_be_bytes([s[14], s[15], s[16], s[17]]) as u64);
            if (1..=2).contains(&channels)
                && (MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&sample_rate)
                && total_samples > 0
                && total_samples <= MAX_SECONDS * sample_rate as u64
            {
                return Ok(AudioInfo { format: "flac", channels, sample_rate, frames: total_samples as usize, notes: Vec::new() });
            }
        }
    }
    let a = decode_file(path)?;
    let frames = a.frames();
    Ok(AudioInfo { format: a.format, channels: a.channels, sample_rate: a.sample_rate, frames, notes: a.notes })
}

/// Stream-decode an audio file from disk at its own rate, without loading the whole file into RAM.
pub fn decode_file(path: impl AsRef<Path>) -> Result<Audio, MediaError> {
    let path = path.as_ref();
    let mut file = File::open(path).map_err(WavError::Io)?;
    let len = file.metadata().map_err(WavError::Io)?.len();
    let mut magic = [0u8; 4];
    let got = if len >= 4 { file.read_exact(&mut magic).map_err(WavError::Io)?; 4 } else { 0 };
    if got == 4 && &magic == b"RIFF" {
        file.seek(SeekFrom::Start(0)).map_err(WavError::Io)?;
        let w = tapehand_wavio::decode_reader_any_rate(file, len)?;
        return Ok(Audio { format: w.spec.format.name(), channels: w.spec.channels, sample_rate: w.spec.sample_rate, samples: w.samples, notes: Vec::new() });
    }
    let (start, end) = file_span(&mut file, len).map_err(WavError::Io)?;
    let head_len = (end - start).min(200) as usize;
    let mut head = vec![0u8; head_len];
    if head_len > 0 {
        file.seek(SeekFrom::Start(start)).map_err(WavError::Io)?;
        file.read_exact(&mut head).map_err(WavError::Io)?;
    }
    let kind = sniff(&head)?;
    file.seek(SeekFrom::Start(start)).map_err(WavError::Io)?;
    let source = Box::new(SliceFile { file, start, end, pos: start });
    let span_len = end - start;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compressed_source(source, &head, span_len, kind, |id| {
            File::open(path).map(|mut f| mp4::timing_from_reader(&mut f, start, end, id)).unwrap_or_default()
        })
    }))
    .unwrap_or_else(|_| malformed(format!("{}: the decoder gave up on it", kind.name())))
}

/// Interleaved samples being put together, packet by packet.
struct Timeline {
    samples: Vec<f32>,
    channels: usize,
    rate: u32,
    /// Silence put in: where (frame, before trimming) and how long.
    gaps: Vec<(usize, usize)>,
}

impl Timeline {
    fn frames(&self) -> usize { self.samples.len() / self.channels }
    fn silence(&mut self, frames: u64) -> Result<(), MediaError> {
        if self.gaps.iter().map(|g| g.1 as u64).sum::<u64>().saturating_add(frames) > MAX_SILENCE_SECONDS * self.rate as u64 {
            return malformed(format!("file: more than {} minutes of its audio are missing", MAX_SILENCE_SECONDS / 60));
        }
        self.gaps.push((self.frames(), frames as usize));
        self.samples.resize(self.samples.len() + frames as usize * self.channels, 0.0);
        Ok(())
    }
}

fn too_long<T>() -> Result<T, MediaError> { unsupported(format!("longer than {} hours", MAX_SECONDS / 3600)) }

/// `x` ticks of 1/`from` s in frames at `rate`, rounded.
fn rescale(x: u64, from: u32, rate: u32) -> u64 {
    let from = from.max(1) as u128;
    u64::try_from((x as u128 * rate as u128 + from / 2) / from).unwrap_or(u64::MAX)
}

fn compressed_source(
    source: Box<dyn MediaSource>,
    head: &[u8],
    source_bytes: u64,
    kind: Kind,
    mp4_timing: impl FnOnce(u32) -> mp4::Timing,
) -> Result<Audio, MediaError> {
    let name = kind.name();
    let fail = |e: Error| match e {
        Error::Unsupported(m) => MediaError::Unsupported(format!("{name}: {m}")),
        e => MediaError::Malformed(format!("{name}: {e}")),
    };
    if kind == Kind::Adts { aac::check_adts(head)?; }
    let mut hint = Hint::new();
    hint.with_extension(match kind { Kind::Mp3 => "mp3", Kind::Flac => "flac", Kind::Adts => "aac", _ => "mp4" });
    let stream = MediaSourceStream::new(source, Default::default());
    let mut reader = symphonia::default::get_probe().probe(&hint, stream, FormatOptions::default(), MetadataOptions::default()).map_err(fail)?;
    let audio_tracks = reader.tracks().iter().filter(|t| t.codec_params.as_ref().is_some_and(|p| p.audio().is_some())).count();
    let Some(track) = reader.default_track(TrackType::Audio) else { return unsupported(format!("{name} without an audio track this can read")) };
    let (id, declared, delay) = (track.id, track.num_frames, track.delay);
    let ticks = track.time_base.map_or(0, |t| t.denom.get() / t.numer.get().max(1));
    let Some(params) = track.codec_params.as_ref().and_then(|p| p.audio()).cloned() else { return malformed(format!("{name}: no codec parameters")) };
    let format = match (kind, params.codec) {
        (Kind::Mp3, CODEC_ID_MP3) => "mp3",
        (Kind::Flac, CODEC_ID_FLAC) => "flac",
        (Kind::Adts | Kind::Mp4, CODEC_ID_AAC) => "aac",
        (_, c) => {
            let codec = [(CODEC_ID_ALAC, "ALAC"), (CODEC_ID_AC3, "AC-3"), (CODEC_ID_EAC3, "E-AC-3"), (CODEC_ID_OPUS, "Opus"), (CODEC_ID_MP3, "MP3"), (CODEC_ID_FLAC, "FLAC")]
                .iter().find(|(k, _)| *k == c).map_or("another codec", |(_, n)| n);
            return unsupported(format!("{name} with {codec} audio"));
        }
    };
    if format == "aac" { if let Some(config) = &params.extra_data { aac::check_config(config)?; } }
    // what the file's headers call silence is taken off below, not by the decoder
    let mut decoder = symphonia::default::get_codecs().make_audio_decoder(&params, &AudioDecoderOptions::default().gapless(false)).map_err(fail)?;

    let mut out: Option<Timeline> = None;
    let mut buf: Vec<f32> = Vec::new();
    let mut origin = None; // the first packet's timestamp
    let (mut end, mut packets, mut bad, mut cut_short) = (0u64, 0u64, 0u64, false);
    let (mut sbr, mut looked) = (0u32, 0u32);
    loop {
        let p = match reader.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // the data ends in the middle of a packet, or can't be followed any further
            Err(_) => { cut_short = true; break; }
        };
        if p.track_id != id { continue; }
        packets += 1;
        if format == "aac" && looked < 200 {
            looked += 1;
            sbr += aac::has_sbr(&p.data) as u32;
            // Reject HE-AAC as soon as the 200-packet sample is complete, rather than decoding the whole file.
            if looked == 200 && sbr * 2 > looked { return aac::he_aac(); }
        }
        let first = *origin.get_or_insert(p.pts.get());
        let pts = p.pts.get().saturating_sub(first).max(0) as u64;
        match decoder.decode(&p) {
            Ok(audio) => {
                let (channels, rate) = (audio.spec().channels().count(), audio.spec().rate());
                if !(1..=2).contains(&channels) { return unsupported(format!("{channels} channels")); }
                if !(MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&rate) { return Err(WavError::UnsupportedSampleRate(rate).into()); }
                let ticks = if ticks == 0 { rate } else { ticks };
                let line = out.get_or_insert_with(|| {
                    // Cap pre-allocation by file size so a hostile tiny header can't force a huge Vec.
                    let cap_frames = declared.unwrap_or(0).min(MAX_SECONDS * rate as u64).min(source_bytes.saturating_mul(64));
                    let cap = usize::try_from(cap_frames.saturating_mul(channels as u64)).unwrap_or(0);
                    Timeline { samples: Vec::with_capacity(cap), channels, rate, gaps: Vec::new() }
                });
                if (line.channels, line.rate) != (channels, rate) { bad += 1; continue; }
                buf.clear();
                audio.copy_to_vec_interleaved(&mut buf);
                let (at, have, len) = (rescale(pts, ticks, rate), line.frames() as u64, (buf.len() / channels) as u64);
                // Real files round their timestamps; only a missing packet leaves half a packet.
                if at > have && (at - have) * 2 > len { line.silence(at - have)?; }
                if line.frames() as u64 + len > MAX_SECONDS * rate as u64 { return too_long(); }
                line.samples.extend_from_slice(&buf);
                end = rescale(pts.saturating_add(p.dur.get()), ticks, rate);
            }
            Err(Error::Unsupported(m)) => return unsupported(format!("{name}: {m}")),
            Err(_) => {
                bad += 1;
                if let Some(l) = &out { end = rescale(pts.saturating_add(p.dur.get()), if ticks == 0 { l.rate } else { ticks }, l.rate); }
            }
        }
    }
    let Some(mut line) = out else { return malformed(format!("{name}: no audio in it could be decoded")) };
    if format == "aac" && sbr * 2 > looked { return aac::he_aac(); }
    if bad * 10 > packets { return malformed(format!("{name}: {bad} of its {packets} packets can't be decoded")); }
    if end > line.frames() as u64 { let n = end - line.frames() as u64; line.silence(n)?; }

    let mut notes = Vec::new();
    if audio_tracks > 1 { notes.push(format!("{audio_tracks} audio tracks: the first is used")); }
    let (rate, channels) = (line.rate, line.channels);
    let seconds = |frames: usize| format!("{:.2} s", frames as f64 / rate as f64);
    let late = |notes: &mut Vec<String>, typical: usize| notes.push(format!(
        "the file doesn't say how much silence its encoder put in front, so it can start late (usually by {typical} samples, {:.0} ms)", typical as f64 * 1000.0 / rate as f64));

    // Take off what the encoder added. `lead`: how much of the start went.
    let lead = match kind {
        Kind::Mp3 => {
            match delay {
                Some(d) => {
                    let d = d as usize;
                    let keep = declared.map_or(usize::MAX, |n| d.saturating_add(n as usize));
                    line.samples.truncate(keep.saturating_mul(channels));
                    line.samples.drain(..(d * channels).min(line.samples.len()));
                    d
                }
                None => { late(&mut notes, 1105); 0 }
            }
        }
        Kind::Mp4 => {
            line.samples.truncate(usize::try_from(end).unwrap_or(usize::MAX).saturating_mul(channels));
            let timing = mp4_timing(id);
            if !timing.known() { late(&mut notes, 1024); }
            let origin = rescale(origin.unwrap_or(0).max(0) as u64, timing.media_scale.max(1), rate);
            timing.apply(&mut line.samples, channels, rate, origin)?
        }
        Kind::Adts => { late(&mut notes, 1024); 0 }
        _ => 0,
    };
    if line.samples.is_empty() { return malformed(format!("{name}: no audio in it")); }

    if let Some((at, _)) = line.gaps.first() {
        let total: usize = line.gaps.iter().map(|g| g.1).sum();
        notes.push(format!("damaged: {} replaced by silence, the first at {}", seconds(total), seconds(at.saturating_sub(lead))));
    }
    // An MP3's length is a guess unless a header states it.
    let stated = match kind {
        Kind::Mp3 => declared.filter(|_| head.windows(4).any(|w| matches!(w, b"Xing" | b"Info" | b"VBRI"))),
        Kind::Flac => declared,
        _ => None,
    };
    let frames = line.samples.len() / channels;
    match stated {
        Some(n) if n > frames as u64 + 1152 => notes.push(format!("the file ends early: {} of the {} its header states", seconds(frames), seconds(n as usize))),
        _ if cut_short => notes.push(format!("the file is damaged or cut off after {}", seconds(frames))),
        _ => {}
    }
    Ok(Audio { format, channels: channels as u16, sample_rate: rate, samples: line.samples, notes })
}

#[cfg(test)]
mod tests;
