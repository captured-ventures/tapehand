//! EBU R128 compliance of [LoudnessMeter]: EBU Tech 3341 v4 Table 1 minimum-requirements cases
//! (synthesised from the case definitions in the 2023 PDF), EBU Tech 3342 LRA cases 1-4, a
//! cross-check against the ebur128 crate (dev-dependency only), and an #[ignore]d run over the
//! official EBU test set (set TAPEHAND_EBU_TESTSET to the folder with the .wav files).
mod loudness_common;

use loudness_common::*;
use tapehand_engine::loudness::{LoudnessMeter, LOUDNESS_METERS, LUFS_NONE};
use tapehand_engine::params::MeterBank;

fn meter_mono(x: &[f32]) -> LoudnessMeter {
    let mut m = LoudnessMeter::new(None);
    for c in x.chunks(BLOCK) { m.process(c, c); }
    m.refresh();
    m
}

fn near(got: f32, want: f64, tol: f64, what: &str) {
    eprintln!("{what}: {got:.3} (want {want:.3}, err {:+.3})", got as f64 - want);
    assert!(((got as f64) - want).abs() <= tol, "{what}: got {got:.3}, want {want:.3} +-{tol}");
}

fn tp_near(got: f32, want: f64, what: &str) {
    let d = got as f64 - want;
    eprintln!("{what}: true peak {got:.3} dBTP (err {d:+.3})");
    assert!((-0.4..=0.2).contains(&d), "{what}: true peak {got:.3} dBTP, want {want:.1} +0.2/-0.4");
}

#[test]
fn loudness_r128_case1_2_steady_tone() {
    for (lvl, case) in [(-23.0, 1), (-33.0, 2)] {
        let x = tone_segments(1000.0, &[(lvl, 20.0)]);
        let m = meter_mono(&x);
        near(m.momentary(), lvl, 0.1, &format!("case {case} M"));
        near(m.short_term(), lvl, 0.1, &format!("case {case} S"));
        near(m.integrated(), lvl, 0.1, &format!("case {case} I"));
    }
}

#[test]
fn loudness_r128_case3_4_5_gating() {
    let c3 = tone_segments(1000.0, &[(-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0)]);
    near(meter_mono(&c3).integrated(), -23.0, 0.1, "case 3 I");
    let c4 = tone_segments(1000.0, &[(-72.0, 10.0), (-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0), (-72.0, 10.0)]);
    near(meter_mono(&c4).integrated(), -23.0, 0.1, "case 4 I");
    let c5 = tone_segments(1000.0, &[(-26.0, 20.0), (-20.0, 20.1), (-26.0, 20.0)]);
    near(meter_mono(&c5).integrated(), -23.0, 0.1, "case 5 I");
}

#[test]
fn loudness_r128_case9_short_term_constant() {
    let mut segs = Vec::new();
    for _ in 0..5 { segs.push((-20.0, 1.34)); segs.push((-30.0, 1.66)); }
    let x = tone_segments(1000.0, &segs);
    let mut m = LoudnessMeter::new(None);
    let mut checked = 0;
    for (k, c) in x.chunks(4800).enumerate() {
        m.process(c, c);
        let t = (k + 1) as f64 * 0.1;
        if t >= 3.0 - 1e-9 {
            near(m.short_term(), -23.0, 0.1, &format!("case 9 S at {t:.1}s"));
            checked += 1;
        }
    }
    assert!(checked >= 120);
}

#[test]
fn loudness_r128_case11_live_max_short_term() {
    let mut m = LoudnessMeter::new(None);
    for i in 0..20 {
        let lvl = -38.0 + i as f64;
        let x = tone_segments(1000.0, &[(-300.0, i as f64 * 0.15), (lvl, 3.0), (-300.0, 3.0 - i as f64 * 0.15)]);
        for c in x.chunks(BLOCK) { m.process(c, c); }
        near(m.short_term_max(), lvl, 0.1, &format!("case 11 segment {i} max S"));
    }
}

#[test]
fn loudness_r128_case12_momentary_constant() {
    let mut segs = Vec::new();
    for _ in 0..25 { segs.push((-20.0, 0.18)); segs.push((-30.0, 0.22)); }
    let x = tone_segments(1000.0, &segs);
    let mut m = LoudnessMeter::new(None);
    let mut checked = 0;
    for (k, c) in x.chunks(4800).enumerate() {
        m.process(c, c);
        let t = (k + 1) as f64 * 0.1;
        if t >= 1.0 - 1e-9 {
            near(m.momentary(), -23.0, 0.1, &format!("case 12 M at {t:.1}s"));
            checked += 1;
        }
    }
    assert!(checked >= 90);
}

#[test]
fn loudness_r128_case14_live_max_momentary() {
    let mut m = LoudnessMeter::new(None);
    for i in 0..20 {
        let lvl = -38.0 + i as f64;
        let x = tone_segments(1000.0, &[(-300.0, i as f64 * 0.02), (lvl, 0.4), (-300.0, 0.4 - i as f64 * 0.02)]);
        for c in x.chunks(BLOCK) { m.process(c, c); }
        near(m.momentary_max(), lvl, 0.1, &format!("case 14 segment {i} max M"));
    }
}

#[test]
fn loudness_r128_case15_19_true_peak() {
    let cases = [(15, 4.0, 0.50, 0.0, -6.0), (16, 4.0, 0.50, 45.0, -6.0), (17, 6.0, 0.50, 60.0, -6.0), (18, 8.0, 0.50, 67.5, -6.0), (19, 4.0, 1.41, 45.0, 3.0)];
    for (case, div, amp, ph, want) in cases {
        let mut x = sine(FS / div, amp, ph, 48_000);
        taper(&mut x, 10.0);
        let m = meter_mono(&x);
        tp_near(m.true_peak_max_dbtp(), want, &format!("case {case}"));
    }
}

#[test]
fn loudness_r128_tech3342_lra_cases_1_to_4() {
    let cases: [(&[f64], f64); 4] = [
        (&[-20.0, -30.0], 10.0),
        (&[-20.0, -15.0], 5.0),
        (&[-40.0, -20.0], 20.0),
        (&[-50.0, -35.0, -20.0, -35.0, -50.0], 15.0),
    ];
    for (i, (levels, want)) in cases.iter().enumerate() {
        let segs: Vec<(f64, f64)> = levels.iter().map(|&l| (l, 20.0)).collect();
        let x = tone_segments(1000.0, &segs);
        let m = meter_mono(&x);
        // Tech 3342 tolerance is +-1 LU; we hold ourselves to 0.1.
        near(m.loudness_range(), *want, 0.1, &format!("Tech 3342 case {}", i + 1));
    }
}

#[test]
fn loudness_r128_meter_bank_and_reset_running() {
    let bank = MeterBank::new(&LOUDNESS_METERS);
    let mut m = LoudnessMeter::new(Some(bank.clone()));
    for (i, name) in LOUDNESS_METERS.iter().enumerate().take(5) { assert_eq!(bank.load(i), LUFS_NONE, "slot {name} starts at the sentinel"); }
    let x = tone_segments(1000.0, &[(-23.0, 12.0)]);
    for c in x.chunks(BLOCK) { m.process(c, c); }
    near(bank.load(0), -23.0, 0.1, "lufs:m");
    near(bank.load(1), -23.0, 0.1, "lufs:s");
    near(bank.load(2), -23.0, 0.1, "lufs:i");
    near(bank.load(3), 0.0, 0.1, "lu:lra");
    near(bank.load(4), -23.0, 0.1, "tp:max (1 kHz sine at -23 dBFS)");
    assert_eq!(bank.load(7), 1.0, "LRA still settling (< 60 s)");
    assert_eq!(bank.load(8), 1.0, "running");

    // stand-by: integrated frozen while a much louder tone plays
    m.control().set_running(false);
    let loud = tone_segments(1000.0, &[(-10.0, 5.0)]);
    for c in loud.chunks(BLOCK) { m.process(c, c); }
    m.refresh();
    near(m.integrated(), -23.0, 0.1, "I frozen in stand-by");
    near(m.momentary(), -10.0, 0.1, "M stays live in stand-by");
    assert_eq!(bank.load(8), 0.0);
    // continue: integration resumes
    m.control().set_running(true);
    for c in x.chunks(BLOCK) { m.process(c, c); }
    m.refresh();
    near(m.integrated(), -23.0, 0.1, "I after resume");
    // reset (UI side) clears I, maxima, true peak
    m.control().request_reset();
    m.process(&[0.0; BLOCK], &[0.0; BLOCK]);
    assert_eq!(m.integrated(), LUFS_NONE);
    assert_eq!(m.momentary_max(), LUFS_NONE);
    assert_eq!(m.true_peak_max_dbtp(), LUFS_NONE);
    assert_eq!(bank.load(2), LUFS_NONE);
    assert_eq!(m.gating_blocks(), 0);
    // NaN input doesn't latch
    let mut bad = vec![0.1f32; BLOCK];
    bad[7] = f32::NAN;
    bad[9] = f32::INFINITY;
    m.process(&bad, &bad);
    for c in x.chunks(BLOCK) { m.process(c, c); }
    near(m.momentary(), -23.0, 0.1, "M after NaN");
}

/// Speech-like test signal: a 120..300 Hz "pitch" harmonic series through a moving formant
/// tilt, syllable envelope at ~4 Hz, and pauses; plus a little noise.
fn speech_like(secs: f64, seed: u64) -> (Vec<f32>, Vec<f32>) {
    let n = (secs * FS) as usize;
    let mut rng = Lcg(seed);
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    let mut ph = [0.0f64; 12];
    let mut lp = 0.0f64;
    for i in 0..n {
        let t = i as f64 / FS;
        let f0 = 140.0 + 40.0 * (2.0 * std::f64::consts::PI * 0.3 * t).sin() + 20.0 * (2.0 * std::f64::consts::PI * 2.1 * t).sin();
        let syl = (2.0 * std::f64::consts::PI * 4.0 * t).sin().max(0.0).powf(0.7);
        let phrase = if (t % 4.0) < 3.0 { 1.0 } else { 0.02 };
        let mut v = 0.0;
        for (k, p) in ph.iter_mut().enumerate() {
            *p += 2.0 * std::f64::consts::PI * f0 * (k + 1) as f64 / FS;
            v += p.sin() / (k + 1) as f64;
        }
        let noise = rng.next_f64();
        lp += (noise - lp) * 0.3;
        let s = 0.2 * syl * phrase * (v + 0.3 * lp);
        l.push(s as f32);
        r.push((s * 0.8 + 0.01 * rng.next_f64()) as f32);
    }
    (l, r)
}

fn cross_check(l: &[f32], r: &[f32], what: &str) {
    use ebur128::{EbuR128, Mode};
    let mut e = EbuR128::new(2, 48_000, Mode::I | Mode::M | Mode::S | Mode::LRA).unwrap();
    let mut m = LoudnessMeter::new(None);
    let mut inter = vec![0.0f32; 2 * 4800];
    for (k, (cl, cr)) in l.chunks(4800).zip(r.chunks(4800)).enumerate() {
        m.process(cl, cr);
        let n = cl.len();
        for i in 0..n { inter[2 * i] = cl[i]; inter[2 * i + 1] = cr[i]; }
        e.add_frames_f32(&inter[..2 * n]).unwrap();
        if n == 4800 && k >= 30 {
            let em = e.loudness_momentary().unwrap();
            let es = e.loudness_shortterm().unwrap();
            if em > -60.0 { near(m.momentary(), em, 0.05, &format!("{what} M @ block {k}")); }
            if es > -60.0 { near(m.short_term(), es, 0.05, &format!("{what} S @ block {k}")); }
        }
    }
    m.refresh();
    let ei = e.loudness_global().unwrap();
    near(m.integrated(), ei, 0.05, &format!("{what} I"));
    // libebur128 samples short-term loudness for LRA at 1 Hz, Tech 3342 / this meter at 10 Hz:
    // the percentiles differ slightly, so LRA is compared within the Tech 3342 spirit (0.5 LU).
    let elra = e.loudness_range().unwrap();
    near(m.loudness_range(), elra, 0.5, &format!("{what} LRA"));
}

#[test]
fn loudness_r128_cross_check_ebur128_noise() {
    let mut rng = Lcg(42);
    let n = 30 * 48_000;
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for i in 0..n {
        let env = if (i / 48_000) % 5 == 4 { 0.1 } else { 0.3 };
        l.push((env * rng.next_f64()) as f32);
        r.push((env * rng.next_f64()) as f32);
    }
    cross_check(&l, &r, "noise");
}

#[test]
fn loudness_r128_cross_check_ebur128_speech_like() {
    let (l, r) = speech_like(60.0, 7);
    cross_check(&l, &r, "speech-like");
}

/// Runs the official EBU loudness test set (Tech 3341 / 3342 "minimum requirements" WAVs) when
/// TAPEHAND_EBU_TESTSET points at the folder. Files are matched by name ("seq-3341-<case>-...",
/// "seq-3342-<case>-..."); non-stereo and non-48 kHz files are skipped.
#[test]
#[ignore]
fn loudness_r128_official_ebu_testset() {
    let Ok(dir) = std::env::var("TAPEHAND_EBU_TESTSET") else {
        eprintln!("TAPEHAND_EBU_TESTSET not set; skipping");
        return;
    };
    let mut ran = 0;
    let mut failures = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("read TAPEHAND_EBU_TESTSET") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_lowercase();
        if !name.ends_with(".wav") { continue; }
        let Some((ch, rate, data)) = read_wav(&path) else { eprintln!("skip (unreadable) {name}"); continue };
        if ch != 2 || rate != 48_000 { eprintln!("skip ({ch} ch, {rate} Hz) {name}"); continue; }
        let case_of = |tag: &str| -> Option<u32> {
            let rest = name.split(tag).nth(1)?;
            let rest = rest.strip_prefix("2011-").unwrap_or(rest);
            rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
        };
        let mut m = LoudnessMeter::new(None);
        let (l, r) = (&data[0], &data[1]);
        let mut ms = Vec::new();
        let mut ss = Vec::new();
        for (cl, cr) in l.chunks(4800).zip(r.chunks(4800)) {
            m.process(cl, cr);
            ms.push(m.momentary());
            ss.push(m.short_term());
        }
        m.refresh();
        let mut check = |ok: bool, what: String| { if !ok { failures.push(format!("{name}: {what}")); } };
        let i = m.integrated() as f64;
        if let Some(c) = case_of("3341-") {
            ran += 1;
            match c {
                1 | 3 | 4 | 5 | 7 | 8 => check((i + 23.0).abs() <= 0.1, format!("I {i:.2}")),
                2 => check((i + 33.0).abs() <= 0.1, format!("I {i:.2}")),
                9 => check(ss[30..].iter().all(|&v| (v as f64 + 23.0).abs() <= 0.1), "S not constant -23".into()),
                12 => check(ms[10..].iter().all(|&v| (v as f64 + 23.0).abs() <= 0.1), "M not constant -23".into()),
                15..=18 | 20..=23 => {
                    let want = if c >= 20 { 0.0 } else { -6.0 };
                    let d = m.true_peak_max_dbtp() as f64 - want;
                    check((-0.4..=0.2).contains(&d), format!("TP {:.2}", m.true_peak_max_dbtp()));
                }
                19 => { let d = m.true_peak_max_dbtp() as f64 - 3.0; check((-0.4..=0.2).contains(&d), format!("TP {:.2}", m.true_peak_max_dbtp())); }
                _ => {}
            }
        }
        if let Some(c) = case_of("3342-") {
            let want = match c { 1 => 10.0, 2 => 5.0, 3 => 20.0, 4 => 15.0, 5 => 5.0, 6 => 15.0, _ => f64::NAN };
            if want.is_finite() {
                ran += 1;
                let lra = m.loudness_range() as f64;
                check((lra - want).abs() <= 1.0, format!("LRA {lra:.2} want {want}"));
            }
        }
    }
    assert!(ran > 0, "no EBU test files found in {dir}");
    assert!(failures.is_empty(), "EBU test set failures:\n{}", failures.join("\n"));
}
