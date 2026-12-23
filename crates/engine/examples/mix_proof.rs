//! cargo run --example mix_proof [--release]
//! 1) Mixes two tone channels through the real engine thread and verifies gain/pan/mute/solo/insert
//!    math numerically by reading the master output ring back (tapehand_engine::selftest).
//! 2) Checks the input latency bound: a pre-filled ring is hard-capped, and a source running 5 %
//!    fast is trimmed so its buffered latency stays bounded.
use std::time::{Duration, Instant};

use tapehand_core::{push_interleaved, stereo_ring, AudioStream, SourceSpec, BLOCK_FRAMES};
use tapehand_engine::{tone::ToneStream, Engine};

fn main() {
    let mut h = Engine::start();
    let mut ok = tapehand_engine::selftest::run(&mut h, 0.5, |spec, tx| match spec {
        SourceSpec::TestTone { freq_hz } => Ok(Box::new(ToneStream::start(*freq_hz, 0.5, tx)) as Box<dyn AudioStream>),
        other => Err(format!("unsupported in example: {other:?}")),
    }).passed;

    println!("latency bound: hard cap");
    let ch = h.add_channel().unwrap();
    let (mut tx, rx) = stereo_ring(48_000);
    let junk = vec![0.1f32; 24_000 * 2];
    push_interleaved(&mut tx, &junk); // 500 ms queued
    h.set_input(ch, Some(rx)).unwrap();
    std::thread::sleep(Duration::from_millis(60));
    let st = h.channel_stats(ch).unwrap();
    let pass = st.trimmed_frames >= 20_000 && st.buffered_frames <= 3 * BLOCK_FRAMES as u64;
    println!("  trimmed {} frames, buffered now {} frames  {}", st.trimmed_frames, st.buffered_frames, if pass { "PASS" } else { "FAIL" });
    ok &= pass;

    println!("latency bound: source 5% fast for 3 s");
    let (tx, rx) = stereo_ring(48_000);
    h.set_input(ch, Some(rx)).unwrap();
    let before = h.channel_stats(ch).unwrap().trimmed_frames;
    let pusher = std::thread::spawn(move || {
        let mut tx = tx;
        let buf = vec![0.05f32; 504 * 2]; // 504 frames per 10 ms = 1.05x
        let t0 = Instant::now();
        for n in 1..=300u32 {
            push_interleaved(&mut tx, &buf);
            let next = t0 + Duration::from_millis(10) * n;
            if let Some(d) = next.checked_duration_since(Instant::now()) { std::thread::sleep(d); }
        }
    });
    let mut max_buf = 0;
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(3000) {
        std::thread::sleep(Duration::from_millis(20));
        if t.elapsed() > Duration::from_millis(1000) { max_buf = max_buf.max(h.channel_stats(ch).unwrap().buffered_frames); }
        h.collect_garbage();
    }
    pusher.join().unwrap();
    let trimmed = h.channel_stats(ch).unwrap().trimmed_frames - before;
    // untrimmed, the backlog would reach ~7200 frames (150 ms); expect it held near target + 0.3 s of drift + jitter
    let pass = trimmed > 4_000 && max_buf <= 6 * BLOCK_FRAMES as u64;
    println!("  excess pushed ~7200 frames, trimmed {trimmed}, max buffered after 1 s {max_buf} frames ({:.1} ms, limit 60 ms)  {}", max_buf as f32 / 48.0, if pass { "PASS" } else { "FAIL" });
    ok &= pass;

    // adaptive rate: a source 300 ppm fast / slow is absorbed by the read-rate correction
    for ppm in [300.0f64, -300.0] {
        println!("adaptive rate: source {ppm:+} ppm for 10 s");
        let (tx, rx) = stereo_ring(48_000);
        h.set_input(ch, Some(rx)).unwrap();
        let pusher = std::thread::spawn(move || {
            let mut tx = tx;
            let buf = vec![0.05f32; 600 * 2];
            let t0 = Instant::now();
            let mut pushed = 0u64;
            for n in 1..=1000u32 {
                let due = (t0.elapsed().as_secs_f64() * 48_000.0 * (1.0 + ppm * 1e-6)) as u64;
                while pushed + 1 <= due {
                    let k = ((due - pushed) as usize).min(600);
                    push_interleaved(&mut tx, &buf[..k * 2]);
                    pushed += k as u64;
                }
                let next = t0 + Duration::from_millis(10) * n;
                if let Some(d) = next.checked_duration_since(Instant::now()) { std::thread::sleep(d); }
            }
        });
        let t = Instant::now();
        let mut s0 = None;
        while t.elapsed() < Duration::from_millis(9500) {
            std::thread::sleep(Duration::from_millis(20));
            if s0.is_none() && t.elapsed() > Duration::from_millis(4000) { s0 = h.channel_stats(ch); }
            h.collect_garbage();
        }
        let s1 = h.channel_stats(ch).unwrap();
        let s0 = s0.unwrap();
        pusher.join().unwrap();
        let (tr, un) = (s1.trimmed_frames - s0.trimmed_frames, s1.underruns - s0.underruns);
        let pass = tr == 0 && un == 0 && (s1.rate_ppm as f64 - ppm).abs() < 150.0;
        println!("  last 5.5 s: trimmed {tr} underruns {un}; rate correction {:+.0} ppm, buffered {}  {}", s1.rate_ppm, s1.buffered_frames, if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    }

    h.shutdown();
    println!("RESULT: {}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}
