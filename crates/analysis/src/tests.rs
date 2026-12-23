use super::*;
use tapehand_engine::loudness::LoudnessMeter;

const SR: usize = SAMPLE_RATE as usize;

/// xorshift32: deterministic noise in [-1, 1).
struct Noise(u32);
impl Noise {
    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f64 / u32::MAX as f64 * 2.0 - 1.0) as f32
    }
}

fn sine(f: f64, peak_db: f64, n: usize) -> Vec<f32> {
    let a = 10f64.powf(peak_db / 20.0);
    (0..n).map(|i| (a * (2.0 * std::f64::consts::PI * f * i as f64 / SR as f64).sin()) as f32).collect()
}

/// Speech-like: noise with a 4 Hz syllable envelope inside `on` (seconds), `bg` noise elsewhere.
fn speech(seed: u32, secs: f64, on: &[(f64, f64)], level_db: f64, bg_db: f64) -> Vec<f32> {
    let mut nz = Noise(seed);
    let (a, bg) = (10f64.powf(level_db / 20.0), 10f64.powf(bg_db / 20.0));
    (0..(secs * SR as f64) as usize)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let talking = on.iter().any(|(s, e)| t >= *s && t < *e);
            let env = if talking { 0.55 + 0.45 * (2.0 * std::f64::consts::PI * 4.0 * t).sin() } else { 0.0 };
            (nz.next() as f64 * (a * env + bg)) as f32
        })
        .collect()
}

fn near(a: f64, b: f64, tol: f64) -> bool { (a - b).abs() <= tol }

#[test]
fn loudness_matches_the_r128_reference_tone() {
    // EBU Tech 3341: a 1 kHz sine at -23 dBFS on both channels reads -23.0 LUFS
    let x = sine(1000.0, -23.0, 20 * SR);
    let l = loudness(Signal::stereo(&x, &x));
    assert!(near(l.integrated_lufs.unwrap(), -23.0, 0.1), "{l:?}");
    assert!(near(l.max_momentary_lufs.unwrap(), -23.0, 0.1));
    assert!(near(l.max_short_term_lufs.unwrap(), -23.0, 0.1));
    assert!(l.loudness_range_lu.unwrap() < 0.1);
    assert!(near(l.true_peak_dbtp.unwrap(), -23.0, 0.2));
    // the same as the engine meter run directly
    let mut m = LoudnessMeter::new(None);
    m.process(&x, &x);
    m.refresh();
    assert!(near(l.integrated_lufs.unwrap(), m.integrated() as f64, 0.001));
    assert_eq!(integrated_lufs(Signal::stereo(&x, &x)), Some(m.integrated() as f64));
    // a mono signal is played on both sides: identical to the stereo pair
    assert_eq!(loudness(Signal::mono(&x)), l);
    // silence and too-short signals have no reading (not -200, not NaN)
    let z = vec![0.0f32; SR];
    let s = loudness(Signal::mono(&z));
    assert_eq!(s, Loudness::default());
    let short = sine(1000.0, -20.0, SR / 10);
    assert_eq!(loudness(Signal::mono(&short)).integrated_lufs, None);
}

#[test]
fn true_peak_sees_intersample_peaks() {
    // fs/4 at 45 degrees: samples at 0.707 A, true peak A
    let a = 0.5f32;
    let x: Vec<f32> = (0..4800).map(|n| a * (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin()).collect();
    let tp = amp_db(true_peak(Signal::mono(&x)) as f64).unwrap();
    let sp = stats(Signal::mono(&x)).sample_peak_dbfs.unwrap();
    assert!(near(tp, -6.02, 0.4), "{tp}");
    assert!(tp > sp + 2.0, "true peak {tp} over sample peak {sp}");
    // the last sample is covered (flush)
    let mut y = vec![0.0f32; 100];
    y[99] = 0.5;
    assert!(true_peak(Signal::mono(&y)) >= 0.5);
}

#[test]
fn stats_dc_correlation_balance_mono() {
    let n = SR;
    let x = sine(440.0, -6.0, n);
    let s = stats(Signal::stereo(&x, &x));
    assert_eq!(s.correlation, Some(1.0));
    assert!(s.near_mono && s.silent_channel.is_none());
    assert!(near(s.sample_peak_dbfs.unwrap(), -6.0, 0.01));
    assert!(near(s.rms_dbfs.unwrap(), -9.01, 0.02));
    assert_eq!(s.clipped_samples, 0);
    let inv: Vec<f32> = x.iter().map(|v| -v).collect();
    let s = stats(Signal::stereo(&x, &inv));
    assert_eq!(s.correlation, Some(-1.0));
    assert!(!s.near_mono);
    // one side only: the other channel is reported silent
    let z = vec![0.0f32; n];
    let s = stats(Signal::stereo(&x, &z));
    assert_eq!((s.silent_channel, s.correlation, s.balance_db), (Some("right"), None, None));
    let s = stats(Signal::stereo(&z, &x));
    assert_eq!(s.silent_channel, Some("left"));
    // uncorrelated noise
    let mut a = Noise(1);
    let mut b = Noise(2);
    let (nl, nr): (Vec<f32>, Vec<f32>) = (0..n).map(|_| (a.next() * 0.1, b.next() * 0.1)).unzip();
    let s = stats(Signal::stereo(&nl, &nr));
    assert!(s.correlation.unwrap().abs() < 0.05 && !s.near_mono);
    assert!(s.balance_db.unwrap().abs() < 0.2);
    // DC offset
    let dc: Vec<f32> = x.iter().map(|v| v * 0.5 + 0.01).collect();
    let s = stats(Signal::mono(&dc));
    assert!(near(s.dc_offset[0], 0.01, 1e-6) && near(s.dc_offset_dbfs[0].unwrap(), -40.0, 0.01));
    // silence: no NaN anywhere
    let s = stats(Signal::mono(&z));
    assert_eq!((s.sample_peak_dbfs, s.rms_dbfs, s.correlation, s.dc_offset_dbfs), (None, None, None, [None, None]));
}

#[test]
fn clipping_runs() {
    let mut x = sine(100.0, -6.0, SR);
    // a run of 5 at full scale, a single full-scale sample (not clipping), and an over (float)
    for v in &mut x[1000..1005] { *v = 1.0; }
    x[20_000] = 1.0;
    x[30_000] = 1.5;
    let c = clipping(Signal::mono(&x), CLIP_THRESHOLD, CLIP_MIN_RUN);
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!((c[0].span.start, c[0].span.end, c[0].max_run), (1000, 1005, 5));
    assert_eq!(c[0].samples, 10, "mono clips on both output channels");
    assert_eq!((c[1].span.start, c[1].peak), (30_000, 1.5));
    assert_eq!(stats(Signal::mono(&x)).clipped_samples, 12);
    // a full-scale square clips everywhere (one region)
    let sq: Vec<f32> = (0..SR).map(|i| if (i / 24) % 2 == 0 { 1.0 } else { -1.0 }).collect();
    let z = vec![0.0f32; SR];
    let c = clipping(Signal::stereo(&sq, &z), CLIP_THRESHOLD, CLIP_MIN_RUN);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].samples, SR as u64);
}

#[test]
fn frame_levels_floor_and_vad() {
    let on = [(1.0, 3.0), (5.0, 5.8), (7.0, 9.5)];
    let x = speech(7, 10.0, &on, -20.0, -70.0);
    let lv = frame_levels(Signal::mono(&x));
    assert_eq!(lv.len(), 1000);
    let floor = noise_floor(&lv).unwrap();
    assert!(near(floor, -74.8, 2.0), "floor {floor}"); // uniform noise at -70 dB peak: RMS -74.8
    let v = vad(&lv);
    assert_eq!(v.regions.len(), 3, "{:?}", v.regions);
    for ((a, b), (s, e)) in v.regions.iter().zip(on) {
        assert!((*a as f64 / 100.0 - s).abs() <= 0.05, "start {a} vs {s}");
        assert!((*b as f64 / 100.0 - e).abs() <= 0.05, "end {b} vs {e}");
    }
    // digital silence: nothing active, no floor
    let z = vec![0.0f32; SR];
    let v = vad(&frame_levels(Signal::mono(&z)));
    assert!(v.regions.is_empty() && v.floor_db.is_none());
    // a steady tone is active throughout
    let t = sine(440.0, -20.0, 2 * SR);
    let v = vad(&frame_levels(Signal::mono(&t)));
    assert_eq!(v.regions, vec![(0, 200)]);
}

#[test]
fn silence_regions() {
    let x = speech(3, 10.0, &[(0.0, 2.0), (4.0, 5.0), (6.0, 10.0)], -20.0, -65.0);
    let lv = frame_levels(Signal::mono(&x));
    let s = silence(&[&lv], SILENCE_THRESHOLD_DB, 150);
    assert_eq!(s.len(), 1, "{s:?}"); // 2..4 s; 5..6 s is too short
    let (a, b) = s[0].frames;
    assert!((198..=202).contains(&a) && (398..=402).contains(&b), "{a}..{b}");
    assert!(s[0].level_db < -60.0 && s[0].score == 1.0);
    // a second track talking in the gap means no silence there
    let y = speech(4, 10.0, &[(2.5, 3.5)], -20.0, -65.0);
    let ly = frame_levels(Signal::mono(&y));
    let s2 = silence(&[&lv, &ly], SILENCE_THRESHOLD_DB, 150);
    assert!(s2.is_empty(), "{s2:?}");
    let s3 = silence(&[&lv, &ly], SILENCE_THRESHOLD_DB, 40);
    assert_eq!(s3.len(), 3, "{s3:?}"); // 2..2.5, 3.5..4, 5..6
    // a click inside a silence doesn't break it
    let mut c = x.clone();
    c[3 * SR] = 0.9;
    let lc = frame_levels(Signal::mono(&c));
    assert_eq!(silence(&[&lc], SILENCE_THRESHOLD_DB, 150).len(), 1);
}

/// Two speakers, each mic hearing the other 20 dB down; one stretch where both talk.
fn two_speakers() -> (Vec<f32>, Vec<f32>) {
    let a_on = [(0.5, 4.0), (8.0, 11.0), (14.0, 16.0)];
    let b_on = [(4.5, 7.5), (11.5, 13.5), (14.5, 15.5)]; // 14.5..15.5 overlaps A
    let a = speech(11, 18.0, &a_on, -18.0, -72.0);
    let b = speech(12, 18.0, &b_on, -18.0, -72.0);
    let ma: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + 0.1 * y).collect();
    let mb: Vec<f32> = b.iter().zip(&a).map(|(y, x)| y + 0.1 * x).collect();
    (ma, mb)
}

#[test]
fn bleed_and_overlap() {
    let (a, b) = two_speakers();
    let (la, lb) = (frame_levels(Signal::mono(&a)), frame_levels(Signal::mono(&b)));
    let (va, vb) = (vad(&la), vad(&lb));
    let ab = bleed(&la, &va, &lb, noise_floor(&lb));
    let ba = bleed(&lb, &vb, &la, noise_floor(&la));
    assert!(ab.detected && ba.detected, "{ab:?} {ba:?}");
    assert!(near(ab.level_db.unwrap(), -20.0, 1.5), "{ab:?}");
    assert!(near(ba.level_db.unwrap(), -20.0, 1.5), "{ba:?}");
    assert!(ab.envelope_correlation.unwrap() > 0.9);
    // the bleed makes both VADs fire almost everywhere; the overlap test sees through it
    let ov = overlap(&la, &va, &lb, &vb, ab.level_db, ba.level_db, 20);
    assert_eq!(ov.len(), 1, "{ov:?}");
    let (s, e) = ov[0].frames;
    assert!((1440..=1470).contains(&s) && (1530..=1560).contains(&e), "{s}..{e}");
    assert!(ov[0].score > 0.5);
    // without the bleed estimate every bleed frame would count as an overlap
    let naive = overlap(&la, &va, &lb, &vb, None, None, 20);
    assert!(naive.iter().map(|o| o.frames.1 - o.frames.0).sum::<usize>() > 1000);
    // independent mics: no bleed
    let a = speech(21, 12.0, &[(0.5, 5.0)], -18.0, -72.0);
    let b = speech(22, 12.0, &[(6.0, 11.0)], -18.0, -72.0);
    let (la, lb) = (frame_levels(Signal::mono(&a)), frame_levels(Signal::mono(&b)));
    let e = bleed(&la, &vad(&la), &lb, noise_floor(&lb));
    assert!(!e.detected, "{e:?}");
}

#[test]
fn level_jumps_find_the_step() {
    let mut x = speech(5, 20.0, &[(0.0, 20.0)], -30.0, -70.0);
    let y = speech(6, 20.0, &[(0.0, 20.0)], -15.0, -70.0);
    x[10 * SR..].copy_from_slice(&y[10 * SR..]);
    let lv = frame_levels(Signal::mono(&x));
    let v = vad(&lv);
    let j = level_jumps(&lv, &v.active, 6.0);
    assert_eq!(j.len(), 1, "{j:?}");
    assert!((990..=1010).contains(&j[0].frame), "{:?}", j[0]);
    assert!(near(j[0].delta_db, 15.0, 1.0) && j[0].score == 1.0);
    // steady material: none
    let z = speech(5, 20.0, &[(0.0, 20.0)], -30.0, -70.0);
    let lz = frame_levels(Signal::mono(&z));
    assert!(level_jumps(&lz, &vad(&lz).active, 6.0).is_empty());
}

#[test]
fn diff_signals() {
    let x = sine(440.0, -6.0, SR);
    let d = diff(Signal::mono(&x), Signal::mono(&x), 0.0, 10);
    assert!(d.identical && d.max_abs_diff == 0.0 && d.changed_regions.is_empty() && d.max_abs_diff_dbfs.is_none());
    let mut y = x.clone();
    y[4800 + 7] += 0.001;
    let d = diff(Signal::mono(&x), Signal::mono(&y), 0.0, 10);
    assert!(!d.identical);
    assert_eq!(d.changed_regions, vec![Span::new(4800, 5280)]);
    assert_eq!((d.max_abs_diff_at, d.differing_samples), (Some(4807), 2));
    assert!(near(d.max_abs_diff, 0.001, 1e-6));
    assert!(near(d.max_abs_diff_dbfs.unwrap(), -60.0, 0.01));
    // above the threshold only
    assert!(diff(Signal::mono(&x), Signal::mono(&y), 0.01, 10).changed_regions.is_empty());
    // a length difference is a changed region
    let d = diff(Signal::mono(&x), Signal::mono(&x[..SR - 100]), 0.0, 10);
    assert!(!d.identical);
    assert_eq!(d.changed_regions, vec![Span::new(SR as u64 - 100, SR as u64)]);
    // truncation
    let z: Vec<f32> = x.iter().enumerate().map(|(i, v)| if (i / 480) % 2 == 0 { v + 0.1 } else { *v }).collect();
    let d = diff(Signal::mono(&x), Signal::mono(&z), 0.0, 3);
    assert!(d.regions_truncated && d.changed_regions.len() == 3);
}
