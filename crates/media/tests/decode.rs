//! Every file in `tests/data` against the signal it was made from: same length, same place to the
//! sample, and close to it (exactly it for FLAC).

mod common;

use common::{signal, LENGTH_S, ONSET_S};
use tapehand_media::{decode, Audio, MediaError};
use tapehand_wavio::{SampleFormat, WavSpec};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
}

/// How far `x` lies behind `want` (frames, within 1500 of `near`), and the error at that offset
/// relative to `want`, dB.
fn compare(x: &[f32], want: &[f32], near: i64) -> (i64, f64) {
    let error = |lag: i64, step: usize| -> f64 {
        let (mut e, mut s) = (0.0f64, 0.0f64);
        for i in (0..want.len()).step_by(step) {
            let a = usize::try_from(i as i64 + lag).ok().and_then(|k| x.get(k)).copied().unwrap_or(0.0) as f64;
            e += (a - want[i] as f64).powi(2);
            s += (want[i] as f64).powi(2);
        }
        10.0 * (e / s).log10()
    };
    let best = (near - 1500..=near + 1500).min_by(|a, b| error(*a, 7).total_cmp(&error(*b, 7))).unwrap();
    (best, error(best, 1))
}

/// Both channels start `late` frames after the original and are within `db` of it.
fn check(name: &str, a: &Audio, format: &str, rate: u32, channels: u16, late: i64, db: f64) {
    assert_eq!((a.format, a.sample_rate, a.channels), (format, rate, channels), "{name}");
    let want = signal(rate, channels as usize, if channels == 1 { 24 } else { 16 });
    for c in 0..channels as usize {
        let w: Vec<f32> = want.iter().skip(c).step_by(channels as usize).copied().collect();
        let (lag, error) = compare(&a.channel(c), &w, late);
        println!("{name} channel {c}: {} frames, lag {lag}, error {error:.1} dB", a.frames());
        assert_eq!(lag, late, "{name} channel {c}: offset");
        assert!(error < db, "{name} channel {c}: error {error:.1} dB");
    }
}

#[test]
fn flac_is_the_original_to_the_bit() {
    for (name, rate, channels, bits) in [("stereo48.flac", 48_000, 2, 16), ("mono441-24bit.flac", 44_100, 1, 24)] {
        let a = decode(&data(name)).unwrap();
        assert_eq!((a.format, a.sample_rate, a.channels as usize), ("flac", rate, channels), "{name}");
        assert!(a.samples == signal(rate, channels, bits), "{name}");
        assert_eq!(a.notes, [""; 0], "{name}");
    }
}

#[test]
fn encoder_delay_is_taken_off_where_the_file_states_it() {
    for (name, format, rate, channels, db) in [
        ("stereo48.mp3", "mp3", 48_000, 2, -20.0), ("mono441.mp3", "mp3", 44_100, 1, -20.0),
        ("stereo48.m4a", "aac", 48_000, 2, -20.0), ("mono441.m4a", "aac", 44_100, 1, -20.0), ("itunes.m4a", "aac", 48_000, 2, -20.0),
    ] {
        let a = decode(&data(name)).unwrap();
        check(name, &a, format, rate, channels, 0, db);
        assert_eq!(a.frames(), (rate as f64 * LENGTH_S) as usize, "{name}: length");
        assert_eq!(a.notes, [""; 0], "{name}");
    }
}

#[test]
fn an_unknown_delay_is_left_in_and_noted() {
    for (name, format, late) in [("untagged.mp3", "mp3", 1105), ("stream.aac", "aac", 1024), ("fragmented.m4a", "aac", 1024)] {
        let a = decode(&data(name)).unwrap();
        check(name, &a, format, 48_000, 2, late, -20.0);
        assert!(a.notes.len() == 1 && a.notes[0].contains("doesn't say"), "{name}: {:?}", a.notes);
    }
}

#[test]
fn the_audio_of_a_video_starts_where_it_does_in_the_video() {
    // Made to start at 0.1 s (4800). The file says: a pause of 78 ms (3744), then the whole media with
    // its 1024 samples of delay, as MP4 pauses are in milliseconds. ffmpeg plays it at 4768 too.
    let a = decode(&data("video.mp4")).unwrap();
    check("video.mp4", &a, "aac", 48_000, 2, 4768, -20.0);
    assert!(a.samples[..3744 * 2].iter().all(|x| *x == 0.0), "the pause");
    assert_eq!(a.frames(), 4768 + 48_000);
    assert_eq!(a.notes, [""; 0]);
}

#[test]
fn what_cant_be_read_says_so() {
    for (name, needle) in [("he.m4a", "HE-AAC"), ("he.aac", "HE-AAC"), ("surround.m4a", "6 channels"), ("alac.m4a", "ALAC")] {
        match decode(&data(name)) {
            Err(e @ MediaError::Unsupported(_)) => {
                let m = e.to_string();
                assert!(m.contains(needle) && m.contains("ffmpeg"), "{name}: {m}");
            }
            r => panic!("{name}: {r:?}"),
        }
    }
}

/// The original with `gap` silent: everything else has to be where it was.
fn check_damage(name: &str, bytes: &[u8], clean: &Audio) {
    let a = decode(bytes).unwrap();
    println!("{name}: {:?}", a.notes);
    assert_eq!(a.frames(), clean.frames(), "{name}: length");
    let n = a.samples.len();
    assert!(a.samples[n - 9600..] == clean.samples[n - 9600..], "{name}: the end is where it was");
    assert!(a.samples != clean.samples, "{name}: it was damaged");
    assert!(a.notes.iter().any(|x| x.starts_with("damaged: 0.") && x.contains("the first at 0.")), "{name}: {:?}", a.notes);
}

#[test]
fn damage_becomes_silence_and_the_rest_stays_in_sync() {
    for name in ["stereo48.flac", "stereo48.m4a"] {
        let mut b = data(name);
        let clean = decode(&b).unwrap();
        let at = b.len() / 2;
        for x in &mut b[at..at + 40] { *x = 0xFF; }
        check_damage(name, &b, &clean);
    }
}

#[test]
fn a_file_that_ends_early_is_noted() {
    for name in ["stereo48.flac", "stereo48.mp3"] {
        let b = data(name);
        let a = decode(&b[..b.len() * 6 / 10]).unwrap();
        println!("{name}: {} frames, {:?}", a.frames(), a.notes);
        assert!(a.frames() < 40_000, "{name}");
        assert!(a.notes.len() == 1 && a.notes[0].contains("ends early") && a.notes[0].contains("1.00 s"), "{name}: {:?}", a.notes);
        let onset = a.channel(0).iter().position(|x| x.abs() > 0.3).unwrap();
        assert!(onset.abs_diff((ONSET_S * 48_000.0) as usize) < 20, "{name}: starts where it did ({onset})");
    }
    // an MP4 written with its index at the end can't be read without it
    let b = data("stereo48.m4a");
    assert!(decode(&b[..b.len() * 6 / 10]).is_err());
}

/// Damaged copies of `clean`: a few bytes changed in each, and one in five cut short.
/// The same copies every time for the same `state`.
fn damaged(clean: &[u8], copies: usize, state: &mut u64) -> Vec<Vec<u8>> {
    let mut next = || { *state ^= *state << 13; *state ^= *state >> 7; *state ^= *state << 17; *state };
    (0..copies)
        .map(|copy| {
            let mut b = clean.to_vec();
            // headers matter most: half the changes go into the first or the last kilobyte
            for _ in 0..1 + next() % 8 {
                let n = b.len() as u64;
                let at = match next() % 4 { 0 => next() % 1024, 1 => n - 1 - next() % 1024, _ => next() % n };
                b[at as usize] = next() as u8;
            }
            if copy % 5 == 0 { b.truncate((next() % b.len() as u64) as usize); }
            b
        })
        .collect()
}

#[test]
fn hostile_input_never_panics() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let names = ["stereo48.flac", "stereo48.mp3", "untagged.mp3", "stereo48.m4a", "itunes.m4a", "fragmented.m4a", "stream.aac", "video.mp4"];
    let (mut ok, mut refused) = (0, 0);
    for name in names {
        for (round, b) in damaged(&data(name), 60, &mut state).iter().enumerate() {
            match decode(b) {
                Ok(a) => { ok += 1; assert!(a.frames() > 0 && a.samples.iter().all(|x| x.is_finite()), "{name} {round}"); }
                Err(e) => { refused += 1; assert!(!e.to_string().contains("gave up"), "{name} {round}: {e}"); }
            }
        }
    }
    println!("{ok} read, {refused} refused");
}

/// `probe_file` says about these bytes what `decode_file` says, or refuses them as it does.
/// Returns the length, or None for a file that is refused.
fn probe_agrees(what: &str, bytes: &[u8]) -> Option<usize> {
    let p = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("probe-{}-{what}", std::process::id()));
    std::fs::write(&p, bytes).unwrap();
    let (probe, whole) = (tapehand_media::probe_file(&p), tapehand_media::decode_file(&p));
    std::fs::remove_file(&p).unwrap();
    match (probe, whole) {
        (Ok(i), Ok(d)) => {
            assert_eq!((i.format, i.channels, i.sample_rate, i.frames, &i.notes), (d.format, d.channels, d.sample_rate, d.frames(), &d.notes), "{what}");
            Some(i.frames)
        }
        (Err(_), Err(_)) => None,
        (i, d) => panic!("{what}: probe_file says {:?}, decode_file {:?}", i.map(|i| i.frames), d.map(|d| d.frames())),
    }
}

/// Two seconds of a stereo tone as a WAV file.
fn wav(format: SampleFormat) -> Vec<u8> {
    let samples: Vec<f32> = (0..192_000).map(|i| 0.5 * (i as f32 * 0.05).sin()).collect();
    tapehand_wavio::encode(&WavSpec { channels: 2, sample_rate: 48_000, format }, &samples).unwrap()
}

#[test]
fn probe_file_matches_decode_file() {
    for name in ["stereo48.flac", "stereo48.mp3", "untagged.mp3", "stereo48.m4a", "stream.aac", "video.mp4"] {
        assert!(probe_agrees(name, &data(name)).is_some(), "{name}");
    }
    for format in [SampleFormat::Pcm16, SampleFormat::Pcm24, SampleFormat::F32] {
        assert_eq!(probe_agrees("whole.wav", &wav(format)), Some(96_000));
        assert_eq!(probe_agrees("cut.wav", &wav(format)[..100_000]), None);
    }
}

/// A header states a length, and the file has another one: what is there counts.
#[test]
fn probe_file_doesnt_trust_the_length_in_a_flac_header() {
    let clean = data("stereo48.flac");
    let whole = probe_agrees("whole.flac", &clean).unwrap();
    let cut = probe_agrees("cut.flac", &clean[..clean.len() / 2]).unwrap();
    assert!(cut < whole * 3 / 4, "{cut} of {whole}");
    // The number of samples: the last 36 bits before the checksum in the first block.
    let stated = |n: u64| {
        let mut b = clean.clone();
        b[21] = (b[21] & 0xF0) | (n >> 32) as u8;
        b[22..26].copy_from_slice(&(n as u32).to_be_bytes());
        b
    };
    assert_eq!(stated(whole as u64), clean);
    for n in [0, 1, whole as u64 / 2, whole as u64 * 2, 48_000 * 3600] {
        println!("{n} stated: {:?} of {whole}", probe_agrees("stated.flac", &stated(n)));
    }
}

/// A render refuses a sample that isn't a number, so looking at the file has to as well.
#[test]
fn probe_file_refuses_a_float_wav_with_an_invalid_sample() {
    let mut b = wav(SampleFormat::F32);
    let at = b.len() - 4000;
    b[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(probe_agrees("nan.wav", &b), None);
}

#[test]
fn probe_file_matches_decode_file_on_damaged_files() {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let wavs = [("pcm16.wav", wav(SampleFormat::Pcm16)), ("pcm24.wav", wav(SampleFormat::Pcm24)), ("f32.wav", wav(SampleFormat::F32))];
    let others = ["stereo48.flac", "stereo48.mp3", "stereo48.m4a"].map(|n| (n, data(n)));
    let (mut ok, mut refused) = (0, 0);
    for (name, clean) in wavs.iter().chain(&others) {
        for b in damaged(clean, 40, &mut state) {
            if probe_agrees(name, &b).is_some() { ok += 1 } else { refused += 1 }
        }
    }
    println!("{ok} read, {refused} refused");
    assert!(ok > 20 && refused > 20);
}
