//! What the AAC decoder can't do, found before it does it wrong.
//!
//! symphonia decodes AAC-LC. HE-AAC (v1 and v2) is AAC-LC at half the sample rate plus SBR data
//! from which the upper half of the spectrum is rebuilt; a decoder that skips that data returns
//! dull audio and no error. Files say they are HE-AAC in one of three ways:
//!
//! 1. the object type in the MP4's AudioSpecificConfig is 5 or 29;
//! 2. it is 2 (LC), and an extension after it says SBR is present ([check_config]);
//! 3. nothing says so, and the decoder has to notice the data (always so in ADTS): [has_sbr].

use crate::{unsupported, MediaError};

pub(crate) fn he_aac<T>() -> Result<T, MediaError> { unsupported("HE-AAC") }

struct Bits<'a>(&'a [u8]);

impl Bits<'_> {
    fn len(&self) -> usize { self.0.len() * 8 }
    /// `n` ≤ 24 bits at bit `at`; past the end reads as zeros.
    fn get(&self, at: usize, n: usize) -> u32 {
        (at..at + n).fold(0, |v, i| v << 1 | self.0.get(i / 8).map_or(0, |b| (b >> (7 - i % 8) & 1) as u32))
    }
}

fn check(object_type: u32, channels: u32) -> Result<(), MediaError> {
    match object_type {
        2 => {}
        5 | 29 => return he_aac(),
        n => return unsupported(format!("AAC object type {n}")),
    }
    match channels {
        1 | 2 => Ok(()),
        0 => unsupported("AAC with its own channel layout"),
        7 => unsupported("AAC with 8 channels"),
        n => unsupported(format!("AAC with {n} channels")),
    }
}

/// An MP4's AudioSpecificConfig (ISO 14496-3, 1.6.2.1).
pub fn check_config(config: &[u8]) -> Result<(), MediaError> {
    let b = Bits(config);
    let mut i = 5;
    let mut object_type = b.get(0, 5);
    if object_type == 31 { object_type = 32 + b.get(5, 6); i += 6; }
    let rate_index = b.get(i, 4);
    i += if rate_index == 15 { 28 } else { 4 };
    check(object_type, b.get(i, 4))?;
    // GASpecificConfig: frame length, core coder and extension flags; then maybe the extension
    if b.get(i + 4, 1) == 1 { return unsupported("AAC with 960-sample frames"); }
    let ext = i + 4 + 3;
    if b.get(ext, 11) == 0x2B7 && b.get(ext + 11, 5) == 5 && b.get(ext + 16, 1) == 1 { return he_aac(); }
    Ok(())
}

/// The first header of an ADTS stream.
pub fn check_adts(b: &[u8]) -> Result<(), MediaError> {
    let b = Bits(b);
    check(b.get(16, 2) + 1, b.get(23, 3))
}

/// Does this AAC frame end with SBR data?
///
/// SBR travels in a fill element (id 6) of extension type 13 or 14 after the audio, followed only
/// by more fill elements, the end marker (7) and zeros up to the byte. Finding the end of the
/// audio would mean decoding it, so every bit position is tried as the start of such a tail; the
/// lengths have to fit the frame's end exactly. By chance that happens in up to 2% of AAC-LC frames
/// (measured on five streams of two encoders); in HE-AAC it is all of them. Judge by many frames.
pub fn has_sbr(frame: &[u8]) -> bool {
    let b = Bits(frame);
    let Some(last) = frame.last().filter(|x| **x != 0) else { return false };
    let Some(end) = (b.len() - last.trailing_zeros() as usize).checked_sub(3) else { return false };
    if b.get(end, 3) != 7 { return false; }
    // the fill element at `at`: where its bytes start, and where it ends
    let fill = |at: usize| -> Option<(usize, usize)> {
        if at + 7 > end || b.get(at, 3) != 6 { return None; }
        let (count, body) = match b.get(at + 3, 4) as usize { 15 => (14 + b.get(at + 7, 8) as usize, at + 15), n => (n, at + 7) };
        let next = body + count * 8;
        (next <= end).then_some((body, next))
    };
    (0..end).any(|at| {
        let Some((body, mut next)) = fill(at) else { return false };
        if next == body || !matches!(b.get(body, 4), 13 | 14) { return false; }
        while let Some((_, n)) = fill(next) { next = n; }
        next == end
    })
}
