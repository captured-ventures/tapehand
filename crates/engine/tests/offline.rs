//! Offline renderer: known answers, linearity, sample-exact length and run-to-run bit identity.
//! Every signal is generated here; nothing is read from disk.

use tapehand_engine::tapehand_core::{db_to_gain, BLOCK_FRAMES, SAMPLE_RATE};
use tapehand_engine::offline::{BufferSource, Renderer, RenderError};
use tapehand_engine::{pan_gains, MAX_CHANNELS};

/// `frames` of a sine at `f` Hz with peak `a` (computed in f64, rounded once to f32).
fn sine(f: f64, a: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|n| (a * (2.0 * std::f64::consts::PI * f * n as f64 / SAMPLE_RATE as f64).sin()) as f32)
        .collect()
}

fn peak(x: &[f32]) -> f32 { x.iter().fold(0.0f32, |m, v| m.max(v.abs())) }
fn db(x: f64) -> f64 { 20.0 * x.log10() }
fn bits(x: &[f32]) -> Vec<u32> { x.iter().map(|v| v.to_bits()).collect() }

/// One second plus a partial block, so the last block is cut short.
const FRAMES: usize = SAMPLE_RATE as usize + 123;

/// 1 kHz at -6 dBFS peak (48 samples per cycle: sample 12 lands on the crest).
fn tone_m6() -> Vec<f32> { sine(1000.0, db_to_gain(-6.0) as f64, FRAMES) }

fn render_one(x: Vec<f32>, gain_db: f32, pan: f32, mute: bool) -> (Vec<f32>, Vec<f32>) {
    let mut r = Renderer::new();
    let ch = r.add_track(BufferSource::mono(x)).unwrap();
    r.set_gain_db(ch, gain_db).unwrap();
    r.set_pan(ch, pan).unwrap();
    r.set_mute(ch, mute).unwrap();
    let out = r.render();
    (out.left, out.right)
}

#[test]
fn centre_pan_known_answer() {
    let x = tone_m6();
    let (l, r) = render_one(x.clone(), 0.0, 0.0, false);
    assert_eq!((l.len(), r.len()), (FRAMES, FRAMES), "exactly the track length");
    // The documented centre law is unity on both sides. In f32 it can land an ulp below 1
    // (0.99999994 on the reference platform; the exact value depends on the platform's libm).
    let (gl, gr) = pan_gains(0.0);
    for g in [gl, gr] { assert!(db(g as f64).abs() < 1e-5, "centre gain {g}"); }
    for (side, ch, g) in [("L", &l, gl), ("R", &r, gr)] {
        let want = db(peak(&x) as f64 * g as f64);
        let got = db(peak(ch) as f64);
        assert!((got - want).abs() < 0.01, "{side}: {got:.4} dBFS, want {want:.4}");
        assert!((got - -6.0).abs() < 0.01, "{side}: {got:.4} dBFS, want -6.00");
    }
    // Gain 0 dB, centre, below the soft-clip knee: every sample, from sample 0 (no fade-in on
    // the first block), is exactly x * the centre gain, summed into the zeroed bus.
    let want_l: Vec<f32> = x.iter().map(|v| 0.0 + v * gl).collect();
    let want_r: Vec<f32> = x.iter().map(|v| 0.0 + v * gr).collect();
    assert_eq!(bits(&l), bits(&want_l));
    assert_eq!(bits(&r), bits(&want_r));
}

#[test]
fn off_centre_pan_follows_the_pan_law() {
    let x = tone_m6();
    for pan in [-1.0f32, -0.5, 0.3, 1.0] {
        let (l, r) = render_one(x.clone(), 0.0, pan, false);
        let (gl, gr) = pan_gains(pan);
        // Every sample, including the first block, is x * the pan gain (the same f32 multiply),
        // added to the zeroed bus (which also turns -0.0 into 0.0 on the silent side).
        let wl: Vec<f32> = x.iter().map(|v| 0.0 + v * gl).collect();
        let wr: Vec<f32> = x.iter().map(|v| 0.0 + v * gr).collect();
        assert_eq!(bits(&l), bits(&wl), "pan {pan}: L");
        assert_eq!(bits(&r), bits(&wr), "pan {pan}: R");
    }
}

#[test]
fn mute_is_digital_silence() {
    let (l, r) = render_one(tone_m6(), 0.0, 0.0, true);
    assert_eq!(l.len(), FRAMES);
    assert!(l.iter().chain(&r).all(|v| *v == 0.0), "muted track renders exact zeros");
}

#[test]
fn gain_db_known_answers() {
    let x = tone_m6();
    let (l0, _) = render_one(x.clone(), 0.0, 0.0, false);
    let p0 = peak(&l0) as f64;
    // gain_db -6 is a factor of db_to_gain(-6) = 0.5012: the peak drops by 6.00 dB.
    let (l6, r6) = render_one(x.clone(), -6.0, 0.0, false);
    for ch in [&l6, &r6] {
        let d = db(peak(ch) as f64 / p0);
        assert!((d - -6.0).abs() < 0.01, "gain -6 dB: peak moved {d:.4} dB");
    }
    // Half amplitude is 20*log10(0.5) = -6.02 dB.
    let half_db = db(0.5) as f32;
    let (lh, _) = render_one(x, half_db, 0.0, false);
    let d = db(peak(&lh) as f64 / p0);
    assert!((d - -6.0206).abs() < 0.01, "gain {half_db} dB: peak moved {d:.4} dB");
}

#[test]
fn two_tracks_render_as_the_sum_of_each_alone() {
    // -12 dBFS each: the sum peaks below the soft-clip knee, so the whole path is linear.
    let a = sine(1000.0, 0.25, FRAMES);
    let b: Vec<f32> = sine(440.0, 0.25, FRAMES - 5000); // shorter: silence after its end
    let setup = |r: &mut Renderer, which: [bool; 2]| {
        if which[0] {
            let ch = r.add_track(BufferSource::mono(a.clone())).unwrap();
            r.set_gain_db(ch, -3.0).unwrap();
            r.set_pan(ch, -0.4).unwrap();
        }
        if which[1] {
            let right: Vec<f32> = b.iter().map(|v| -v * 0.5).collect();
            let ch = r.add_track(BufferSource::stereo(b.clone(), right).unwrap()).unwrap();
            r.set_gain_db(ch, 1.5).unwrap();
            r.set_pan(ch, 0.25).unwrap();
        }
    };
    let render = |which| { let mut r = Renderer::new(); setup(&mut r, which); r.render() };
    let (ra, rb, both) = (render([true, false]), render([false, true]), render([true, true]));
    assert_eq!(rb.frames(), FRAMES - 5000);
    assert_eq!(both.frames(), FRAMES, "as long as the longest track");
    let pad = |x: &[f32]| { let mut v = x.to_vec(); v.resize(FRAMES, 0.0); v };
    let (bl, br) = (pad(&rb.left), pad(&rb.right));
    let sum_l: Vec<f32> = ra.left.iter().zip(&bl).map(|(x, y)| x + y).collect();
    let sum_r: Vec<f32> = ra.right.iter().zip(&br).map(|(x, y)| x + y).collect();
    // The engine sums channels in track order into a zeroed bus: (0 + a) + b, the same f32 adds.
    assert_eq!(bits(&both.left), bits(&sum_l));
    assert_eq!(bits(&both.right), bits(&sum_r));
    assert!(peak(&both.left).max(peak(&both.right)) < 0.9, "test stays below the soft-clip knee");
}

#[test]
fn renders_are_bit_identical_across_runs() {
    let run = || {
        let mut r = Renderer::new();
        // Loud enough that the soft clip (tanh) works on part of it.
        let a = r.add_track(BufferSource::mono(sine(997.0, 0.8, FRAMES))).unwrap();
        let b = r.add_track(BufferSource::mono(sine(61.0, 0.6, FRAMES / 2))).unwrap();
        r.set_gain_db(a, 2.0).unwrap();
        r.set_pan(b, 0.7).unwrap();
        let out = r.render();
        assert!(r.clipped_samples() > 0, "the soft clip ran");
        out
    };
    let (x, y) = (run(), run());
    assert_eq!(bits(&x.left), bits(&y.left));
    assert_eq!(bits(&x.right), bits(&y.right));
    assert!(x.left.iter().chain(&x.right).all(|v| v.abs() <= 1.0), "soft clip keeps |x| <= 1");
}

#[test]
fn blocks_are_exact_and_partial_at_the_end() {
    let mut r = Renderer::new();
    r.add_track(BufferSource::mono(vec![0.1; 2 * BLOCK_FRAMES + 7])).unwrap();
    let mut sizes = Vec::new();
    while let Some((l, rr)) = r.render_block() {
        assert_eq!(l.len(), rr.len());
        sizes.push(l.len());
    }
    assert_eq!(sizes, [BLOCK_FRAMES, BLOCK_FRAMES, 7]);
    assert_eq!(r.position(), r.frames());
    assert!(r.render_block().is_none());
}

#[test]
fn removal_commands_succeed() {
    use tapehand_engine::Command;
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(vec![0.5; 1000])).unwrap();
    let b = r.add_track(BufferSource::mono(vec![0.25; 1000])).unwrap();
    // RemoveChannel hands the strip back to the caller: that is success, not a rejection
    assert_eq!(r.apply(Command::RemoveChannel(a)), Ok(()));
    assert_eq!(r.set_gain_db(a, 0.0), Err(RenderError::UnknownChannel));
    r.set_pan(b, -1.0).unwrap();
    let out = r.render();
    assert_eq!(out.frames(), 1000);
    assert!(out.left.iter().all(|v| *v == 0.25) && out.right.iter().all(|v| *v == 0.0), "only track b, hard left");
}

#[test]
fn removing_the_longest_track_shortens_the_render() {
    use tapehand_engine::Command;
    let mut r = Renderer::new();
    let long = r.add_track(BufferSource::mono(vec![0.5; 5000])).unwrap();
    r.add_track(BufferSource::mono(vec![0.25; 1200])).unwrap();
    assert_eq!(r.frames(), 5000);
    r.apply(Command::RemoveChannel(long)).unwrap();
    assert_eq!(r.frames(), 1200, "no silent padding from the removed track");
    assert_eq!(r.render().frames(), 1200);
}

#[test]
fn no_tracks_or_ring_inputs_once_started() {
    use tapehand_engine::Command;
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(vec![0.5; 2000])).unwrap();
    // offline tracks never take a ring input; an unknown id is reported as such
    let (_p, c) = tapehand_engine::tapehand_core::stereo_ring(16);
    assert_eq!(r.apply(Command::SetInput(a, Some(c))), Err(RenderError::RingInput));
    assert_eq!(r.apply(Command::SetInput(tapehand_engine::ChannelId(99), None)), Err(RenderError::UnknownChannel));
    assert!(r.render_block().is_some());
    assert_eq!(r.add_track(BufferSource::mono(vec![0.5; 10])).err(), Some(RenderError::AlreadyStarted));
    assert_eq!(r.render().frames(), 2000 - BLOCK_FRAMES);
}

#[test]
fn errors() {
    assert_eq!(BufferSource::stereo(vec![0.0; 3], vec![0.0; 4]).err(), Some(RenderError::LengthMismatch { left: 3, right: 4 }));
    assert!(matches!(BufferSource::from_interleaved(&[0.0; 6], 3), Err(RenderError::UnsupportedChannels(3))));
    assert!(BufferSource::from_interleaved(&[0.0; 5], 2).is_err());
    let mut r = Renderer::new();
    for _ in 0..MAX_CHANNELS { r.add_track(BufferSource::mono(vec![0.0; 10])).unwrap(); }
    assert_eq!(r.add_track(BufferSource::mono(vec![0.0; 10])).err(), Some(RenderError::TooManyTracks));
    let mut r = Renderer::new();
    assert_eq!(r.set_gain_db(tapehand_engine::ChannelId(42), 0.0), Err(RenderError::UnknownChannel));
    // No tracks: an empty render.
    assert_eq!(r.render().frames(), 0);
}

/// Stage 4a: a non-Stream bus as the render output. Only the sends reach it (a 0 dB pre-fader
/// send ignores the fader), STREAM is unchanged by it, and the id is checked.
#[test]
fn bus_output_renders_the_sends() {
    use tapehand_engine::{BusId, Command, SendTap};
    let x = tone_m6();
    let setup = |out: Option<BusId>| {
        let mut r = Renderer::new();
        let ch = r.add_track(BufferSource::mono(x.clone())).unwrap();
        r.set_gain_db(ch, -20.0).unwrap();
        r.apply(Command::SetBusActive(BusId(2), true)).unwrap();
        r.apply(Command::SetSend { ch, bus: BusId(2), gain: 1.0, mute: false, tap: SendTap::PreFader }).unwrap();
        if let Some(b) = out { r.set_output_bus(b).unwrap(); }
        r.render()
    };
    let main = setup(None);
    let bus = setup(Some(BusId(2)));
    assert_eq!(bus.frames(), FRAMES);
    assert!((db(peak(&main.left) as f64) - -26.0).abs() < 0.01, "STREAM has the fader");
    assert!((db(peak(&bus.left) as f64) - -6.0).abs() < 0.01, "the pre-fader send doesn't");
    let mut r = Renderer::new();
    assert_eq!(r.set_output_bus(BusId(9)), Err(RenderError::UnknownBus));
    r.add_track(BufferSource::mono(vec![0.1; 10])).unwrap();
    let _ = r.render_block();
    assert_eq!(r.set_output_bus(BusId(1)), Err(RenderError::AlreadyStarted));
    // the ducker's parameters are reachable
    assert_eq!(Renderer::new().ducker_params().specs()[1].id, "depth");
}
