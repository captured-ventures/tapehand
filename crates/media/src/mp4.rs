//! When the audio of an MP4 starts and ends: the edit list, or iTunes' `iTunSMPB` tag.
//!
//! symphonia reads both and uses neither. The edit list (`moov/trak/edts/elst`) says which part of
//! a track's media is played, in order: `media_time` in the track's time scale, `-1` for a pause,
//! durations in the movie's time scale (often milliseconds, so an end within one such unit of the
//! media's end means the end). Encoders use it to skip their delay, video tools to trim the audio
//! or start it later.
//!
//! `iTunSMPB` holds hexadecimal numbers: a zero, the delay, the padding and the length in samples.
//! It counts when there is no edit list, or only one that plays everything.

use std::io::{Read, Seek, SeekFrom};

use crate::{rescale, unsupported, MediaError, MAX_SILENCE_SECONDS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Start in the media, in its time scale; None: silence.
    pub media_time: Option<u64>,
    /// In the movie's time scale; 0: to the end.
    pub duration: u64,
    /// Played at normal speed.
    pub normal_rate: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    pub movie_scale: u32,
    pub media_scale: u32,
    pub edits: Vec<Edit>,
    /// Delay and length in samples.
    pub itunes: Option<(u64, u64)>,
}

/// The boxes in `b`: type and content.
fn boxes(b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = b;
    std::iter::from_fn(move || {
        let head = rest.get(..8)?;
        let kind: [u8; 4] = head[4..8].try_into().ok()?;
        let (start, size) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (8, rest.len()),
            1 => (16, usize::try_from(u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?)).ok()?),
            n => (8, n as usize),
        };
        let body = rest.get(start..size)?;
        rest = &rest[size..];
        Some((kind, body))
    })
}

fn child<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> { boxes(b).find(|(k, _)| k == kind).map(|(_, body)| body) }
fn u32_at(b: &[u8], i: usize) -> Option<u32> { Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?)) }
fn u64_at(b: &[u8], i: usize) -> Option<u64> { Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?)) }
/// The time scale in an `mvhd` or `mdhd` box.
fn time_scale(b: &[u8]) -> Option<u32> { u32_at(b, if b.first()? == &1 { 20 } else { 12 }) }

fn edits(elst: &[u8]) -> Option<Vec<Edit>> {
    let wide = elst.first()? == &1;
    let step = if wide { 20 } else { 12 };
    (0..u32_at(elst, 4)? as usize).map(|i| {
        let at = 8 + i * step;
        let (duration, time, rate) = if wide {
            (u64_at(elst, at)?, u64_at(elst, at + 8)? as i64, u32_at(elst, at + 16)?)
        } else {
            (u32_at(elst, at)? as u64, u32_at(elst, at + 4)? as i32 as i64, u32_at(elst, at + 8)?)
        };
        Some(Edit { media_time: u64::try_from(time).ok(), duration, normal_rate: rate == 0x0001_0000 })
    }).collect()
}

fn itunes(moov: &[u8]) -> Option<(u64, u64)> {
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
    let udta = child(moov, b"udta")?;
    let tag = &udta[find(udta, b"iTunSMPB")?..];
    let text = tag.get(find(tag, b"data")? + 12..)?; // after the type, flags and locale
    let text = std::str::from_utf8(&text[..text.iter().position(|c| !c.is_ascii_hexdigit() && *c != b' ').unwrap_or(text.len())]).ok()?;
    let mut n = text.split_ascii_whitespace().map(|x| u64::from_str_radix(x, 16));
    let (delay, _padding, length) = (n.nth(1)?.ok()?, n.next()?.ok()?, n.next()?.ok()?);
    (length > 0).then_some((delay, length))
}

/// Maximum `moov` box size read into memory when streaming from a file (guards hostile files).
const MAX_MOOV_BYTES: u64 = 64 << 20;

fn timing_from_moov(moov: &[u8], id: u32) -> Timing {
    let trak = boxes(moov).filter(|(k, _)| k == b"trak").map(|(_, b)| b).find(|t| {
        child(t, b"tkhd").and_then(|h| u32_at(h, if h.first()? == &1 { 20 } else { 12 })) == Some(id)
    });
    Timing {
        movie_scale: child(moov, b"mvhd").and_then(time_scale).unwrap_or(0),
        media_scale: trak.and_then(|t| child(child(t, b"mdia")?, b"mdhd")).and_then(time_scale).unwrap_or(0),
        edits: trak.and_then(|t| edits(child(child(t, b"edts")?, b"elst")?)).unwrap_or_default(),
        itunes: itunes(moov),
    }
}

/// The timing of track `id` (its `tkhd` id). What isn't there is left empty.
pub fn timing(file: &[u8], id: u32) -> Timing {
    let Some(moov) = child(file, b"moov") else { return Timing::default() };
    timing_from_moov(moov, id)
}

/// Stream-scan top-level boxes in `[start, end)` of `r`, seeking past `mdat` and reading only the
/// `moov` box into memory. Produces the same [Timing] as [`timing`].
pub fn timing_from_reader<R: Read + Seek>(r: &mut R, start: u64, end: u64, id: u32) -> Timing {
    let mut pos = start;
    while pos.saturating_add(8) <= end {
        if r.seek(SeekFrom::Start(pos)).is_err() { return Timing::default(); }
        let mut head = [0u8; 8];
        if r.read_exact(&mut head).is_err() { return Timing::default(); }
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        let (hdr_len, size) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (8u64, end - pos),
            1 => {
                let mut ext = [0u8; 8];
                if pos.saturating_add(16) > end || r.read_exact(&mut ext).is_err() { return Timing::default(); }
                (16u64, u64::from_be_bytes(ext))
            }
            n => (8u64, n as u64),
        };
        if size < hdr_len || pos.saturating_add(size) > end { return Timing::default(); }
        let body_len = size - hdr_len;
        if &kind == b"moov" {
            if body_len > MAX_MOOV_BYTES { return Timing::default(); }
            let mut moov = vec![0u8; body_len as usize];
            if r.read_exact(&mut moov).is_err() { return Timing::default(); }
            return timing_from_moov(&moov, id);
        }
        pos += size;
    }
    Timing::default()
}

impl Timing {
    /// The file says where its audio starts.
    pub fn known(&self) -> bool { !self.edits.is_empty() || self.itunes.is_some() }

    /// Lay `samples` (the whole decoded media, starting `origin` frames into its time line) out as
    /// the file says. Returns how many frames went from the start.
    pub fn apply(&self, samples: &mut Vec<f32>, channels: usize, rate: u32, origin: u64) -> Result<usize, MediaError> {
        let len = (samples.len() / channels) as u64;
        let movie = |x: u64| rescale(x, self.movie_scale, rate);
        let tick = movie(1) + 1;
        // the frames an edit plays
        let part = |start: u64, duration: u64| {
            let from = rescale(start, self.media_scale, rate).saturating_sub(origin).min(len);
            let to = from.saturating_add(movie(duration));
            (from, if duration == 0 || to.saturating_add(tick) >= len { len } else { to })
        };
        let everything = match self.edits[..] {
            [] => true,
            [Edit { media_time: Some(t), duration, .. }] => part(t, duration) == (0, len),
            _ => false,
        };
        if everything {
            let Some((delay, length)) = self.itunes else { return Ok(0) };
            let (from, to) = (delay.min(len), delay.saturating_add(length).min(len));
            samples.truncate(to as usize * channels);
            samples.drain(..from as usize * channels);
            return Ok(from as usize);
        }
        if self.edits.iter().any(|e| e.media_time.is_some() && !e.normal_rate) { return unsupported("MP4 with audio played at another speed"); }
        // room for a late start and for a part played twice, not for a broken list
        let most = 2 * len + MAX_SILENCE_SECONDS * rate as u64;
        let mut out: Vec<f32> = Vec::new();
        let mut lead = None;
        for e in &self.edits {
            let frames = match e.media_time { None => movie(e.duration), Some(t) => { let (a, b) = part(t, e.duration); b - a } };
            if ((out.len() / channels) as u64).saturating_add(frames) > most { return unsupported("MP4 whose edit list is far longer than its audio"); }
            match e.media_time {
                None => out.resize(out.len() + frames as usize * channels, 0.0),
                Some(t) => {
                    let from = part(t, e.duration).0 as usize;
                    lead.get_or_insert(from.saturating_sub(out.len() / channels));
                    out.extend_from_slice(&samples[from * channels..(from + frames as usize) * channels]);
                }
            }
        }
        *samples = out;
        Ok(lead.unwrap_or(0))
    }
}
