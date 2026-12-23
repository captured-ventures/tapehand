//! The engine's numeric selftest (`tapehand_engine::selftest::run`) under `cargo test`.
//!
//! Upstream ran it as `--selftest` of the desktop app, with the app's tone backend; this test
//! does the same with [ToneStream] sources at the app's test-tone level (0.25 linear peak). It
//! drives the real-time engine thread for a few seconds and checks gain, pan, mute, solo, insert
//! bypass, master gain and master mute against closed-form RMS values. It is the only test in
//! this binary, so nothing else competes with the engine thread for the CPU.
//!
//! A shared machine can still pause a thread for longer than the 20 ms of tone that are queued.
//! Then the inputs run dry, and the attempt is made again, on a new engine. A wrong value while
//! nothing ran dry fails at once.
//!
//! Some machines can't do it at all: GitHub's virtual Macs wake threads too late several times a second.
//! `TAPEHAND_SLOW_MACHINE=1` says so. If every attempt ran dry, the test then passes with a warning, and
//! the real-time engine has to be tested elsewhere.
use std::io::Write;

use tapehand_core::{AudioStream, SourceSpec};
use tapehand_engine::{selftest, tone::ToneStream, Engine};

/// The upstream app's test-tone amplitude (its `TEST_TONE_AMPLITUDE`).
const TONE_AMPLITUDE: f32 = 0.25;
const ATTEMPTS: u32 = 3;

/// To the log even when the test passes (`println!` is only shown when it fails); on GitHub it is
/// also a warning on the run's page. Seeing this often means the engine needs a look.
fn note(text: &str) {
    let mark = if std::env::var_os("GITHUB_ACTIONS").is_some() { "::warning title=engine selftest::" } else { "engine selftest: " };
    let _ = writeln!(std::io::stderr(), "\n{mark}{text}");
}

#[test]
fn engine_numeric_selftest() {
    let last = selftest::undisturbed(ATTEMPTS, |n| {
        println!("attempt {n} of {ATTEMPTS}");
        let mut engine = Engine::start();
        let outcome = selftest::run(&mut engine, TONE_AMPLITUDE, |spec, tx| match spec {
            SourceSpec::TestTone { freq_hz } => Ok(Box::new(ToneStream::start(*freq_hz, TONE_AMPLITUDE, tx)) as Box<dyn AudioStream>),
            other => Err(format!("unsupported source in selftest: {other:?}")),
        });
        engine.shutdown();
        if !outcome.passed && outcome.underruns > 0 { note(&format!("attempt {n} of {ATTEMPTS} proves nothing: an input ran dry ({} underruns)", outcome.underruns)); }
        outcome
    });
    if last.passed { return; }
    let ran_dry = last.underruns > 0;
    if ran_dry && std::env::var_os("TAPEHAND_SLOW_MACHINE").is_some_and(|v| !v.is_empty()) {
        note("the real-time engine was not tested: this machine is too slow for it (TAPEHAND_SLOW_MACHINE)");
        return;
    }
    let why = if ran_dry { "; the machine was too busy or too slow, so try again with nothing else running, or set TAPEHAND_SLOW_MACHINE=1 if it always is" } else { "" };
    panic!("engine selftest failed{why}; see the PASS/FAIL lines in the captured output");
}
