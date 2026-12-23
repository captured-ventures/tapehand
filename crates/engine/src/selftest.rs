//! Numeric end-to-end proof of the engine, shared by `examples/mix_proof.rs` and `tests/selftest.rs` (run by `cargo test`).
//!
//! Two tone channels (A: 500 Hz, B: 1000 Hz, same peak level) are mixed; A at -6 dB, B at 0 dB with a
//! GainEffect(0.5) insert. The master is routed to a ring and read back on this thread; RMS over
//! 0.5 s windows (integer number of cycles for both tones) is checked against the closed-form value
//! sqrt(a²/2 + b²/2) for several states (mute, solo, bypass, pan, master gain).
use std::time::{Duration, Instant};

use tapehand_core::{db_to_gain, stereo_ring, AudioStream, SampleConsumer, SampleProducer, SourceSpec, SAMPLE_RATE};

use crate::effects::GainEffect;
use crate::EngineHandle;

const TOL: f32 = 0.02; // 2 % relative

/// What one [run] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Outcome {
    /// Every check was right, and no input ran dry after the first phase.
    pub passed: bool,
    /// Times an input ran dry from the start to the end, in the first phase too. The tones keep
    /// 20 ms queued, so this happens when the system pauses their threads or the engine's for
    /// longer; what was measured then says nothing about the engine's maths.
    pub underruns: u64,
}

/// Up to `max` attempts (numbered from 1), until one counts: one that passed, or one that failed
/// though no input ran dry. That is a real failure, and another attempt must not hide it.
pub fn undisturbed(max: u32, mut attempt: impl FnMut(u32) -> Outcome) -> Outcome {
    let mut n = 1;
    loop {
        let o = attempt(n);
        if o.passed || o.underruns == 0 || n >= max { return o; }
        n += 1;
    }
}

fn drain(rx: &mut SampleConsumer) {
    let n = rx.slots();
    if n > 0 { if let Ok(c) = rx.read_chunk(n) { c.commit_all(); } }
}

/// Settle, then capture `secs` of master audio; returns (rms_l, rms_r).
fn measure(h: &mut EngineHandle, rx: &mut SampleConsumer, settle: Duration, secs: f32) -> (f32, f32) {
    let t = Instant::now();
    while t.elapsed() < settle {
        drain(rx);
        h.collect_garbage();
        std::thread::sleep(Duration::from_millis(5));
    }
    drain(rx);
    let want = (secs * SAMPLE_RATE as f32) as usize * 2;
    let mut buf: Vec<f32> = Vec::with_capacity(want);
    let deadline = Instant::now() + Duration::from_secs_f32(secs * 3.0 + 1.0);
    while buf.len() < want && Instant::now() < deadline {
        let n = rx.slots().min(want - buf.len());
        if n > 0 {
            if let Ok(c) = rx.read_chunk(n) {
                let (a, b) = c.as_slices();
                buf.extend_from_slice(a);
                buf.extend_from_slice(b);
                c.commit_all();
            }
        }
        h.collect_garbage();
        std::thread::sleep(Duration::from_millis(5));
    }
    let frames = buf.len() / 2;
    let (mut sl, mut sr) = (0f64, 0f64);
    for f in buf.chunks_exact(2) {
        sl += (f[0] as f64).powi(2);
        sr += (f[1] as f64).powi(2);
    }
    (((sl / frames.max(1) as f64).sqrt()) as f32, ((sr / frames.max(1) as f64).sqrt()) as f32)
}

fn rms_sine(a: f32) -> f32 { a / std::f32::consts::SQRT_2 }
fn sum_rms(a: f32, b: f32) -> f32 { (a * a + b * b).sqrt() }

/// Runs the proof. `start_source` must start the given source writing into the producer
/// (`examples/mix_proof.rs` and `tests/selftest.rs` pass ToneStream directly). `tone_amplitude`
/// is the linear peak level the started TestTone sources produce.
/// Prints a report.
pub fn run(
    h: &mut EngineHandle,
    tone_amplitude: f32,
    mut start_source: impl FnMut(&SourceSpec, SampleProducer) -> Result<Box<dyn AudioStream>, String>,
) -> Outcome {
    let ok = std::cell::Cell::new(true);
    let failed = Outcome { passed: false, underruns: 0 };
    let check = |label: &str, got: f32, want: f32| {
        let rel = if want.abs() < 1e-6 { got.abs() } else { (got - want).abs() / want.abs() };
        let pass = rel <= TOL;
        ok.set(ok.get() & pass);
        println!("  {:<44} got {:>8.5}  want {:>8.5}  err {:>6.2}%  {}", label, got, want, rel * 100.0, if pass { "PASS" } else { "FAIL" });
    };

    let (master_tx, mut master_rx) = stereo_ring(SAMPLE_RATE as usize); // 1 s
    let out = h.add_output(master_tx).expect("add_output");
    let a = h.add_channel().expect("add a");
    let b = h.add_channel().expect("add b");
    let mut streams = Vec::new();
    for (ch, freq) in [(a, 500.0f32), (b, 1000.0f32)] {
        let (tx, rx) = stereo_ring(SAMPLE_RATE as usize / 5); // 200 ms
        let spec = SourceSpec::TestTone { freq_hz: freq };
        match start_source(&spec, tx) {
            Ok(s) => streams.push(s),
            Err(e) => { println!("  source {spec:?} failed: {e}"); return failed; }
        }
        h.set_input(ch, Some(rx)).unwrap();
    }
    h.set_gain_db(a, -6.0).unwrap();
    h.set_gain_db(b, 0.0).unwrap();
    if h.insert_effect(b, 0, Box::new(GainEffect::new(0.5))).is_err() { println!("  insert_effect failed"); return failed; }

    #[allow(non_snake_case)]
    let AMP = tone_amplitude;
    let ga = AMP * db_to_gain(-6.0);
    let gb_fx = AMP * 0.5;
    let set = Duration::from_millis(150);
    let st0 = (h.channel_stats(a).unwrap(), h.channel_stats(b).unwrap());

    println!("phase 1: both channels, insert active (1 s warm-up, meters reset)");
    let _ = measure(h, &mut master_rx, Duration::from_millis(1000), 0.1);
    // reset the max-since-last-read peak accumulators so start-up transients don't count
    let _ = (h.meters(a), h.meters(b), h.master_meters());
    let (l, r) = measure(h, &mut master_rx, Duration::from_millis(400), 0.5);
    let want = sum_rms(rms_sine(ga), rms_sine(gb_fx));
    check("master RMS L", l, want);
    check("master RMS R", r, want);
    let (ma, mb, mm) = (h.meters(a).unwrap(), h.meters(b).unwrap(), h.master_meters());
    check("meter A rms (post-fader)", ma.rms[0], rms_sine(ga));
    check("meter A peak", ma.peak[0], ga);
    check("meter B rms (post-insert/fader)", mb.rms[0], rms_sine(gb_fx));
    check("meter B pre-fader peak", mb.peak_pre[0], gb_fx);
    check("master meter rms", mm.rms[0], want);
    let pk_ok = mm.peak[0] >= ga.max(gb_fx) && mm.peak[0] <= ga + gb_fx + 1e-4;
    ok.set(ok.get() & pk_ok);
    println!("  {:<44} got {:>8.5}  in [{:.5}, {:.5}]  {}", "master meter peak", mm.peak[0], ga.max(gb_fx), ga + gb_fx, if pk_ok { "PASS" } else { "FAIL" });
    let st1 = (h.channel_stats(a).unwrap(), h.channel_stats(b).unwrap());

    println!("phase 2: mute B");
    h.set_mute(b, true).unwrap();
    let (l, _) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (A only)", l, rms_sine(ga));

    println!("phase 3: unmute B, solo B");
    h.set_mute(b, false).unwrap();
    h.set_solo(b, true).unwrap();
    let (l, _) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (B only)", l, rms_sine(gb_fx));

    println!("phase 4: unsolo, bypass B's insert");
    h.set_solo(b, false).unwrap();
    h.set_effect_bypass(b, 0, true).unwrap();
    let (l, _) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (insert bypassed)", l, sum_rms(rms_sine(ga), rms_sine(AMP)));

    println!("phase 5: un-bypass, pan B hard left");
    h.set_effect_bypass(b, 0, false).unwrap();
    h.set_pan(b, -1.0).unwrap();
    let (l, r) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (A + B)", l, want);
    check("master RMS R (A only)", r, rms_sine(ga));

    println!("phase 6: centre pan, master -6 dB");
    h.set_pan(b, 0.0).unwrap();
    h.set_master_gain_db(-6.0).unwrap();
    let (l, _) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (-6 dB)", l, want * db_to_gain(-6.0));

    println!("phase 7: remove insert, master mute");
    h.remove_effect(b, 0).unwrap();
    h.set_master_mute(true).unwrap();
    let (l, _) = measure(h, &mut master_rx, set, 0.5);
    check("master RMS L (master muted)", l, 0.0);

    let st2 = (h.channel_stats(a).unwrap(), h.channel_stats(b).unwrap());
    let stats = h.stats();
    println!("stats: ticks {} load avg {:.2}% max {:.2}% resyncs {} clipped {}", stats.ticks, stats.load * 100.0, stats.load_max * 100.0, stats.resyncs, stats.clipped_samples);
    println!(
        "channel A: underruns {} (startup {}), trimmed {} buffered {} | channel B: underruns {} (startup {}), trimmed {} buffered {}",
        st2.0.underruns - st1.0.underruns, st1.0.underruns - st0.0.underruns, st2.0.trimmed_frames, st2.0.buffered_frames,
        st2.1.underruns - st1.1.underruns, st1.1.underruns - st0.1.underruns, st2.1.trimmed_frames, st2.1.buffered_frames
    );
    println!("output dropped blocks: {}", h.output_dropped_blocks(out).unwrap_or(0));
    let steady_underruns = (st2.0.underruns - st1.0.underruns) + (st2.1.underruns - st1.1.underruns);
    if steady_underruns > 0 { println!("  FAIL: underruns during measurement"); ok.set(false); }
    if stats.resyncs > 0 { println!("  WARN: clock resynced {} times", stats.resyncs); }

    // tear down: detach inputs first, then stop sources
    let _ = h.set_input(a, None);
    let _ = h.set_input(b, None);
    let _ = h.remove_channel(a);
    let _ = h.remove_channel(b);
    let _ = h.remove_output(out);
    std::thread::sleep(Duration::from_millis(50));
    h.collect_garbage();
    drop(streams);
    Outcome { passed: ok.get(), underruns: (st2.0.underruns - st0.0.underruns) + (st2.1.underruns - st0.1.underruns) }
}

#[cfg(test)]
mod tests {
    use super::{undisturbed, Outcome};

    /// The attempts made, and whether it passed in the end, when each attempt goes like this.
    fn of(attempts: &[(bool, u64)]) -> (u32, bool) {
        let mut made = 0;
        let last = undisturbed(3, |n| {
            made += 1;
            assert_eq!(n, made);
            let (passed, underruns) = attempts[n as usize - 1];
            Outcome { passed, underruns }
        });
        (made, last.passed)
    }

    #[test]
    fn only_a_disturbed_attempt_is_repeated() {
        assert_eq!(of(&[(true, 0)]), (1, true));
        assert_eq!(of(&[(true, 1)]), (1, true), "it ran dry only while starting");
        assert_eq!(of(&[(false, 0)]), (1, false), "wrong with nothing to blame");
        assert_eq!(of(&[(false, 2), (true, 0)]), (2, true));
        assert_eq!(of(&[(false, 2), (false, 0)]), (2, false));
        assert_eq!(of(&[(false, 2), (false, 1), (false, 2)]), (3, false));
    }
}
