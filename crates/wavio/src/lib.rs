//! tapehand-wavio: RIFF/WAVE reading and writing for the offline renderer.
//!
//! Supported: PCM 16-bit, PCM 24-bit and IEEE float 32-bit; mono or stereo. [decode],
//! [read_file] and [encode] are **48 kHz only** (any other rate is a clear
//! [WavError::UnsupportedSampleRate]). The import path ([decode_resampled], [read_file_resampled])
//! accepts any rate from [MIN_SOURCE_RATE] to [MAX_SOURCE_RATE] and converts it to 48 kHz with a
//! high-quality sinc resampler ([resample()]; parameters, alignment and determinism in its docs);
//! [decode_any_rate] / [read_file_any_rate] decode at the file's own rate.
//! `WAVE_FORMAT_EXTENSIBLE` files with a PCM or float subformat are read too (DAWs write 24-bit
//! and float that way).
//!
//! Samples are f32, interleaved. Integer scaling uses one convention in both directions:
//! PCM16 `v / 32768`, PCM24 `v / 8388608`, so full-scale negative is exactly -1.0 and every
//! integer value round-trips exactly (`decode(encode(x)) == x` and `encode(decode(b)) == b` for
//! files this crate writes). Writing quantizes with `round()` (half away from zero) and clips to
//! the integer range; there is no dither, so encoding is deterministic.
//!
//! The parser never panics and never allocates from a declared length: malformed, truncated or
//! hostile input returns a [WavError]. Unknown chunks (`LIST`, `bext`, `fact`, ...) are skipped.
//! Writing produces `RIFF` + `fmt ` + (`fact` for float) + `data` and nothing else (no
//! timestamps), so identical samples always give identical bytes.

use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

mod resample;
pub use resample::{resample, resample_to_planar, resampled_len, MAX_SOURCE_RATE, MIN_SOURCE_RATE, OVERSAMPLING, SINC_LEN};

/// The engine's sample rate: the only rate [decode], [read_file] and [encode] accept, and the
/// rate the import path converts to.
pub const SAMPLE_RATE: u32 = 48_000;

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// The 14 bytes after the format code in a KSDATAFORMAT_SUBTYPE_* GUID.
const SUBTYPE_SUFFIX: [u8; 14] = [0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71];

/// Sample encoding of a WAV file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    Pcm16,
    Pcm24,
    F32,
}

impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self {
            SampleFormat::Pcm16 => 2,
            SampleFormat::Pcm24 => 3,
            SampleFormat::F32 => 4,
        }
    }
    /// Short name: `pcm16`, `pcm24`, `f32`.
    pub fn name(self) -> &'static str {
        match self {
            SampleFormat::Pcm16 => "pcm16",
            SampleFormat::Pcm24 => "pcm24",
            SampleFormat::F32 => "f32",
        }
    }
}

/// Channel count, rate and encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WavSpec {
    pub channels: u16,
    pub sample_rate: u32,
    pub format: SampleFormat,
}

/// Decoded audio: interleaved f32 samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Wav {
    pub spec: WavSpec,
    pub samples: Vec<f32>,
}

impl Wav {
    /// Number of frames (samples per channel).
    pub fn frames(&self) -> usize { self.samples.len() / self.spec.channels.max(1) as usize }
    /// One channel's samples.
    pub fn channel(&self, c: usize) -> Vec<f32> {
        let n = self.spec.channels as usize;
        if c >= n { return Vec::new(); }
        self.samples.iter().skip(c).step_by(n).copied().collect()
    }
}

#[derive(Debug)]
pub enum WavError {
    /// Reading or writing the file failed.
    Io(std::io::Error),
    /// Not a well-formed WAV file (bad magic, inconsistent header, truncated, ...).
    Malformed(String),
    /// A well-formed WAV in a format this crate doesn't handle (8-bit, 64-bit float, 3+ channels...).
    Unsupported(String),
    /// A sample rate the operation doesn't take: anything but 48 kHz for [decode], [read_file] and
    /// [encode]; anything outside [MIN_SOURCE_RATE]..=[MAX_SOURCE_RATE] for the import path.
    UnsupportedSampleRate(u32),
    /// Writing: the data would not fit the 4 GiB RIFF size limit.
    TooLarge,
    /// Writing or resampling: bad arguments (channel count, partial frame, non-finite sample), or
    /// a resampler failure (message starts with `resampler:`).
    InvalidInput(String),
}

impl WavError {
    /// True for I/O failures (as opposed to bad or unsupported content).
    pub fn is_io(&self) -> bool { matches!(self, WavError::Io(_)) }
}

impl std::fmt::Display for WavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WavError::Io(e) => write!(f, "{e}"),
            WavError::Malformed(m) => write!(f, "malformed WAV: {m}"),
            WavError::Unsupported(m) => write!(f, "unsupported WAV: {m} (supported: PCM 16-bit, PCM 24-bit, float 32-bit; mono or stereo)"),
            WavError::UnsupportedSampleRate(r) => write!(f, "unsupported sample rate {r} Hz: {SAMPLE_RATE} Hz is required here (the resampling import accepts {MIN_SOURCE_RATE}..={MAX_SOURCE_RATE} Hz)"),
            WavError::TooLarge => write!(f, "audio too large for a WAV file (4 GiB RIFF limit)"),
            WavError::InvalidInput(m) => write!(f, "invalid input: {m}"),
        }
    }
}

impl std::error::Error for WavError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WavError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for WavError {
    fn from(e: std::io::Error) -> Self { WavError::Io(e) }
}

fn malformed<T>(m: impl Into<String>) -> Result<T, WavError> { Err(WavError::Malformed(m.into())) }

#[inline]
fn u16_at(b: &[u8], i: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?)) }
#[inline]
fn u32_at(b: &[u8], i: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?)) }

/// Which sample rates a decode accepts.
#[derive(Clone, Copy)]
enum Rates {
    /// [SAMPLE_RATE] only.
    Engine,
    /// [MIN_SOURCE_RATE]..=[MAX_SOURCE_RATE].
    Import,
}

/// Parse a `fmt ` chunk body.
fn parse_fmt(b: &[u8], rates: Rates) -> Result<WavSpec, WavError> {
    if b.len() < 16 { return malformed(format!("fmt chunk is {} bytes (at least 16 needed)", b.len())); }
    let (Some(tag), Some(channels), Some(rate), Some(block_align), Some(bits)) =
        (u16_at(b, 0), u16_at(b, 2), u32_at(b, 4), u16_at(b, 12), u16_at(b, 14))
    else {
        return malformed("short fmt chunk");
    };
    let code = if tag == FORMAT_EXTENSIBLE {
        // cbSize (2) + valid bits (2) + channel mask (4) + subformat GUID (16)
        if b.len() < 40 { return malformed("WAVE_FORMAT_EXTENSIBLE fmt chunk shorter than 40 bytes"); }
        let cb = u16_at(b, 16).unwrap_or(0);
        if cb < 22 { return malformed(format!("WAVE_FORMAT_EXTENSIBLE with cbSize {cb} (22 needed)")); }
        let valid = u16_at(b, 18).unwrap_or(0);
        if valid > bits { return malformed(format!("{valid} valid bits in a {bits}-bit container")); }
        if b[26..40] != SUBTYPE_SUFFIX { return Err(WavError::Unsupported("WAVE_FORMAT_EXTENSIBLE with a non-PCM, non-float subformat".into())); }
        u16_at(b, 24).unwrap_or(0)
    } else {
        tag
    };
    if channels == 0 { return malformed("0 channels"); }
    let format = match (code, bits) {
        (FORMAT_PCM, 16) => SampleFormat::Pcm16,
        (FORMAT_PCM, 24) => SampleFormat::Pcm24,
        (FORMAT_FLOAT, 32) => SampleFormat::F32,
        (FORMAT_PCM, n) => return Err(WavError::Unsupported(format!("PCM {n}-bit"))),
        (FORMAT_FLOAT, n) => return Err(WavError::Unsupported(format!("float {n}-bit"))),
        (c, _) => return Err(WavError::Unsupported(format!("format code 0x{c:04X}"))),
    };
    let want_align = channels as usize * format.bytes();
    if block_align as usize != want_align {
        return malformed(format!("block align {block_align}, expected {want_align} for {channels} x {bits}-bit"));
    }
    if channels > 2 { return Err(WavError::Unsupported(format!("{channels} channels"))); }
    match rates {
        Rates::Engine => if rate != SAMPLE_RATE { return Err(WavError::UnsupportedSampleRate(rate)); },
        Rates::Import => resample::check_rate(rate)?,
    }
    Ok(WavSpec { channels, sample_rate: rate, format })
}

/// Decode a WAV file held in memory (48 kHz only).
pub fn decode(bytes: &[u8]) -> Result<Wav, WavError> { decode_with(bytes, Rates::Engine) }

/// Like [decode] but accepts any sample rate in [MIN_SOURCE_RATE]..=[MAX_SOURCE_RATE]; the
/// result keeps the file's rate. Other rates give [WavError::UnsupportedSampleRate].
pub fn decode_any_rate(bytes: &[u8]) -> Result<Wav, WavError> { decode_with(bytes, Rates::Import) }

fn decode_with(bytes: &[u8], rates: Rates) -> Result<Wav, WavError> {
    if bytes.len() < 12 { return malformed(format!("{} bytes is too short for a RIFF header", bytes.len())); }
    if &bytes[0..4] != b"RIFF" { return malformed("no RIFF header"); }
    if &bytes[8..12] != b"WAVE" { return malformed("RIFF file is not WAVE"); }
    // The RIFF size is often wrong in the wild; chunks are bounded by the real buffer instead.
    let mut spec: Option<WavSpec> = None;
    let mut data: Option<&[u8]> = None;
    let mut i = 12usize;
    while i < bytes.len() {
        let Some(hdr) = bytes.get(i..i + 8) else {
            if spec.is_some() && data.is_some() { break; } // trailing junk after the audio
            return malformed(format!("truncated chunk header at byte {i}"));
        };
        let id: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let body_start = i + 8;
        let body_end = match body_start.checked_add(size) {
            Some(e) if e <= bytes.len() => e,
            _ => {
                if &id == b"data" {
                    return malformed(format!("data chunk declares {size} bytes but only {} remain (truncated file?)", bytes.len() - body_start));
                }
                if spec.is_some() && data.is_some() { break; } // truncated metadata after the audio
                return malformed(format!("chunk '{}' declares {size} bytes but only {} remain", String::from_utf8_lossy(&id), bytes.len() - body_start));
            }
        };
        let body = &bytes[body_start..body_end];
        match &id {
            b"fmt " => {
                if spec.is_some() { return malformed("two fmt chunks"); }
                spec = Some(parse_fmt(body, rates)?);
            }
            b"data" => {
                if spec.is_none() { return malformed("data chunk before the fmt chunk"); }
                if data.is_some() { return malformed("two data chunks"); }
                data = Some(body);
            }
            _ => {}
        }
        // chunks are word-aligned: an odd-sized body is followed by one pad byte
        i = body_end.saturating_add(size & 1);
    }
    let Some(spec) = spec else { return malformed("no fmt chunk") };
    let Some(data) = data else { return malformed("no data chunk") };
    let align = spec.channels as usize * spec.format.bytes();
    if data.len() % align != 0 {
        return malformed(format!("data is {} bytes, not a whole number of {align}-byte frames", data.len()));
    }
    let samples = decode_pcm_bytes(data, spec)?;
    Ok(Wav { spec, samples })
}

fn decode_pcm_bytes(data: &[u8], spec: WavSpec) -> Result<Vec<f32>, WavError> {
    let mut out = Vec::with_capacity(data.len() / spec.format.bytes());
    append_pcm_chunk(data, spec, 0, &mut out)?;
    Ok(out)
}

fn append_pcm_chunk(data: &[u8], spec: WavSpec, frame_base: usize, out: &mut Vec<f32>) -> Result<(), WavError> {
    match spec.format {
        SampleFormat::Pcm16 => {
            out.extend(data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0));
        }
        // sign-extend: put the 24 bits at the top of an i32, shift back down arithmetically
        SampleFormat::Pcm24 => {
            out.extend(data.chunks_exact(3).map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0));
        }
        SampleFormat::F32 => {
            let start = out.len();
            out.extend(data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
            if let Some(k) = out[start..].iter().position(|x| !x.is_finite()) {
                return malformed(format!("non-finite float sample at frame {}", frame_base + k / spec.channels as usize));
            }
        }
    }
    Ok(())
}

/// Stream-decode a WAV from a reader whose total byte length is `len` (any supported import rate),
/// without loading the whole file into a byte buffer first.
pub fn decode_reader_any_rate<R: Read>(r: R, len: u64) -> Result<Wav, WavError> {
    decode_reader(r, len, Rates::Import)
}

fn read_exact_or_malformed<R: Read>(r: &mut R, buf: &mut [u8], on_eof: impl FnOnce() -> String) -> Result<(), WavError> {
    match r.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => malformed(on_eof()),
        Err(e) => Err(WavError::Io(e)),
    }
}

fn decode_reader<R: Read>(r: R, len: u64, rates: Rates) -> Result<Wav, WavError> {
    if len < 12 { return malformed(format!("{len} bytes is too short for a RIFF header")); }
    let mut r = BufReader::with_capacity(64 * 1024, r);
    let mut head = [0u8; 12];
    read_exact_or_malformed(&mut r, &mut head, || format!("{len} bytes is too short for a RIFF header"))?;
    if &head[0..4] != b"RIFF" { return malformed("no RIFF header"); }
    if &head[8..12] != b"WAVE" { return malformed("RIFF file is not WAVE"); }

    let mut spec: Option<WavSpec> = None;
    let mut samples: Option<Vec<f32>> = None;
    let mut pos = 12u64;
    let mut scratch = Vec::new();
    while pos < len {
        if len - pos < 8 {
            if spec.is_some() && samples.is_some() { break; }
            return malformed(format!("truncated chunk header at byte {pos}"));
        }
        let mut hdr = [0u8; 8];
        read_exact_or_malformed(&mut r, &mut hdr, || format!("truncated chunk header at byte {pos}"))?;
        let id: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let body_start = pos + 8;
        let body_end = match body_start.checked_add(size) {
            Some(e) if e <= len => e,
            _ => {
                if &id == b"data" {
                    return malformed(format!("data chunk declares {size} bytes but only {} remain (truncated file?)", len - body_start));
                }
                if spec.is_some() && samples.is_some() { break; }
                return malformed(format!("chunk '{}' declares {size} bytes but only {} remain", String::from_utf8_lossy(&id), len - body_start));
            }
        };
        match &id {
            b"fmt " => {
                if spec.is_some() { return malformed("two fmt chunks"); }
                let mut body = vec![0u8; size as usize];
                read_exact_or_malformed(&mut r, &mut body, || format!("chunk 'fmt ' declares {size} bytes but ended early"))?;
                spec = Some(parse_fmt(&body, rates)?);
            }
            b"data" => {
                let Some(sp) = spec else { return malformed("data chunk before the fmt chunk"); };
                if samples.is_some() { return malformed("two data chunks"); }
                let align = sp.channels as usize * sp.format.bytes();
                let size_usize = usize::try_from(size).map_err(|_| WavError::TooLarge)?;
                if size_usize % align != 0 {
                    return malformed(format!("data is {size_usize} bytes, not a whole number of {align}-byte frames"));
                }
                let mut out = Vec::with_capacity(size_usize / sp.format.bytes());
                let chunk_bytes = ((64 * 1024) / align).max(1) * align;
                scratch.resize(chunk_bytes.min(size_usize), 0);
                let mut left = size_usize;
                let mut frame_base = 0usize;
                while left > 0 {
                    let take = left.min(scratch.len());
                    read_exact_or_malformed(&mut r, &mut scratch[..take], || format!("data chunk declares {size} bytes but ended early"))?;
                    append_pcm_chunk(&scratch[..take], sp, frame_base, &mut out)?;
                    frame_base += take / align;
                    left -= take;
                }
                samples = Some(out);
            }
            _ => {
                let mut skipped = 0u64;
                let mut buf = [0u8; 8192];
                while skipped < size {
                    let take = ((size - skipped) as usize).min(buf.len());
                    read_exact_or_malformed(&mut r, &mut buf[..take], || format!("chunk '{}' ended early", String::from_utf8_lossy(&id)))?;
                    skipped += take as u64;
                }
            }
        }
        let pad = size & 1;
        if pad == 1 && body_end < len {
            let mut b = [0u8; 1];
            read_exact_or_malformed(&mut r, &mut b, || "truncated pad byte".into())?;
            pos = body_end + 1;
        } else {
            pos = body_end;
        }
    }
    let Some(spec) = spec else { return malformed("no fmt chunk") };
    let Some(samples) = samples else { return malformed("no data chunk") };
    Ok(Wav { spec, samples })
}

/// Header metadata of a WAV file (read without decoding its audio samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WavHeader {
    pub spec: WavSpec,
    pub frames: usize,
}

/// Read only a WAV file's chunks and headers (any supported import rate), validating structure
/// and frame alignment without reading or decoding the sample data.
pub fn probe_file(path: impl AsRef<Path>) -> Result<WavHeader, WavError> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len < 12 { return malformed(format!("{len} bytes is too short for a RIFF header")); }
    let mut head = [0u8; 12];
    read_exact_or_malformed(&mut f, &mut head, || format!("{len} bytes is too short for a RIFF header"))?;
    if &head[0..4] != b"RIFF" { return malformed("no RIFF header"); }
    if &head[8..12] != b"WAVE" { return malformed("RIFF file is not WAVE"); }

    let mut spec: Option<WavSpec> = None;
    let mut frames: Option<usize> = None;
    let mut pos = 12u64;
    while pos < len {
        if len - pos < 8 {
            if spec.is_some() && frames.is_some() { break; }
            return malformed(format!("truncated chunk header at byte {pos}"));
        }
        let mut hdr = [0u8; 8];
        read_exact_or_malformed(&mut f, &mut hdr, || format!("truncated chunk header at byte {pos}"))?;
        let id: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let body_start = pos + 8;
        let body_end = match body_start.checked_add(size) {
            Some(e) if e <= len => e,
            _ => {
                if &id == b"data" {
                    return malformed(format!("data chunk declares {size} bytes but only {} remain (truncated file?)", len - body_start));
                }
                if spec.is_some() && frames.is_some() { break; }
                return malformed(format!("chunk '{}' declares {size} bytes but only {} remain", String::from_utf8_lossy(&id), len - body_start));
            }
        };
        let next = if (size & 1) == 1 && body_end < len { body_end + 1 } else { body_end };
        match &id {
            b"fmt " => {
                if spec.is_some() { return malformed("two fmt chunks"); }
                let mut body = vec![0u8; size as usize];
                read_exact_or_malformed(&mut f, &mut body, || format!("chunk 'fmt ' declares {size} bytes but ended early"))?;
                spec = Some(parse_fmt(&body, Rates::Import)?);
                if next > body_end { f.seek(SeekFrom::Start(next))?; }
            }
            b"data" => {
                let Some(sp) = spec else { return malformed("data chunk before the fmt chunk"); };
                if frames.is_some() { return malformed("two data chunks"); }
                let align = sp.channels as usize * sp.format.bytes();
                let size_usize = usize::try_from(size).map_err(|_| WavError::TooLarge)?;
                if size_usize % align != 0 {
                    return malformed(format!("data is {size_usize} bytes, not a whole number of {align}-byte frames"));
                }
                frames = Some(size_usize / align);
                f.seek(SeekFrom::Start(next))?;
            }
            _ => {
                f.seek(SeekFrom::Start(next))?;
            }
        }
        pos = next;
    }
    let Some(spec) = spec else { return malformed("no fmt chunk") };
    let Some(frames) = frames else { return malformed("no data chunk") };
    Ok(WavHeader { spec, frames })
}

/// Read and decode a WAV file (48 kHz only).
pub fn read_file(path: impl AsRef<Path>) -> Result<Wav, WavError> {
    let f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    decode_reader(f, len, Rates::Engine)
}

/// Read and decode a WAV file at its own rate ([decode_any_rate]).
pub fn read_file_any_rate(path: impl AsRef<Path>) -> Result<Wav, WavError> {
    let f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    decode_reader(f, len, Rates::Import)
}

/// What the import path produced.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// The audio at [SAMPLE_RATE] (always 48 kHz). `spec.format` is the source file's encoding;
    /// resampled samples are no longer on that format's integer grid and may slightly exceed
    /// ±1.0 (sinc overshoot near full-scale transients).
    pub wav: Wav,
    /// The source file's sample rate.
    pub source_rate: u32,
}

/// Decode a WAV file at any supported rate ([decode_any_rate]) and resample it to 48 kHz
/// ([resample()]); a 48 kHz file passes through bit-identical.
pub fn decode_resampled(bytes: &[u8]) -> Result<Imported, WavError> {
    let w = decode_any_rate(bytes)?;
    let source_rate = w.spec.sample_rate;
    let samples = if source_rate == SAMPLE_RATE { w.samples } else { resample(&w.samples, w.spec.channels, source_rate, SAMPLE_RATE)? };
    Ok(Imported { wav: Wav { spec: WavSpec { sample_rate: SAMPLE_RATE, ..w.spec }, samples }, source_rate })
}

/// Read a WAV file at any supported rate and resample it to 48 kHz ([decode_resampled]).
pub fn read_file_resampled(path: impl AsRef<Path>) -> Result<Imported, WavError> {
    let w = read_file_any_rate(path)?;
    let source_rate = w.spec.sample_rate;
    let samples = if source_rate == SAMPLE_RATE { w.samples } else { resample(&w.samples, w.spec.channels, source_rate, SAMPLE_RATE)? };
    Ok(Imported { wav: Wav { spec: WavSpec { sample_rate: SAMPLE_RATE, ..w.spec }, samples }, source_rate })
}

/// Bit-exact half-away-from-zero quantization of a finite `f32` to `i16`, matching
/// `(x * 32768.0).round().clamp(-32768.0, 32767.0) as i16` without a per-sample libc `roundf` call.
#[inline(always)]
fn quant_pcm16(x: f32) -> i16 {
    let v = (f64::from(x) * 32768.0).clamp(-32768.0, 32767.0);
    (v + 0.5_f64.copysign(v)) as i32 as i16
}

/// Bit-exact half-away-from-zero quantization of a finite `f32` to signed 24-bit in `i32`, matching
/// `(x as f64 * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32` inline in SSE2/NEON.
#[inline(always)]
fn quant_pcm24(x: f32) -> i32 {
    let v = (f64::from(x) * 8_388_608.0).clamp(-8_388_608.0, 8_388_607.0);
    (v + 0.5_f64.copysign(v)) as i32
}

/// Header parameters for a valid WAV of `frames` frames.
struct Header {
    riff_len: u32,
    data_len: u32,
    frames: u32,
    fmt_len: u32,
    block_align: u16,
    bits: u16,
    float: bool,
    pad: usize,
}

fn check_header(spec: &WavSpec, frames: usize) -> Result<Header, WavError> {
    if !(1..=2).contains(&spec.channels) {
        return Err(WavError::InvalidInput(format!("{} channels (only mono and stereo)", spec.channels)));
    }
    if spec.sample_rate != SAMPLE_RATE { return Err(WavError::UnsupportedSampleRate(spec.sample_rate)); }
    let ch = spec.channels as usize;
    let bytes = spec.format.bytes();
    let total_samples = frames.checked_mul(ch).ok_or(WavError::TooLarge)?;
    let data_len = total_samples.checked_mul(bytes).ok_or(WavError::TooLarge)?;
    let float = spec.format == SampleFormat::F32;
    let (fmt_len, fact_len) = if float { (18usize, 12usize) } else { (16, 0) };
    let pad = data_len & 1;
    // "WAVE" + fmt chunk + fact chunk + data chunk header + data + pad
    let riff_len = (4 + 8 + fmt_len + fact_len + 8).checked_add(data_len).and_then(|n| n.checked_add(pad)).ok_or(WavError::TooLarge)?;
    let riff_len = u32::try_from(riff_len).map_err(|_| WavError::TooLarge)?;
    let frames = u32::try_from(frames).map_err(|_| WavError::TooLarge)?;
    Ok(Header {
        riff_len,
        data_len: data_len as u32,
        frames,
        fmt_len: fmt_len as u32,
        block_align: (ch * bytes) as u16,
        bits: (bytes * 8) as u16,
        float,
        pad,
    })
}

fn write_header(out: &mut Vec<u8>, spec: &WavSpec, h: &Header) {
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&h.riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&h.fmt_len.to_le_bytes());
    out.extend_from_slice(&(if h.float { FORMAT_FLOAT } else { FORMAT_PCM }).to_le_bytes());
    out.extend_from_slice(&spec.channels.to_le_bytes());
    out.extend_from_slice(&spec.sample_rate.to_le_bytes());
    out.extend_from_slice(&(spec.sample_rate * h.block_align as u32).to_le_bytes());
    out.extend_from_slice(&h.block_align.to_le_bytes());
    out.extend_from_slice(&h.bits.to_le_bytes());
    if h.float {
        out.extend_from_slice(&0u16.to_le_bytes()); // cbSize
        out.extend_from_slice(b"fact");
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&h.frames.to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&h.data_len.to_le_bytes());
}

/// Check that `spec` and `frames` fit in a valid WAV (including the 4 GiB RIFF limit).
pub fn check_wav_size(spec: &WavSpec, frames: usize) -> Result<(), WavError> {
    check_header(spec, frames).map(|_| ())
}

/// Quantize planar stereo samples in place to the exact values [`decode`] produces after
/// [`encode`] in `format`, checking finiteness first.
pub fn quantize_planar_in_place(format: SampleFormat, left: &mut [f32], right: &mut [f32]) -> Result<(), WavError> {
    if left.len() != right.len() {
        return Err(WavError::InvalidInput(format!("channel lengths differ ({} vs {})", left.len(), right.len())));
    }
    if let Some(frame) = left.iter().zip(right.iter()).position(|(a, b)| !a.is_finite() || !b.is_finite()) {
        return Err(WavError::InvalidInput(format!("non-finite sample at frame {frame}")));
    }
    match format {
        SampleFormat::F32 => {}
        SampleFormat::Pcm16 => {
            for x in left.iter_mut().chain(right.iter_mut()) { *x = quant_pcm16(*x) as f32 / 32768.0; }
        }
        SampleFormat::Pcm24 => {
            for x in left.iter_mut().chain(right.iter_mut()) { *x = quant_pcm24(*x) as f32 / 8_388_608.0; }
        }
    }
    Ok(())
}

/// Stream-encode planar stereo samples as a WAV directly into `w` (byte-identical to [`encode`],
/// without allocating interleaved samples or a full WAV buffer in memory).
pub fn write_planar<W: Write>(w: &mut W, spec: &WavSpec, left: &[f32], right: &[f32]) -> Result<(), WavError> {
    if spec.channels != 2 {
        return Err(WavError::InvalidInput(format!("write_planar expects stereo (got {} channels)", spec.channels)));
    }
    if left.len() != right.len() {
        return Err(WavError::InvalidInput(format!("channel lengths differ ({} vs {})", left.len(), right.len())));
    }
    if let Some(frame) = left.iter().zip(right.iter()).position(|(a, b)| !a.is_finite() || !b.is_finite()) {
        return Err(WavError::InvalidInput(format!("non-finite sample at frame {frame}")));
    }
    let h = check_header(spec, left.len())?;
    let mut buf = Vec::with_capacity(64 * 1024);
    write_header(&mut buf, spec, &h);
    w.write_all(&buf)?;
    let frame_bytes = spec.format.bytes() * 2;
    let chunk_frames = (64 * 1024) / frame_bytes;
    for (cl, cr) in left.chunks(chunk_frames).zip(right.chunks(chunk_frames)) {
        buf.clear();
        match spec.format {
            SampleFormat::Pcm16 => {
                for (&l, &r) in cl.iter().zip(cr) {
                    buf.extend_from_slice(&quant_pcm16(l).to_le_bytes());
                    buf.extend_from_slice(&quant_pcm16(r).to_le_bytes());
                }
            }
            SampleFormat::Pcm24 => {
                for (&l, &r) in cl.iter().zip(cr) {
                    buf.extend_from_slice(&quant_pcm24(l).to_le_bytes()[..3]);
                    buf.extend_from_slice(&quant_pcm24(r).to_le_bytes()[..3]);
                }
            }
            SampleFormat::F32 => {
                for (&l, &r) in cl.iter().zip(cr) {
                    buf.extend_from_slice(&l.to_le_bytes());
                    buf.extend_from_slice(&r.to_le_bytes());
                }
            }
        }
        w.write_all(&buf)?;
    }
    if h.pad == 1 { w.write_all(&[0])?; }
    Ok(())
}

/// Encode interleaved samples as a WAV file.
pub fn encode(spec: &WavSpec, samples: &[f32]) -> Result<Vec<u8>, WavError> {
    if !(1..=2).contains(&spec.channels) {
        return Err(WavError::InvalidInput(format!("{} channels (only mono and stereo)", spec.channels)));
    }
    if spec.sample_rate != SAMPLE_RATE { return Err(WavError::UnsupportedSampleRate(spec.sample_rate)); }
    let ch = spec.channels as usize;
    if samples.len() % ch != 0 {
        return Err(WavError::InvalidInput(format!("{} samples is not a whole number of {ch}-channel frames", samples.len())));
    }
    if let Some(k) = samples.iter().position(|x| !x.is_finite()) {
        return Err(WavError::InvalidInput(format!("non-finite sample at frame {}", k / ch)));
    }
    let h = check_header(spec, samples.len() / ch)?;
    let mut out = Vec::with_capacity(h.riff_len as usize + 8);
    write_header(&mut out, spec, &h);
    match spec.format {
        SampleFormat::Pcm16 => {
            for &x in samples { out.extend_from_slice(&quant_pcm16(x).to_le_bytes()); }
        }
        SampleFormat::Pcm24 => {
            for &x in samples { out.extend_from_slice(&quant_pcm24(x).to_le_bytes()[..3]); }
        }
        SampleFormat::F32 => {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: finite f32s have no padding and match little-endian wire bytes directly.
                let bytes = unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), samples.len() * 4) };
                out.extend_from_slice(bytes);
            }
            #[cfg(not(target_endian = "little"))]
            for &x in samples { out.extend_from_slice(&x.to_le_bytes()); }
        }
    }
    if h.pad == 1 { out.push(0); }
    debug_assert_eq!(out.len(), h.riff_len as usize + 8);
    Ok(out)
}

/// Encode and write a WAV file (replacing any existing file).
pub fn write_file(path: impl AsRef<Path>, spec: &WavSpec, samples: &[f32]) -> Result<(), WavError> {
    let bytes = encode(spec, samples)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests;
