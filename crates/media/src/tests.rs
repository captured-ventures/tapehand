use super::*;
use crate::mp4::{Edit, Timing};

fn refused(b: &[u8]) -> String {
    match decode(b) {
        Err(e) => e.to_string(),
        Ok(a) => panic!("read as {}", a.format),
    }
}

#[test]
fn wav_goes_to_the_wav_reader() {
    let spec = tapehand_wavio::WavSpec { channels: 2, sample_rate: 48_000, format: tapehand_wavio::SampleFormat::Pcm24 };
    let x: Vec<f32> = (0..200).map(|i| (i as f32 - 100.0) / 128.0).collect();
    let mut b = tapehand_wavio::encode(&spec, &x).unwrap();
    let a = decode(&b).unwrap();
    assert_eq!((a.format, a.channels, a.sample_rate, a.frames()), ("pcm24", 2, 48_000, 100));
    assert_eq!(a.samples, x);
    // bytes that look like an ID3v1 tag are audio here
    let k = b.len() - 128;
    b[k..k + 3].copy_from_slice(b"TAG");
    assert_eq!(decode(&b).unwrap().frames(), 100);
    b.truncate(100);
    assert!(refused(&b).starts_with("malformed WAV: "));
}

#[test]
fn unknown_content_is_named() {
    for (b, needle) in [
        (&b"OggS\0\0\0\0"[..], "Ogg"), (b"\x1A\x45\xDF\xA3\x01", "WebM"), (b"FORM\0\0\0\0AIFF", "AIFF"), (b"RF64\0\0\0\0WAVE", "RF64"),
        (b"\xFF\xFD\x90\x00\0\0\0\0", "layer II"), (b"this is not audio", "not an audio file"), (b"", "empty"), (b"\0\0\0\0\0\0\0\0\0", "empty"),
        (b"\xFF\xFEh\0e\0l\0l\0o\0", "not an audio file"), (b"\xFF\xD8\xFF\xE0\0\x10JFIF", "not an audio file"),
    ] {
        let m = refused(b);
        assert!(m.contains(needle), "{b:?}: {m}");
    }
}

#[test]
fn tags_are_skipped() {
    let mut b = b"ID3\x04\0\0\0\0\x01\x02".to_vec(); // 130 bytes of tag, with a false sync in it
    b.extend([0xFF, 0xFB, 0x90, 0x00].iter().cycle().take(130));
    b.extend(b"fLaC and so on");
    assert_eq!(without_tags(&b), b"fLaC and so on");
    b.extend(b"TAG");
    b.extend([b' '; 125]);
    assert_eq!(without_tags(&b), b"fLaC and so on");
    assert_eq!(without_tags(b"ID3\x04\0\0\x7F\x7F\x7F\x7F"), b"");
    let mp4 = b"\0\0\0\x18ftypM4A ";
    assert_eq!(without_tags(mp4), mp4);
}

#[test]
fn aac_configurations() {
    use crate::aac::check_config;
    check_config(&[0x11, 0x90]).unwrap(); // LC, 48 kHz, stereo
    check_config(&[0x12, 0x08]).unwrap(); // LC, 44.1 kHz, mono
    check_config(&[0x11, 0x90, 0x56, 0xE5, 0x00]).unwrap(); // says there is no SBR
    for (c, needle) in [
        (&[0x13, 0x10, 0x56, 0xE5, 0x98][..], "HE-AAC"), // LC at 24 kHz with SBR on top
        (&[0x2B, 0x11, 0x88, 0x00], "HE-AAC"),           // object type 5
        (&[0xEB, 0x09, 0x88, 0x00], "HE-AAC"),           // object type 29 (v2)
        (&[0x11, 0xB0], "6 channels"), (&[0x11, 0x80], "channel layout"), (&[0x0A, 0x10], "object type 1"), (&[0x11, 0x94], "960"), (&[], "object type 0"),
    ] {
        let m = check_config(c).unwrap_err().to_string();
        assert!(m.contains(needle), "{c:02X?}: {m}");
    }
}

#[test]
fn sbr_data_at_the_end_of_a_frame() {
    use crate::aac::has_sbr;
    // bits as text: audio, elements, end marker; zeros up to the byte
    let frame = |s: &str| -> Vec<u8> {
        let s: String = s.chars().filter(|c| *c != ' ').collect();
        s.as_bytes().chunks(8).map(|c| c.iter().enumerate().fold(0, |v, (i, b)| v | (b - b'0') << (7 - i))).collect()
    };
    let sbr = "110 0010 1101 0000 01010101";
    assert!(has_sbr(&frame(&format!("0010000101 {sbr} 111"))));
    assert!(has_sbr(&frame(&format!("0010000101 {sbr} 110 0001 00000000 110 0000 111"))), "padding after it");
    assert!(!has_sbr(&frame("0010000101 110 0010 0000 0000 01010101 111")), "only padding");
    assert!(!has_sbr(&frame(&format!("0010000101 {sbr} 0 111"))), "something else after it");
    assert!(!has_sbr(&[]) && !has_sbr(&[0, 0]) && !has_sbr(&[0xE0]) && !has_sbr(&[1]));
}

/// 1000 frames, mono, each its own number, at 1000 Hz with a movie clock of 100 Hz.
fn laid_out(edits: &[(Option<u64>, u64)], itunes: Option<(u64, u64)>, origin: u64) -> (Vec<f32>, usize) {
    let edits = edits.iter().map(|(media_time, duration)| Edit { media_time: *media_time, duration: *duration, normal_rate: true }).collect();
    let mut x: Vec<f32> = (1..=1000).map(|i| i as f32).collect();
    let lead = Timing { movie_scale: 100, media_scale: 1000, edits, itunes }.apply(&mut x, 1, 1000, origin).unwrap();
    (x, lead)
}

#[test]
fn edit_lists() {
    let run = |a: usize, b: usize| (a + 1..=b).map(|i| i as f32).collect::<Vec<f32>>();
    assert_eq!(laid_out(&[], None, 0), (run(0, 1000), 0));
    assert_eq!(laid_out(&[(Some(100), 90)], None, 0), (run(100, 1000), 100), "skips the delay");
    assert_eq!(laid_out(&[(Some(103), 90)], None, 0), (run(103, 1000), 103), "an end within a movie tick is the end");
    assert_eq!(laid_out(&[(Some(103), 89)], None, 0), (run(103, 1000), 103));
    assert_eq!(laid_out(&[(Some(100), 0)], None, 0), (run(100, 1000), 100), "0: all of it");
    assert_eq!(laid_out(&[(Some(100), 50)], None, 0), (run(100, 600), 100), "a trimmed end");
    let (x, lead) = laid_out(&[(None, 5), (Some(100), 50)], None, 0);
    assert_eq!((&x[..50], &x[50..], lead), (&[0.0; 50][..], &run(100, 600)[..], 50), "a late start");
    assert_eq!(laid_out(&[(Some(100), 10), (Some(500), 10)], None, 0), ([run(100, 200), run(500, 600)].concat(), 100), "two parts");
    assert_eq!(laid_out(&[(Some(5100), 0)], None, 5000), (run(100, 1000), 100), "media that starts at 5000");
    assert_eq!(laid_out(&[], Some((100, 700)), 0), (run(100, 800), 100), "iTunes");
    assert_eq!(laid_out(&[(Some(0), 100)], Some((100, 700)), 0), (run(100, 800), 100), "iTunes over an edit list that says nothing");
    assert_eq!(laid_out(&[(Some(50), 0)], Some((100, 700)), 0), (run(50, 1000), 50), "the edit list first");
    // numbers out of range
    assert_eq!(laid_out(&[(Some(5000), 10)], None, 0).0, run(0, 0));
    assert_eq!(laid_out(&[], Some((5000, u64::MAX)), 0).0, run(0, 0));
    let mut x = vec![0.0; 10];
    let t = Timing { movie_scale: 1, media_scale: 1000, edits: vec![Edit { media_time: None, duration: u64::MAX, normal_rate: true }], itunes: None };
    assert!(t.apply(&mut x, 1, 1000, 0).is_err());
}

#[test]
fn a_broken_timestamp_cant_ask_for_hours_of_silence() {
    let mut t = Timeline { samples: vec![0.5; 100], channels: 2, rate: 1000, gaps: Vec::new() };
    t.silence(600_000 - 10).unwrap();
    t.silence(10).unwrap();
    assert_eq!((t.frames(), &t.gaps[..]), (600_050, &[(50, 599_990), (600_040, 10)][..]));
    assert!(t.silence(1).is_err() && t.silence(u64::MAX / 2).is_err());
}

#[test]
fn decode_file_matches_decode_on_test_data() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        if !path.is_file() { continue; }
        let bytes = std::fs::read(&path).unwrap();
        let from_mem = decode(&bytes);
        let from_file = decode_file(&path);
        match (from_mem, from_file) {
            (Ok(a), Ok(b)) => {
                assert_eq!((a.format, a.channels, a.sample_rate, a.notes), (b.format, b.channels, b.sample_rate, b.notes), "{}", path.display());
                assert_eq!(a.samples.len(), b.samples.len(), "{}", path.display());
                for (i, (x, y)) in a.samples.iter().zip(&b.samples).enumerate() {
                    assert_eq!(x.to_bits(), y.to_bits(), "{} sample {i}", path.display());
                }
            }
            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{}", path.display()),
            (a, b) => panic!("{}: mem={:?} vs file={:?}", path.display(), a.is_ok(), b.is_ok()),
        }
    }
}
