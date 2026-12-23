use super::*;

fn spec(channels: u16, format: SampleFormat) -> WavSpec { WavSpec { channels, sample_rate: SAMPLE_RATE, format } }

/// Deterministic pseudo-random generator (no dependency, same sequence on every platform).
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }
}

/// Every value on the integer grid of `format`, spread over the range including both extremes.
fn grid(format: SampleFormat, n: usize) -> Vec<f32> {
    let (scale, max) = match format {
        SampleFormat::Pcm16 => (32768.0f64, 32767i64),
        SampleFormat::Pcm24 => (8_388_608.0, 8_388_607),
        SampleFormat::F32 => unreachable!(),
    };
    let mut g = Lcg(7);
    let mut v: Vec<f32> = (0..n).map(|_| ((g.next() as i64 % (2 * max + 2)) - (max + 1)) as f64 / scale).map(|x| x as f32).collect();
    v.extend([-1.0, (max as f64 / scale) as f32, 0.0, (1.0 / scale) as f32, (-1.0 / scale) as f32]);
    v
}

#[test]
fn int_round_trip_is_exact() {
    for format in [SampleFormat::Pcm16, SampleFormat::Pcm24] {
        for channels in [1u16, 2] {
            let mut x = grid(format, 2000);
            x.truncate(x.len() / channels as usize * channels as usize);
            let bytes = encode(&spec(channels, format), &x).unwrap();
            let w = decode(&bytes).unwrap();
            assert_eq!(w.spec, spec(channels, format));
            assert_eq!(w.samples, x, "{format:?} x{channels}: decode(encode(x)) == x");
            assert_eq!(encode(&w.spec, &w.samples).unwrap(), bytes, "encode(decode(b)) == b");
        }
    }
}

#[test]
fn float_round_trip_is_bit_exact() {
    let mut g = Lcg(3);
    let x: Vec<f32> = (0..4000).map(|_| (g.next() as f32 / u32::MAX as f32 - 0.25) * 3.0).chain([0.0, -0.0, 1e-38, -1.5]).collect();
    for channels in [1u16, 2] {
        let bytes = encode(&spec(channels, SampleFormat::F32), &x).unwrap();
        let w = decode(&bytes).unwrap();
        assert_eq!(w.samples.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), x.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(w.frames(), x.len() / channels as usize);
    }
}

#[test]
fn quantization_rounds_and_clips() {
    let x = [0.5f32, -0.5, 1.0, -1.0, 2.0, -2.0, 0.4 / 32768.0, 0.6 / 32768.0, -0.6 / 32768.0];
    let w = decode(&encode(&spec(1, SampleFormat::Pcm16), &x).unwrap()).unwrap();
    let q: Vec<i32> = w.samples.iter().map(|v| (v * 32768.0) as i32).collect();
    assert_eq!(q, [16384, -16384, 32767, -32768, 32767, -32768, 0, 1, -1]);
    let w = decode(&encode(&spec(1, SampleFormat::Pcm24), &x).unwrap()).unwrap();
    let q: Vec<i32> = w.samples.iter().map(|v| (*v as f64 * 8_388_608.0) as i32).collect();
    assert_eq!(&q[..6], [4_194_304, -4_194_304, 8_388_607, -8_388_608, 8_388_607, -8_388_608]);
}

#[test]
fn header_layout() {
    let b = encode(&spec(2, SampleFormat::Pcm16), &[0.0; 4]).unwrap();
    assert_eq!(b.len(), 44 + 8);
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 8);
    assert_eq!(&b[36..40], b"data");
    // float: 18-byte fmt (cbSize 0) and a fact chunk with the frame count
    let b = encode(&spec(1, SampleFormat::F32), &[0.25; 5]).unwrap();
    assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 18);
    assert_eq!(u16::from_le_bytes(b[20..22].try_into().unwrap()), 3);
    assert_eq!(&b[38..42], b"fact");
    assert_eq!(u32::from_le_bytes(b[46..50].try_into().unwrap()), 5);
    // mono 24-bit with an odd frame count: odd data size, followed by a pad byte
    let b = encode(&spec(1, SampleFormat::Pcm24), &[0.1; 3]).unwrap();
    assert_eq!(b.len(), 44 + 9 + 1);
    assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 9);
    assert_eq!(decode(&b).unwrap().frames(), 3);
}

#[test]
fn identical_input_gives_identical_bytes() {
    let x: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.01).sin() * 0.7).collect();
    for f in [SampleFormat::Pcm16, SampleFormat::Pcm24, SampleFormat::F32] {
        assert_eq!(encode(&spec(2, f), &x).unwrap(), encode(&spec(2, f), &x).unwrap());
    }
}

/// A hand-built header: `fmt` body bytes, then optional extra chunks, then data.
fn build(fmt: &[u8], before_data: &[(&[u8; 4], &[u8])], data: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF\0\0\0\0WAVE");
    let mut chunk = |id: &[u8], body: &[u8]| {
        b.extend_from_slice(id);
        b.extend_from_slice(&(body.len() as u32).to_le_bytes());
        b.extend_from_slice(body);
        if body.len() % 2 == 1 { b.push(0); }
    };
    chunk(b"fmt ", fmt);
    for (id, body) in before_data { chunk(*id, body); }
    chunk(b"data", data);
    let n = (b.len() - 8) as u32;
    b[4..8].copy_from_slice(&n.to_le_bytes());
    b
}

fn fmt_body(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let align = channels * bits / 8;
    let mut f = Vec::new();
    f.extend_from_slice(&tag.to_le_bytes());
    f.extend_from_slice(&channels.to_le_bytes());
    f.extend_from_slice(&rate.to_le_bytes());
    f.extend_from_slice(&(rate * align as u32).to_le_bytes());
    f.extend_from_slice(&align.to_le_bytes());
    f.extend_from_slice(&bits.to_le_bytes());
    f
}

fn extensible(sub: u16, channels: u16, bits: u16) -> Vec<u8> {
    let mut f = fmt_body(0xFFFE, channels, SAMPLE_RATE, bits);
    f.extend_from_slice(&22u16.to_le_bytes());
    f.extend_from_slice(&bits.to_le_bytes());
    f.extend_from_slice(&3u32.to_le_bytes());
    f.extend_from_slice(&sub.to_le_bytes());
    f.extend_from_slice(&SUBTYPE_SUFFIX);
    f
}

#[test]
fn reads_extensible_and_skips_unknown_chunks() {
    // 24-bit stereo extensible, with LIST and an odd-sized junk chunk before the data
    let data = [0x00, 0x00, 0x80, 0xFF, 0xFF, 0x7F]; // L = -1.0, R = 8388607 / 2^23
    let b = build(&extensible(1, 2, 24), &[(b"LIST", b"INFOabcd"), (b"junk", b"xyz")], &data);
    let w = decode(&b).unwrap();
    assert_eq!(w.spec, spec(2, SampleFormat::Pcm24));
    assert_eq!(w.samples, [-1.0, 8_388_607.0 / 8_388_608.0]);
    // float extensible
    let b = build(&extensible(3, 1, 32), &[], &0.5f32.to_le_bytes());
    assert_eq!(decode(&b).unwrap().samples, [0.5]);
    // unknown subformat
    assert!(matches!(decode(&build(&extensible(2, 1, 16), &[], &[0, 0])), Err(WavError::Unsupported(_))));
    // trailing junk after the data chunk is ignored
    let mut b = build(&fmt_body(1, 1, SAMPLE_RATE, 16), &[], &[0, 0x40]);
    b.extend_from_slice(b"abc");
    assert_eq!(decode(&b).unwrap().samples, [0.5]);
}

#[test]
fn rejects_unsupported_formats_clearly() {
    let rate = |r| decode(&build(&fmt_body(1, 2, r, 16), &[], &[0; 4]));
    assert!(matches!(rate(44_100), Err(WavError::UnsupportedSampleRate(44_100))));
    let msg = rate(96_000).unwrap_err().to_string();
    assert!(msg.contains("96000") && msg.contains("48000"), "{msg}");
    assert!(matches!(decode(&build(&fmt_body(1, 1, SAMPLE_RATE, 8), &[], &[0])), Err(WavError::Unsupported(_))));
    assert!(matches!(decode(&build(&fmt_body(1, 1, SAMPLE_RATE, 32), &[], &[0; 4])), Err(WavError::Unsupported(_))));
    assert!(matches!(decode(&build(&fmt_body(3, 1, SAMPLE_RATE, 64), &[], &[0; 8])), Err(WavError::Unsupported(_))));
    assert!(matches!(decode(&build(&fmt_body(3, 6, SAMPLE_RATE, 32), &[], &[0; 24])), Err(WavError::Unsupported(_))));
    assert!(matches!(decode(&build(&fmt_body(0x55, 1, SAMPLE_RATE, 16), &[], &[0; 2])), Err(WavError::Unsupported(_))));
    // writing is 48 kHz, mono / stereo, whole frames, finite samples only
    assert!(matches!(encode(&WavSpec { sample_rate: 44_100, ..spec(1, SampleFormat::F32) }, &[0.0]), Err(WavError::UnsupportedSampleRate(44_100))));
    assert!(matches!(encode(&spec(3, SampleFormat::F32), &[0.0; 3]), Err(WavError::InvalidInput(_))));
    assert!(matches!(encode(&spec(2, SampleFormat::F32), &[0.0; 3]), Err(WavError::InvalidInput(_))));
    assert!(matches!(encode(&spec(1, SampleFormat::Pcm16), &[f32::NAN]), Err(WavError::InvalidInput(_))));
    assert!(matches!(encode(&spec(1, SampleFormat::F32), &[f32::INFINITY]), Err(WavError::InvalidInput(_))));
}

#[test]
fn rejects_malformed_headers() {
    let ok_fmt = fmt_body(1, 2, SAMPLE_RATE, 16);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("short", b"RIFF".to_vec()),
        ("not RIFF", { let mut b = build(&ok_fmt, &[], &[0; 4]); b[0] = b'X'; b }),
        ("not WAVE", { let mut b = build(&ok_fmt, &[], &[0; 4]); b[8] = b'X'; b }),
        ("no chunks", b"RIFF\x04\0\0\0WAVE".to_vec()),
        ("fmt too short", build(&ok_fmt[..14], &[], &[0; 4])),
        ("zero channels", build(&fmt_body(1, 0, SAMPLE_RATE, 16), &[], &[])),
        ("block align 0", { let mut f = ok_fmt.clone(); f[12] = 0; f[13] = 0; build(&f, &[], &[0; 4]) }),
        ("block align wrong", { let mut f = ok_fmt.clone(); f[12] = 3; build(&f, &[], &[0; 6]) }),
        ("partial frame", build(&ok_fmt, &[], &[0; 6])),
        ("no data", { let mut b = build(&ok_fmt, &[], &[]); b.truncate(b.len() - 8); b }),
        ("no fmt", { let mut b = b"RIFF\0\0\0\0WAVEdata\x04\0\0\0".to_vec(); b.extend([0; 4]); b }),
        ("two fmt", build(&ok_fmt, &[(b"fmt ", &ok_fmt)], &[0; 4])),
        ("two data", build(&ok_fmt, &[(b"data", &[0; 4])], &[0; 4])),
        ("data truncated", { let mut b = build(&ok_fmt, &[], &[0; 400]); b.truncate(b.len() - 1); b }),
        ("data size huge", { let mut b = build(&ok_fmt, &[], &[0; 4]); let n = b.len(); b[n - 8..n - 4].copy_from_slice(&u32::MAX.to_le_bytes()); b }),
        ("chunk size huge before data", { let mut b = build(&ok_fmt, &[(b"LIST", &[0; 2])], &[0; 4]); b[40..44].copy_from_slice(&u32::MAX.to_le_bytes()); b }),
        ("NaN float", build(&fmt_body(3, 1, SAMPLE_RATE, 32), &[], &f32::NAN.to_le_bytes())),
        ("extensible too short", build(&extensible(1, 1, 16)[..30], &[], &[0; 2])),
        ("extensible cbSize small", { let mut f = extensible(1, 1, 16); f[16] = 4; build(&f, &[], &[0; 2]) }),
        ("extensible valid > container", { let mut f = extensible(1, 1, 16); f[18] = 32; build(&f, &[], &[0; 2]) }),
    ];
    for (name, b) in cases {
        match decode(&b) {
            Err(WavError::Malformed(_)) => {}
            other => panic!("{name}: expected Malformed, got {other:?}"),
        }
    }
    // data before fmt
    let mut b = b"RIFF\0\0\0\0WAVEdata\x04\0\0\0\0\0\0\0fmt \x10\0\0\0".to_vec();
    b.extend_from_slice(&ok_fmt);
    assert!(matches!(decode(&b), Err(WavError::Malformed(m)) if m.contains("before")));
}

/// Hostile bytes: every truncation of a valid file, and many random mutations of it, must return
/// (Ok or Err) without panicking; any Ok must be internally consistent.
#[test]
fn never_panics_on_hostile_bytes() {
    let mut g = Lcg(0xC0FFEE);
    let x: Vec<f32> = (0..64).map(|i| ((i * 37 % 64) as f32 - 32.0) / 40.0).collect();
    let mut seeds = Vec::new();
    for f in [SampleFormat::Pcm16, SampleFormat::Pcm24, SampleFormat::F32] {
        for c in [1u16, 2] { seeds.push(encode(&spec(c, f), &x).unwrap()); }
    }
    seeds.push(build(&extensible(1, 2, 24), &[(b"LIST", b"INFO")], &[1; 12]));
    let check = |b: &[u8]| {
        if let Ok(w) = decode(b) {
            assert!(matches!(w.spec.channels, 1 | 2));
            assert_eq!(w.samples.len() % w.spec.channels as usize, 0);
            assert!(w.samples.iter().all(|v| v.is_finite()));
        }
    };
    for s in &seeds {
        for n in 0..=s.len() { check(&s[..n]); }
        for _ in 0..3000 {
            let mut b = s.clone();
            for _ in 0..1 + g.next() % 6 {
                let i = g.next() as usize % b.len();
                match g.next() % 4 {
                    0 => b[i] = g.next() as u8,
                    1 => b[i] ^= 1 << (g.next() % 8),
                    // header-size fields are the interesting targets: hit them with extremes
                    2 => { let v = [0u8, 0xFF, 0x7F, 0x80][g.next() as usize % 4]; b[i] = v; }
                    _ => { b.truncate(i); if b.is_empty() { break; } }
                }
            }
            check(&b);
        }
    }
    for _ in 0..2000 {
        let n = g.next() as usize % 96;
        let mut b: Vec<u8> = (0..n).map(|_| g.next() as u8).collect();
        if n >= 12 && g.next() % 2 == 0 { b[..4].copy_from_slice(b"RIFF"); b[8..12].copy_from_slice(b"WAVE"); }
        check(&b);
    }
}

#[test]
fn file_round_trip_and_io_errors() {
    let dir = std::env::temp_dir().join(format!("tapehand-wavio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("t.wav");
    let x = [0.25f32, -0.5, 0.125, 0.0];
    write_file(&p, &spec(2, SampleFormat::F32), &x).unwrap();
    assert_eq!(read_file(&p).unwrap().samples, x);
    let e = read_file(dir.join("missing.wav")).unwrap_err();
    assert!(e.is_io(), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn channel_split() {
    let w = Wav { spec: spec(2, SampleFormat::F32), samples: vec![1.0, 2.0, 3.0, 4.0] };
    assert_eq!(w.channel(0), [1.0, 3.0]);
    assert_eq!(w.channel(1), [2.0, 4.0]);
    assert!(w.channel(2).is_empty());
    assert_eq!(w.frames(), 2);
}

// ---- resampling (import path) ----

fn tone(freq: f64, rate: u32, frames: usize, amp: f64) -> Vec<f32> {
    (0..frames).map(|i| (amp * (std::f64::consts::TAU * freq * i as f64 / rate as f64).sin()) as f32).collect()
}

/// Least-squares fit of `a sin(wt) + b cos(wt)` (t = j / rate) over `y[range]`.
/// Returns (amplitude, phase in radians, residual RMS).
fn fit_tone(y: &[f32], freq: f64, rate: u32, range: std::ops::Range<usize>) -> (f64, f64, f64) {
    let w = std::f64::consts::TAU * freq / rate as f64;
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for j in range.clone() {
        let (s, c) = (w * j as f64).sin_cos();
        let v = y[j] as f64;
        ss += s * s; cc += c * c; sc += s * c; ys += v * s; yc += v * c;
    }
    let det = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / det;
    let b = (yc * ss - ys * sc) / det;
    let mut r = 0.0;
    for j in range.clone() {
        let (s, c) = (w * j as f64).sin_cos();
        let e = y[j] as f64 - a * s - b * c;
        r += e * e;
    }
    (a.hypot(b), b.atan2(a), (r / range.len() as f64).sqrt())
}

/// Frequency from the first and last rising zero crossings (linearly interpolated) in `y[range]`.
fn zero_crossing_freq(y: &[f32], rate: u32, range: std::ops::Range<usize>) -> f64 {
    let mut crossings = Vec::new();
    for j in range.start + 1..range.end {
        let (p, q) = (y[j - 1] as f64, y[j] as f64);
        if p < 0.0 && q >= 0.0 { crossings.push(j as f64 - 1.0 + p / (p - q)); }
    }
    let (first, last) = (crossings[0], crossings[crossings.len() - 1]);
    (crossings.len() - 1) as f64 * rate as f64 / (last - first)
}

fn db(x: f64) -> f64 { 20.0 * x.log10() }

#[test]
fn resample_44k1_sine_keeps_frequency_level_and_phase() {
    let amp = 10f64.powf(-6.0 / 20.0);
    let x = tone(1000.0, 44_100, 44_100, amp);
    let y = resample(&x, 1, 44_100, SAMPLE_RATE).unwrap();
    assert_eq!(y.len(), 48_000);
    let mid = 4_800..43_200; // steady part, 100 ms away from both edges
    let freq = zero_crossing_freq(&y, SAMPLE_RATE, mid.clone());
    let (a, phase, resid) = fit_tone(&y, 1000.0, SAMPLE_RATE, mid.clone());
    let rms = (y[mid.clone()].iter().map(|&v| v as f64 * v as f64).sum::<f64>() / mid.len() as f64).sqrt();
    let level_err = db(a / amp);
    let rms_err = db(rms / (amp / 2f64.sqrt()));
    // phase > 0 means the output leads; offset in output frames, positive = output late
    let late = -phase / std::f64::consts::TAU / 1000.0 * SAMPLE_RATE as f64;
    eprintln!("44.1k->48k 1 kHz: zero-crossing freq {freq:.9} Hz, fit level error {level_err:+.2e} dB, \
               RMS level error {rms_err:+.2e} dB, residual {:.1} dB re amplitude, time offset {late:+.4} output frames",
              db(resid / amp));
    assert!((freq - 1000.0).abs() < 0.01, "{freq}");
    assert!(level_err.abs() < 0.1 && rms_err.abs() < 0.1, "{level_err} {rms_err}");
    assert!(db(resid / amp) < -90.0, "residual {} dB", db(resid / amp));
    assert!(late.abs() < 0.01, "time offset {late} frames");
}

/// Sub-frame alignment at other rates: a 1 kHz sine comes out with the analytic phase, so the
/// output is neither early nor late (rubato's delay is compensated exactly). The only offset left
/// is rubato's 1/OVERSAMPLING of a source frame early (`to / from / 256` output frames), pinned
/// here so a rubato upgrade that changes its timing is caught.
#[test]
fn resample_sine_phase_is_aligned_at_several_rates() {
    for from in [96_000u32, 22_050, 32_000, 88_200, 8_000, 384_000, 44_101] {
        let x = tone(1000.0, from, from as usize / 5, 0.5);
        let y = resample(&x, 1, from, SAMPLE_RATE).unwrap();
        let mid = 960..y.len() - 960;
        let (a, phase, resid) = fit_tone(&y, 1000.0, SAMPLE_RATE, mid);
        let late = -phase / std::f64::consts::TAU / 1000.0 * SAMPLE_RATE as f64;
        eprintln!("{from} Hz -> 48k: level {:+.6} dB, residual {:.1} dB, time offset {late:+.5} output frames", db(a / 0.5), db(resid / 0.5));
        assert!(db(a / 0.5).abs() < 0.01 && db(resid / 0.5) < -90.0, "{from}");
        let model = -(SAMPLE_RATE as f64 / from as f64) / OVERSAMPLING as f64;
        assert!((late - model).abs() < 0.002, "{from} Hz: time offset {late} frames, expected {model}");
    }
    // `resample` is general: 48 kHz -> 44.1 kHz is aligned the same way
    let y = resample(&tone(1000.0, SAMPLE_RATE, 9_600, 0.5), 1, SAMPLE_RATE, 44_100).unwrap();
    assert_eq!(y.len(), 8_820);
    let (a, phase, _) = fit_tone(&y, 1000.0, 44_100, 882..y.len() - 882);
    let late = -phase / std::f64::consts::TAU / 1000.0 * 44_100.0;
    let model = -(44_100.0 / SAMPLE_RATE as f64) / OVERSAMPLING as f64;
    eprintln!("48k -> 44.1k: level {:+.6} dB, time offset {late:+.5} output frames", db(a / 0.5));
    assert!(db(a / 0.5).abs() < 0.01 && (late - model).abs() < 0.002, "{late}");
}

/// Top of the band for the main case (44.1 kHz -> 48 kHz): the level near the cutoff.
#[test]
fn resample_44k1_band_edge() {
    for (f, max_loss_db) in [(18_000.0, 0.01), (19_000.0, 0.01), (20_000.0, 0.1)] {
        let y = resample(&tone(f, 44_100, 8_820, 0.5), 1, 44_100, SAMPLE_RATE).unwrap();
        let (a, _, _) = fit_tone(&y, f, SAMPLE_RATE, 960..y.len() - 960);
        eprintln!("44.1k -> 48k: {f} Hz level {:+.4} dB", db(a / 0.5));
        assert!(db(a / 0.5).abs() < max_loss_db, "{f} Hz: {} dB", db(a / 0.5));
    }
}

#[test]
fn resample_is_bit_identical_across_runs() {
    let mut g = Lcg(11);
    let x: Vec<f32> = (0..2 * 20_000).map(|_| g.next() as f32 / u32::MAX as f32 - 0.5).collect();
    for from in [44_100, 96_000] {
        let a = resample(&x, 2, from, SAMPLE_RATE).unwrap();
        let b = resample(&x, 2, from, SAMPLE_RATE).unwrap();
        assert_eq!(a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), b.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }
}

/// An impulse at source frame `i` peaks at output frame `i * 48000 / from` (within one frame),
/// including right at the start and near the end (delay trimmed, tail flushed).
#[test]
fn resample_impulse_lands_at_the_right_time() {
    for from in [44_100u32, 96_000, 22_050, 32_000, 384_000, 8_000] {
        let n = (from as usize / 10).max(2_000);
        for i in [0, 1, 2, 1000, n / 2 + 7, n - 3] {
            let mut x = vec![0.0f32; n];
            x[i] = 1.0;
            let y = resample(&x, 1, from, SAMPLE_RATE).unwrap();
            let peak = (0..y.len()).max_by(|&a, &b| y[a].abs().total_cmp(&y[b].abs())).unwrap();
            let want = i as f64 * SAMPLE_RATE as f64 / from as f64;
            assert!((peak as f64 - want).abs() <= 1.0, "{from} Hz, impulse at {i}: peak at {peak}, expected {want:.2}");
        }
    }
}

#[test]
fn resample_length_is_exact() {
    for from in [44_100u32, 96_000, 22_050, 88_200, 32_000, 8_000, 384_000, 44_101] {
        for n in 0..20_000usize {
            let want = ((n as f64 * SAMPLE_RATE as f64 / from as f64) + 0.5).floor() as usize;
            assert_eq!(resampled_len(n, from, SAMPLE_RATE), want, "{from} Hz, {n} frames");
        }
        // around the chunk size, short clips, a non-multiple of 147, and stereo once
        for (n, ch) in [(0usize, 1u16), (1, 1), (2, 1), (3, 2), (7, 1), (147, 1), (1023, 1), (1024, 1), (1025, 1), (9_001, 2)] {
            let x = vec![0.25f32; n * ch as usize];
            let y = resample(&x, ch, from, SAMPLE_RATE).unwrap();
            assert_eq!(y.len(), resampled_len(n, from, SAMPLE_RATE) * ch as usize, "{from} Hz, {n} frames x{ch}");
        }
    }
    // halves round up: 1 frame at 96 kHz is half a frame at 48 kHz
    assert_eq!(resampled_len(1, 96_000, 48_000), 1);
    assert_eq!(resampled_len(3, 96_000, 48_000), 2);
}

#[test]
fn resample_passthrough_and_channel_independence() {
    let x: Vec<f32> = [0.1f32, -0.0, 1.5, f32::MIN_POSITIVE, -1.0, 0.333].repeat(50);
    let y = resample(&x, 2, SAMPLE_RATE, SAMPLE_RATE).unwrap();
    assert_eq!(y.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), x.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    // stereo: L sine, R silence; R stays exactly zero, L equals the mono result bit for bit
    let l = tone(1000.0, 44_100, 10_000, 0.5);
    let st: Vec<f32> = l.iter().flat_map(|&v| [v, 0.0]).collect();
    let y = resample(&st, 2, 44_100, SAMPLE_RATE).unwrap();
    let mono = resample(&l, 1, 44_100, SAMPLE_RATE).unwrap();
    assert!(y.iter().skip(1).step_by(2).all(|&v| v == 0.0));
    let yl: Vec<f32> = y.iter().step_by(2).copied().collect();
    assert_eq!(yl.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), mono.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    assert!(yl.iter().any(|&v| v.abs() > 0.4));
}

/// Downsampling: a tone above the output Nyquist is removed (not aliased), a tone well inside
/// the passband keeps its level.
#[test]
fn resample_down_filters_out_of_band_tones() {
    for (from, f_out, f_in) in [(96_000u32, 30_000.0, 10_000.0), (88_200, 26_000.0, 18_000.0), (384_000, 100_000.0, 15_000.0)] {
        let n = from as usize / 5;
        let y = resample(&tone(f_out, from, n, 0.5), 1, from, SAMPLE_RATE).unwrap();
        let mid = y.len() / 4..3 * y.len() / 4;
        let peak = y[mid.clone()].iter().fold(0.0f64, |m, &v| m.max(v.abs() as f64));
        let y2 = resample(&tone(f_in, from, n, 0.5), 1, from, SAMPLE_RATE).unwrap();
        let (a, _, _) = fit_tone(&y2, f_in, SAMPLE_RATE, mid.clone());
        eprintln!("{from} Hz -> 48k: {f_out} Hz tone peak {:.1} dB re input; {f_in} Hz level error {:+.5} dB", db(peak / 0.5), db(a / 0.5));
        assert!(db(peak / 0.5) < -100.0, "{from}: {f_out} Hz leaks at {} dB", db(peak / 0.5));
        assert!(db(a / 0.5).abs() < 0.01, "{from}: {f_in} Hz level {}", db(a / 0.5));
    }
}

/// Finite input near the f32 limit can ring past it: an error, never non-finite output.
#[test]
fn resample_never_returns_non_finite_samples() {
    let x: Vec<f32> = (0..2_000).map(|i| if i % 2 == 0 { 3.0e38 } else { -3.0e38 }).collect();
    let b = wav_at_rate(1, SampleFormat::F32, &x, 44_100);
    match decode_resampled(&b) {
        Ok(imp) => assert!(imp.wav.samples.iter().all(|v| v.is_finite())),
        Err(e) => assert!(matches!(e, WavError::InvalidInput(_)), "{e}"),
    }
    let x = [f32::MAX, -f32::MAX, f32::MAX, -f32::MAX, f32::MAX];
    match resample(&x, 1, 44_100, SAMPLE_RATE) {
        Ok(y) => assert!(y.iter().all(|v| v.is_finite())),
        Err(e) => assert!(matches!(e, WavError::InvalidInput(_)), "{e}"),
    }
    assert_eq!(resampled_len(100, 0, SAMPLE_RATE), 0);
}

/// The any-rate decoder is as robust as `decode`: truncations and mutations of valid files at
/// several rates never panic, and any Ok is consistent and in range.
#[test]
fn decode_any_rate_never_panics_on_hostile_bytes() {
    let mut g = Lcg(0xBEEF);
    let x: Vec<f32> = (0..64).map(|i| ((i * 37 % 64) as f32 - 32.0) / 40.0).collect();
    let mut seeds = Vec::new();
    for (f, rate) in [(SampleFormat::Pcm16, 44_100u32), (SampleFormat::Pcm24, 96_000), (SampleFormat::F32, 8_000)] {
        for c in [1u16, 2] { seeds.push(wav_at_rate(c, f, &x, rate)); }
    }
    let check = |b: &[u8]| {
        if let Ok(w) = decode_any_rate(b) {
            assert!(matches!(w.spec.channels, 1 | 2));
            assert!((MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&w.spec.sample_rate));
            assert_eq!(w.samples.len() % w.spec.channels as usize, 0);
            assert!(w.samples.iter().all(|v| v.is_finite()));
        }
    };
    for s in &seeds {
        for n in 0..=s.len() { check(&s[..n]); }
        for _ in 0..2000 {
            let mut b = s.clone();
            for _ in 0..1 + g.next() % 6 {
                let i = g.next() as usize % b.len();
                match g.next() % 3 {
                    0 => b[i] = g.next() as u8,
                    1 => b[i] ^= 1 << (g.next() % 8),
                    _ => { let v = [0u8, 0xFF, 0x7F, 0x80][g.next() as usize % 4]; b[i] = v; }
                }
            }
            check(&b);
        }
    }
}

#[test]
fn resample_rejects_bad_arguments() {
    for r in [0u32, 1000, 7_999, 384_001, 1_000_000] {
        assert!(matches!(resample(&[0.0], 1, r, SAMPLE_RATE), Err(WavError::UnsupportedSampleRate(x)) if x == r));
        assert!(matches!(resample(&[0.0], 1, 44_100, r), Err(WavError::UnsupportedSampleRate(x)) if x == r));
    }
    assert!(matches!(resample(&[0.0; 3], 3, 44_100, SAMPLE_RATE), Err(WavError::InvalidInput(_))));
    assert!(matches!(resample(&[0.0; 3], 0, 44_100, SAMPLE_RATE), Err(WavError::InvalidInput(_))));
    assert!(matches!(resample(&[0.0; 3], 2, 44_100, SAMPLE_RATE), Err(WavError::InvalidInput(_))));
    assert!(matches!(resample(&[0.0, f32::NAN], 1, 44_100, SAMPLE_RATE), Err(WavError::InvalidInput(_))));
    assert!(resample(&[], 2, 44_100, SAMPLE_RATE).unwrap().is_empty());
}

/// A WAV written by `encode` with its rate fields patched (bytes 24..28 rate, 28..32 byte rate).
fn wav_at_rate(channels: u16, format: SampleFormat, samples: &[f32], rate: u32) -> Vec<u8> {
    let mut b = encode(&spec(channels, format), samples).unwrap();
    b[24..28].copy_from_slice(&rate.to_le_bytes());
    b[28..32].copy_from_slice(&rate.wrapping_mul(channels as u32 * format.bytes() as u32).to_le_bytes());
    b
}

#[test]
fn decode_any_rate_accepts_the_import_range_only() {
    let x = tone(440.0, 44_100, 2_000, 0.5);
    for rate in [44_100u32, 96_000, MIN_SOURCE_RATE, MAX_SOURCE_RATE, SAMPLE_RATE] {
        let b = wav_at_rate(1, SampleFormat::F32, &x, rate);
        let w = decode_any_rate(&b).unwrap();
        assert_eq!(w.spec.sample_rate, rate);
        assert_eq!(w.samples, x);
        if rate != SAMPLE_RATE { assert!(matches!(decode(&b), Err(WavError::UnsupportedSampleRate(r)) if r == rate)); }
    }
    for rate in [0u32, 1000, 7_999, 384_001, 1_000_000] {
        let b = wav_at_rate(2, SampleFormat::Pcm16, &[0.0; 4], rate);
        assert!(matches!(decode_any_rate(&b), Err(WavError::UnsupportedSampleRate(r)) if r == rate), "{rate}");
        assert!(matches!(decode_resampled(&b), Err(WavError::UnsupportedSampleRate(r)) if r == rate), "{rate}");
    }
    let msg = WavError::UnsupportedSampleRate(1000).to_string();
    assert!(msg.contains("1000") && msg.contains("48000") && msg.contains("8000") && msg.contains("384000"), "{msg}");
    eprintln!("{msg}");
}

#[test]
fn import_path_resamples_files_to_48k() {
    let dir = std::env::temp_dir().join(format!("tapehand-wavio-rs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 44.1 kHz stereo PCM24
    let l = tone(1000.0, 44_100, 4_410, 0.5);
    let st: Vec<f32> = l.iter().flat_map(|&v| [v, -v]).collect();
    let p = dir.join("a44.wav");
    std::fs::write(&p, wav_at_rate(2, SampleFormat::Pcm24, &st, 44_100)).unwrap();
    assert!(matches!(read_file(&p), Err(WavError::UnsupportedSampleRate(44_100))));
    assert_eq!(read_file_any_rate(&p).unwrap().spec.sample_rate, 44_100);
    let imp = read_file_resampled(&p).unwrap();
    assert_eq!(imp.source_rate, 44_100);
    assert_eq!(imp.wav.spec, WavSpec { channels: 2, sample_rate: SAMPLE_RATE, format: SampleFormat::Pcm24 });
    assert_eq!(imp.wav.frames(), 4_800);
    let src = read_file_any_rate(&p).unwrap();
    assert_eq!(imp.wav.samples, resample(&src.samples, 2, 44_100, SAMPLE_RATE).unwrap());
    // 48 kHz passes through unchanged
    let p48 = dir.join("a48.wav");
    write_file(&p48, &spec(2, SampleFormat::Pcm16), &st).unwrap();
    let imp = read_file_resampled(&p48).unwrap();
    assert_eq!(imp.source_rate, SAMPLE_RATE);
    assert_eq!(imp.wav, read_file(&p48).unwrap());
    assert!(read_file_resampled(dir.join("missing.wav")).unwrap_err().is_io());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fast_quantize_and_streaming_planar_encode_match_reference_bit_for_bit() {
    // Exhaustive halfway and boundary checks for quant_pcm16 and quant_pcm24 vs f32/f64::round().
    let ref16 = |x: f32| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
    let ref24 = |x: f32| (f64::from(x) * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
    let mut probe = vec![-2.0f32, -1.0001, -1.0, -0.0, 0.0, 1.0, 1.0001, 2.0, f32::MIN_POSITIVE, -f32::MIN_POSITIVE];
    for k in -40..=40 {
        for base in [0.0f32, 0.5 / 32768.0, -0.5 / 32768.0, 0.5 / 8_388_608.0, -0.5 / 8_388_608.0, 32767.0 / 32768.0, -32768.0 / 32768.0, 8_388_607.0 / 8_388_608.0] {
            let bits = (base.to_bits() as i64 + k) as u32;
            let v = f32::from_bits(bits);
            if v.is_finite() { probe.push(v); }
        }
    }
    let mut g = Lcg(0xCAFE);
    for _ in 0..50_000 {
        let v = (g.next() as f32 / u32::MAX as f32) * 2.2 - 1.1;
        probe.push(v);
    }
    for &x in &probe {
        assert_eq!(quant_pcm16(x), ref16(x), "pcm16 x={x:?} ({:#010x})", x.to_bits());
        assert_eq!(quant_pcm24(x), ref24(x), "pcm24 x={x:?} ({:#010x})", x.to_bits());
    }

    // quantize_planar_in_place + write_planar must match encode -> decode bit-for-bit.
    let n = 4096;
    let l: Vec<f32> = (0..n).map(|i| ((i as f64) * 0.123).sin() as f32 * 1.05).collect();
    let r: Vec<f32> = (0..n).map(|i| ((i as f64) * 0.271).cos() as f32 * 1.05).collect();
    let interleaved: Vec<f32> = l.iter().zip(&r).flat_map(|(&a, &b)| [a, b]).collect();
    for fmt in [SampleFormat::F32, SampleFormat::Pcm24, SampleFormat::Pcm16] {
        let sp = spec(2, fmt);
        let want_bytes = encode(&sp, &interleaved).unwrap();
        let want_dec = decode(&want_bytes).unwrap();
        let (mut ql, mut qr) = (l.clone(), r.clone());
        quantize_planar_in_place(fmt, &mut ql, &mut qr).unwrap();
        assert_eq!(ql, want_dec.channel(0), "quantized L {fmt:?}");
        assert_eq!(qr, want_dec.channel(1), "quantized R {fmt:?}");
        let mut streamed = Vec::new();
        write_planar(&mut streamed, &sp, &ql, &qr).unwrap();
        assert_eq!(streamed, want_bytes, "streamed WAV bytes {fmt:?}");
    }
}

#[test]
fn resample_to_planar_matches_resample_bit_for_bit() {
    for (ch, from) in [(1u16, 48_000u32), (2, 48_000), (1, 44_100), (2, 44_100), (2, 96_000)] {
        let frames = if ch == 2 && from == 44_100 { 70_000 } else { 4_410 }; // exercises both parallel and single-thread paths
        let x: Vec<f32> = (0..frames * ch as usize).map(|i| ((i as f64) * 0.037).sin() as f32 * 0.7).collect();
        let want = resample(&x, ch, from, SAMPLE_RATE).unwrap();
        let got = resample_to_planar(x, ch, from, SAMPLE_RATE).unwrap();
        assert_eq!(got.len(), ch as usize);
        for c in 0..ch as usize {
            let want_c: Vec<f32> = want.iter().skip(c).step_by(ch as usize).copied().collect();
            assert_eq!(got[c].len(), want_c.len());
            for (i, (a, b)) in got[c].iter().zip(&want_c).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "ch={ch} from={from} c={c} i={i}");
            }
        }
    }
}

#[test]
fn probe_file_matches_read_file_any_rate() {
    let dir = std::env::temp_dir().join(format!("tapehand-wavio-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, ch, fmt, rate) in [
        ("m16.wav", 1u16, SampleFormat::Pcm16, 44_100u32),
        ("s24.wav", 2, SampleFormat::Pcm24, 48_000),
        ("sf32.wav", 2, SampleFormat::F32, 96_000),
    ] {
        let samples = vec![0.25f32; 1234 * ch as usize];
        let p = dir.join(name);
        std::fs::write(&p, wav_at_rate(ch, fmt, &samples, rate)).unwrap();
        let h = probe_file(&p).unwrap();
        let w = read_file_any_rate(&p).unwrap();
        assert_eq!((h.spec, h.frames), (w.spec, w.frames()), "{name}");
    }
    // Truncated data chunk is still rejected by probe_file.
    let bad = dir.join("trunc.wav");
    let mut bytes = wav_at_rate(2, SampleFormat::Pcm16, &[0.0; 200], 48_000);
    bytes.truncate(bytes.len() - 10);
    std::fs::write(&bad, bytes).unwrap();
    assert!(probe_file(&bad).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
