//! Offline renderer, Stage 3: sample-accurate scheduled commands (blocks split at the command),
//! latency compensation (inserts and the loudness master's limiter), the render tail, and
//! run-to-run bit identity of all of it. Every signal is generated here.

use tapehand_engine::tapehand_core::{db_to_gain, AudioEffect, BLOCK_FRAMES, SAMPLE_RATE};
use tapehand_engine::offline::{BufferSource, RenderError, Renderer};
use tapehand_engine::{pan_gains, BusId, ChannelId, Command, GlideParam};

/// `frames` of a sine at `f` Hz with peak `a` (computed in f64, rounded once to f32).
fn sine(f: f64, a: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|n| (a * (2.0 * std::f64::consts::PI * f * n as f64 / SAMPLE_RATE as f64).sin()) as f32)
        .collect()
}
fn bits(x: &[f32]) -> Vec<u32> { x.iter().map(|v| v.to_bits()).collect() }

/// About 1.3 s with a partial last block.
const FRAMES: usize = 62_411;

/// A test insert: a pure delay of `d` samples that reports `d` as its latency (or `report`).
struct DelayFx {
    l: Vec<f32>,
    r: Vec<f32>,
    w: usize,
    report: u32,
}
impl DelayFx {
    fn new(d: usize, report: u32) -> Self { Self { l: vec![0.0; d], r: vec![0.0; d], w: 0, report } }
}
impl AudioEffect for DelayFx {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.l.is_empty() { return; }
        for (a, b) in left.iter_mut().zip(right.iter_mut()) {
            let (x, y) = (self.l[self.w], self.r[self.w]);
            self.l[self.w] = *a;
            self.r[self.w] = *b;
            *a = x;
            *b = y;
            self.w = (self.w + 1) % self.l.len();
        }
    }
    fn latency_samples(&self) -> u32 { self.report }
}

/// A stateful insert (one-pole low-pass), so a wrong block split would show in its output.
struct OnePole {
    z: [f32; 2],
}
impl AudioEffect for OnePole {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (c, x) in [left, right].into_iter().enumerate() {
            for v in x.iter_mut() {
                self.z[c] += 0.05 * (*v - self.z[c]);
                *v = self.z[c];
            }
        }
    }
}

fn one_track(x: &[f32], pan: f32) -> (Renderer, ChannelId) {
    let mut r = Renderer::new();
    let ch = r.add_track(BufferSource::mono(x.to_vec())).unwrap();
    r.set_pan(ch, pan).unwrap();
    (r, ch)
}

#[test]
fn scheduled_mute_silences_exactly_from_its_frame() {
    let x = sine(997.0, 0.5, FRAMES);
    let (mut plain, _) = one_track(&x, 0.0);
    let reference = plain.render();
    // N is mid-block (not on the 480 grid), also mid-cycle of the tone
    for n in [7usize, 480, 12_345, FRAMES - 1] {
        let (mut r, ch) = one_track(&x, 0.0);
        r.schedule(n, Command::SetMute(ch, true)).unwrap();
        let out = r.render();
        assert_eq!(out.frames(), FRAMES);
        assert_eq!(bits(&out.left[..n]), bits(&reference.left[..n]), "N={n}: untouched before N");
        assert_eq!(bits(&out.right[..n]), bits(&reference.right[..n]), "N={n}: untouched before N");
        assert!(out.left[n..].iter().chain(&out.right[n..]).all(|v| *v == 0.0), "N={n}: silent from N on");
        assert!(out.left[n - 1] != 0.0, "N={n}: the sample before N still plays");
    }
    // unmute at a later frame: audible again from exactly that frame, with the same samples
    let (mut r, ch) = one_track(&x, 0.0);
    r.schedule(1000, Command::SetMute(ch, true)).unwrap();
    r.schedule(3333, Command::SetMute(ch, false)).unwrap();
    let out = r.render();
    assert!(out.left[1000..3333].iter().all(|v| *v == 0.0));
    assert_eq!(bits(&out.left[3333..]), bits(&reference.left[3333..]));
}

#[test]
fn scheduled_gain_and_pan_are_steps_at_their_frame() {
    let x = sine(440.0, 0.4, FRAMES);
    let (mut r, ch) = one_track(&x, 0.0);
    let g = db_to_gain(-6.0);
    r.schedule(5_001, Command::SetGain(ch, g)).unwrap();
    r.schedule(20_000, Command::SetPan(ch, -0.5)).unwrap();
    let out = r.render();
    let (cl, cr) = pan_gains(0.0);
    let (pl, pr) = pan_gains(-0.5);
    for i in 0..FRAMES {
        let (wl, wr) = if i < 5_001 { (x[i] * cl, x[i] * cr) } else if i < 20_000 { (x[i] * (g * cl), x[i] * (g * cr)) } else { (x[i] * (g * pl), x[i] * (g * pr)) };
        assert_eq!(out.left[i].to_bits(), (0.0 + wl).to_bits(), "L[{i}]");
        assert_eq!(out.right[i].to_bits(), (0.0 + wr).to_bits(), "R[{i}]");
    }
}

#[test]
fn scheduled_glide_lands_exactly_on_its_target() {
    let x = vec![0.5f32; FRAMES];
    let (n, f) = (1_234usize, 7_000u32);
    let target = db_to_gain(-12.0);
    let (mut r, ch) = one_track(&x, 1.0); // hard right: R = x * gain exactly (pan gain 1)
    r.schedule(n, Command::Glide { ch, bus: BusId::STREAM, param: GlideParam::Gain, target, frames: f }).unwrap();
    let out = r.render();
    let (_, pr) = pan_gains(1.0);
    assert_eq!(pr, 1.0);
    let end = n + f as usize - 1; // the glide's last (F-th) step
    assert!(out.right[..n].iter().all(|v| *v == 0.5), "unity before the glide starts");
    assert!(out.right[n] < 0.5, "first glide step at N");
    assert_eq!(out.right[end], 0.5 * target, "on target at N + F - 1");
    assert!(out.right[end - 1] > 0.5 * target, "not before");
    assert!(out.right[end..].iter().all(|v| *v == 0.5 * target), "and stays there");
    assert!(out.right[n..=end].windows(2).all(|w| w[1] <= w[0]), "monotonic");
    // a pan glide, too: lands on hard left at its last step
    let (mut r, ch) = one_track(&x, 0.0);
    r.schedule(999, Command::Glide { ch, bus: BusId::STREAM, param: GlideParam::Pan, target: -1.0, frames: 3_000 }).unwrap();
    let out = r.render();
    let (hl, hr) = pan_gains(-1.0);
    assert_eq!(out.left[999 + 2_999].to_bits(), (0.0 + 0.5 * hl).to_bits());
    assert_eq!(out.right[999 + 2_999].to_bits(), (0.0 + 0.5 * hr).to_bits());
    assert_ne!(out.right[999 + 2_998].to_bits(), (0.0 + 0.5 * hr).to_bits());
}

/// Splitting blocks must not change the audio by itself: with only no-op commands scheduled at
/// odd frames, a render through a stateful insert and the keyed ducker is bit-identical to the
/// unsplit one.
#[test]
fn block_splits_alone_change_nothing() {
    let voice = sine(220.0, 0.5, FRAMES);
    let bed = sine(1_000.0, 0.3, FRAMES - 3_000);
    let build = |splits: &[usize]| {
        let mut r = Renderer::new();
        let v = r.add_track(BufferSource::mono(voice.clone())).unwrap();
        let b = r.add_track(BufferSource::stereo(bed.clone(), bed.iter().map(|s| -s).collect()).unwrap()).unwrap();
        r.apply(Command::SetMic(v, true)).unwrap(); // the voice keys the ducker; the bed is ducked
        r.apply(Command::InsertEffect(b, 0, Box::new(OnePole { z: [0.0; 2] }))).unwrap();
        r.set_gain_db(b, -2.0).unwrap();
        r.set_pan(b, 0.3).unwrap();
        for &at in splits { r.schedule(at, Command::SetGain(b, db_to_gain(-2.0))).unwrap(); }
        let mut sizes = Vec::new();
        let mut out = tapehand_engine::offline::Rendered::default();
        while let Some((l, rr)) = r.render_block() {
            sizes.push(l.len());
            out.left.extend_from_slice(l);
            out.right.extend_from_slice(rr);
        }
        (out, sizes)
    };
    let (whole, sizes0) = build(&[]);
    assert!(sizes0[..sizes0.len() - 1].iter().all(|n| *n == BLOCK_FRAMES));
    let splits = [1usize, 2, 479, 481, 1_000, 1_001, 7_777, 30_000, FRAMES - 2];
    let (split, sizes) = build(&splits);
    assert!(sizes.len() > sizes0.len() + 5, "the blocks really were split: {} vs {}", sizes.len(), sizes0.len());
    assert!(sizes.iter().all(|n| (1..=BLOCK_FRAMES).contains(n)));
    // the grid holds: a split only divides the block it falls in
    let mut pos = 0usize;
    for n in &sizes {
        assert!(pos / BLOCK_FRAMES == (pos + n - 1) / BLOCK_FRAMES, "block [{pos}, {}) crosses the grid", pos + n);
        pos += n;
    }
    assert_eq!(bits(&whole.left), bits(&split.left));
    assert_eq!(bits(&whole.right), bits(&split.right));
    // the ducker really worked on the bed (otherwise this proves less)
    let (mut nodk, _) = {
        let mut r = Renderer::new();
        r.add_track(BufferSource::mono(voice.clone())).unwrap();
        let b = r.add_track(BufferSource::stereo(bed.clone(), bed.iter().map(|s| -s).collect()).unwrap()).unwrap();
        r.apply(Command::InsertEffect(b, 0, Box::new(OnePole { z: [0.0; 2] }))).unwrap();
        r.set_gain_db(b, -2.0).unwrap();
        r.set_pan(b, 0.3).unwrap();
        (r, b)
    };
    assert_ne!(bits(&nodk.render().left), bits(&whole.left), "the key ducked the bed");
}

/// A track behind an insert reporting latency D lines up sample-exactly with an undelayed one,
/// the output starts at the sources' sample 0 and is as long as the longest source.
#[test]
fn latency_compensation_aligns_tracks_sample_exactly() {
    let x = sine(1_234.5, 0.3, FRAMES);
    for d in [1usize, 37, 480, 1_500] {
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
        let b = r.add_track(BufferSource::mono(x.clone())).unwrap();
        r.apply(Command::InsertEffect(a, 0, Box::new(DelayFx::new(d, d as u32)))).unwrap();
        r.set_pan(a, -1.0).unwrap(); // delayed track: L only
        r.set_pan(b, 1.0).unwrap(); // undelayed track: R only
        let out = r.render();
        assert_eq!(r.latency(), d);
        assert_eq!(out.frames(), FRAMES, "d={d}: nothing cut, nothing added");
        let (want_l, want_r) = hard_lr(&x, &x);
        assert_eq!(bits(&out.left), bits(&want_l), "d={d}: L (delayed + compensated) is the source at sample 0");
        assert_eq!(bits(&out.right), bits(&want_r), "d={d}: R (undelayed) likewise: the tracks line up sample-exactly");
    }
    // two latent tracks of different latency line up with each other and the plain one
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
    let b = r.add_track(BufferSource::mono(x.clone())).unwrap();
    r.apply(Command::InsertEffect(a, 0, Box::new(DelayFx::new(100, 100)))).unwrap();
    r.apply(Command::InsertEffect(a, 1, Box::new(DelayFx::new(23, 23)))).unwrap();
    r.apply(Command::InsertEffect(b, 0, Box::new(DelayFx::new(700, 700)))).unwrap();
    r.set_pan(a, -1.0).unwrap();
    r.set_pan(b, 1.0).unwrap();
    let out = r.render();
    assert_eq!(r.latency(), 700, "the longest chain");
    let (want_l, want_r) = hard_lr(&x, &x);
    assert_eq!(bits(&out.left), bits(&want_l));
    assert_eq!(bits(&out.right), bits(&want_r));
}

/// The exact mix of track `a` panned hard left and track `b` hard right, summed in track order.
/// Hard left gives R exactly 0, but hard right leaves L at about -6.2e-8 on the reference
/// platform (see `pan_gains`), so b leaks a trace into L; computed here with the same f32 ops.
fn hard_lr(a: &[f32], b: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let ((al, ar), (bl, br)) = (pan_gains(-1.0), pan_gains(1.0));
    assert_eq!((al, ar, br), (1.0, 0.0, 1.0));
    let l = a.iter().zip(b).map(|(x, y)| (0.0 + x * al) + y * bl).collect();
    let r = a.iter().zip(b).map(|(x, y)| (0.0 + x * ar) + y * br).collect();
    (l, r)
}

/// An insert that delays without reporting it is not compensated: its end falls past the
/// render, and a tail brings it back. With compensation the tail is only for ringing effects.
#[test]
fn tail_renders_past_the_longest_source() {
    let x = sine(500.0, 0.3, 10_000);
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
    r.apply(Command::InsertEffect(a, 0, Box::new(DelayFx::new(250, 0)))).unwrap();
    r.set_pan(a, 1.0).unwrap();
    r.set_tail(250).unwrap();
    assert_eq!(r.frames(), 10_250);
    let out = r.render();
    assert_eq!(out.frames(), 10_250);
    assert!(out.right[..250].iter().all(|v| *v == 0.0));
    assert_eq!(bits(&out.right[250..]), bits(&x), "the whole delayed source, nothing cut");
    assert_eq!(r.set_tail(5), Err(RenderError::AlreadyStarted));
}

/// The loudness master's true-peak limiter delays the master by LIM_LATENCY; compensated, an
/// impulse stays where it was and the render keeps its length.
#[test]
fn limiter_latency_is_compensated() {
    let mut x = vec![0.0f32; 20_000];
    x[5_000] = 0.25;
    x[12_345] = -0.25;
    let mut r = Renderer::new();
    let ch = r.add_track(BufferSource::mono(x.clone())).unwrap();
    r.set_pan(ch, 1.0).unwrap();
    r.enable_limiter(-1.0).unwrap();
    let out = r.render();
    assert_eq!(r.latency(), tapehand_engine::loudness::LIM_LATENCY);
    assert_eq!(out.frames(), x.len());
    let argmax = |v: &[f32], from: usize, to: usize| (from..to).max_by(|&i, &j| v[i].abs().total_cmp(&v[j].abs())).unwrap();
    assert_eq!(argmax(&out.right, 0, 10_000), 5_000, "impulse in place");
    assert_eq!(argmax(&out.right, 10_000, 20_000), 12_345, "impulse in place");
    // a loud tone: the limiter acts (peaks at or under the ceiling) and stays aligned
    let y = sine(1_000.0, 0.99, 30_000);
    let mut r = Renderer::new();
    let ch = r.add_track(BufferSource::mono(y.clone())).unwrap();
    r.set_pan(ch, 1.0).unwrap();
    r.enable_limiter(-6.0).unwrap();
    let out = r.render();
    let pk = out.right[10_000..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(pk <= db_to_gain(-6.0) * 1.001, "limited to the ceiling: {pk}");
    // zero crossings line up with the source (rising crossings of a 1 kHz tone: every 48 samples)
    let xing = |v: &[f32]| (20_001..20_100).find(|&i| v[i - 1] < 0.0 && v[i] >= 0.0).unwrap();
    assert_eq!(xing(&out.right), xing(&y));
}

/// Automation is in output time: on a latent track, a scheduled mute still lands on the exact
/// output sample, and a glide still lands exactly.
#[test]
fn scheduling_and_latency_together() {
    let x = sine(997.0, 0.5, FRAMES);
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
    let b = r.add_track(BufferSource::mono(x.clone())).unwrap();
    r.apply(Command::InsertEffect(a, 0, Box::new(DelayFx::new(333, 333)))).unwrap();
    r.set_pan(a, -1.0).unwrap();
    r.set_pan(b, 1.0).unwrap();
    r.enable_limiter(0.0).unwrap(); // -6 dBFS signal: the limiter never acts, only delays
    r.schedule(10_007, Command::SetMute(a, true)).unwrap();
    r.schedule(10_007, Command::SetMute(b, true)).unwrap();
    r.schedule(20_000, Command::SetMute(a, false)).unwrap();
    r.schedule(20_000, Command::Glide { ch: b, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.5, frames: 100 }).unwrap();
    r.schedule(20_000, Command::SetMute(b, false)).unwrap();
    let out = r.render();
    assert_eq!(r.latency(), 333 + tapehand_engine::loudness::LIM_LATENCY);
    assert_eq!(out.frames(), FRAMES);
    let (want_l, want_r) = hard_lr(&x, &x);
    assert_eq!(bits(&out.left[..10_007]), bits(&want_l[..10_007]));
    assert_eq!(bits(&out.right[..10_007]), bits(&want_r[..10_007]));
    assert!(out.left[10_007..20_000].iter().chain(&out.right[10_007..20_000]).all(|v| *v == 0.0), "both muted from exactly 10_007");
    let half: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
    let (gl, gr) = hard_lr(&x, &half);
    assert_eq!(out.right[20_099], gr[20_099], "glide on target at its last step");
    assert_ne!(out.right[20_098], gr[20_098]);
    assert_eq!(bits(&out.right[20_099..]), bits(&gr[20_099..]));
    assert_eq!(bits(&out.left[20_099..]), bits(&gl[20_099..]), "a unmuted at exactly 20_000 (L carries a)");
    assert!((20_000..20_099).all(|i| (out.left[i] - x[i]).abs() <= 1e-6 * x[i].abs().max(1e-3)), "a plays from 20_000");
}

#[test]
fn schedule_errors() {
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(vec![0.1; 5_000])).unwrap();
    assert_eq!(r.schedule(10, Command::SetMute(ChannelId(99), true)), Err(RenderError::UnknownChannel));
    let (_p, c) = tapehand_engine::tapehand_core::stereo_ring(16);
    assert_eq!(r.schedule(10, Command::SetInput(a, Some(c))), Err(RenderError::RingInput));
    r.schedule(2_000, Command::SetMute(a, true)).unwrap();
    // render two blocks; then frame 100 is in the past, 2_000 is not
    r.render_block().unwrap();
    r.render_block().unwrap();
    assert_eq!(r.schedule(100, Command::SetMute(a, false)), Err(RenderError::InThePast));
    r.schedule(4_000, Command::SetMute(a, false)).unwrap();
    let rest = r.render();
    let base = 2 * BLOCK_FRAMES;
    assert!(rest.left[2_000 - base..4_000 - base].iter().all(|v| *v == 0.0));
    assert!(rest.left[4_000 - base..].iter().all(|v| *v != 0.0));
    assert_eq!(r.enable_limiter(-1.0), Err(RenderError::AlreadyStarted));
}

#[test]
fn scheduled_latency_renders_are_bit_identical_across_runs() {
    let run = || {
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(sine(997.0, 0.8, FRAMES))).unwrap();
        let b = r.add_track(BufferSource::mono(sine(61.0, 0.7, FRAMES / 2))).unwrap();
        r.apply(Command::InsertEffect(a, 0, Box::new(DelayFx::new(99, 99)))).unwrap();
        r.apply(Command::InsertEffect(b, 0, Box::new(OnePole { z: [0.0; 2] }))).unwrap();
        r.set_gain_db(a, 2.0).unwrap();
        r.enable_limiter(-1.0).unwrap();
        r.set_tail(1_000).unwrap();
        for k in 0..40usize {
            r.schedule(k * 1_517 + 3, Command::SetPan(b, ((k % 7) as f32 - 3.0) / 3.0)).unwrap();
            r.schedule(k * 1_499 + 11, Command::Glide { ch: a, bus: BusId::STREAM, param: GlideParam::Gain, target: db_to_gain(-((k % 5) as f32)), frames: 700 }).unwrap();
        }
        r.render()
    };
    let (x, y) = (run(), run());
    assert_eq!(x.frames(), FRAMES + 1_000);
    assert_eq!(bits(&x.left), bits(&y.left));
    assert_eq!(bits(&x.right), bits(&y.right));
}

/// Without scheduled commands every block an insert sees is a whole BLOCK_FRAMES block, the last
/// one included (frame-based inserts such as Voice Clean rely on it), also with latency
/// compensation shifting the render; a scheduled command splits exactly one block.
#[test]
fn inserts_see_whole_blocks_unless_a_command_splits_one() {
    use std::sync::{Arc, Mutex};
    struct Spy(Arc<Mutex<Vec<usize>>>);
    impl AudioEffect for Spy {
        fn process(&mut self, l: &mut [f32], _r: &mut [f32]) { self.0.lock().unwrap().push(l.len()); }
        fn latency_samples(&self) -> u32 { 0 }
    }
    let run = |sched: Option<usize>| {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(vec![0.1; 2 * BLOCK_FRAMES + 7])).unwrap();
        let b = r.add_track(BufferSource::mono(vec![0.1; 500])).unwrap();
        r.apply(Command::InsertEffect(a, 0, Box::new(Spy(seen.clone())))).unwrap();
        r.apply(Command::InsertEffect(b, 0, Box::new(DelayFx::new(77, 77)))).unwrap();
        if let Some(at) = sched { r.schedule(at, Command::SetPan(a, 0.5)).unwrap(); }
        let out = r.render();
        assert_eq!(out.frames(), 2 * BLOCK_FRAMES + 7);
        let v = seen.lock().unwrap().clone();
        v
    };
    let whole = run(None);
    assert!(whole.iter().all(|n| *n == BLOCK_FRAMES), "{whole:?}");
    assert_eq!(whole.len(), 3, "(2*480 + 7 + 77 latency) frames in three whole blocks");
    let split = run(Some(100));
    // frame 100 of the output is engine frame 177 (77 of latency): [0,177) [177,480) then whole
    assert_eq!(split, [177, BLOCK_FRAMES - 177, BLOCK_FRAMES, BLOCK_FRAMES]);
}

// ---- review fixes -----------------------------------------------------------------------

fn max_dev(y: &[f32], x: &[f32], k: f32) -> (f32, usize) {
    y.iter().zip(x).enumerate().fold((0.0f32, 0usize), |m, (i, (a, b))| {
        let d = (a - b * k).abs();
        if d > m.0 { (d, i) } else { m }
    })
}

/// Un-bypassing a latent insert pre-rolls it for its full latency in frames, so it fades back
/// in with current audio in its buffers even when a scheduled command splits the block (the
/// pre-roll used to count blocks: a split block pre-rolled less than the latency).
#[test]
fn unbypass_preroll_covers_the_latency_when_blocks_split() {
    let x = sine(311.0, 0.5, 20_000);
    let centre = pan_gains(0.0).0;
    // on the grid (engine frame 6240 = 13 * 480), and two mid-block frames
    for at in [5_240usize, 5_000, 5_239, 5_100] {
        let (mut r, ch) = one_track(&x, 0.0);
        r.apply(Command::InsertEffect(ch, 0, Box::new(DelayFx::new(1000, 1000)))).unwrap();
        r.apply(Command::SetEffectBypass(ch, 0, true)).unwrap();
        r.schedule(at, Command::SetEffectBypass(ch, 0, false)).unwrap();
        let out = r.render();
        assert_eq!(r.latency(), 1000);
        let (d, i) = max_dev(&out.right, &x, centre);
        assert!(d < 1e-6, "un-bypass at {at}: output strays from the source by {d} at {i}");
    }
}

/// A bypassed insert reporting more than MAX_BYPASS_DELAY (4096) is compensated by what its
/// bypass line delays (4096), not by its report: the track still renders sample-aligned.
#[test]
fn bypassed_insert_is_compensated_by_its_bypass_delay() {
    let x = sine(523.0, 0.5, 20_000);
    let (mut plain, _) = one_track(&x, 0.0);
    let reference = plain.render();
    for lat in [100usize, 4096, 5000, 9000] {
        let (mut r, ch) = one_track(&x, 0.0);
        r.apply(Command::InsertEffect(ch, 0, Box::new(DelayFx::new(lat, lat as u32)))).unwrap();
        r.apply(Command::SetEffectBypass(ch, 0, true)).unwrap();
        let out = r.render();
        assert_eq!(r.latency(), lat.min(4096), "latency {lat}");
        assert_eq!(bits(&out.left), bits(&reference.left), "latency {lat}");
        assert_eq!(bits(&out.right), bits(&reference.right), "latency {lat}");
    }
}

/// With the limiter on, blocks split by scheduled no-op commands render bit-identically to the
/// unsplit render: the AUTO release no longer sees the split.
#[test]
fn limiter_release_ignores_block_splits() {
    let x: Vec<f32> = (0..96_000).map(|i| (i as f32 * 0.013).sin() * if i % 9000 < 3000 { 0.95 } else { 0.2 }).collect();
    let render = |splits: bool| {
        let (mut r, ch) = one_track(&x, 0.0);
        r.enable_limiter(-6.0).unwrap();
        if splits {
            for k in 0..40 { r.schedule(1_000 + k * 1_237, Command::SetPan(ch, 0.0)).unwrap(); }
        }
        r.render()
    };
    let (a, b) = (render(false), render(true));
    assert!(a.left.iter().any(|v| v.abs() < 0.9 * 0.95) && a.left.iter().any(|v| *v != 0.0));
    assert_eq!(bits(&a.left), bits(&b.left));
    assert_eq!(bits(&a.right), bits(&b.right));
}

/// `at` plus the latency overflowing usize is rejected (it used to wrap and fire at once), and a
/// command that only overflows once a later insert raises the latency is never applied.
#[test]
fn schedule_overflow_is_rejected() {
    let x = sine(440.0, 0.5, 5_000);
    let (mut plain, _) = one_track(&x, 0.0);
    let reference = plain.render();

    let (mut r, ch) = one_track(&x, 0.0);
    r.apply(Command::InsertEffect(ch, 0, Box::new(DelayFx::new(100, 100)))).unwrap();
    assert_eq!(r.schedule(usize::MAX, Command::SetMute(ch, true)), Err(RenderError::OutOfRange));
    assert_eq!(r.schedule(usize::MAX - 99, Command::SetMute(ch, true)), Err(RenderError::OutOfRange));
    r.schedule(usize::MAX - 100, Command::SetMute(ch, true)).unwrap(); // fits: never reached
    let mut out = r.render_block().map(|(l, _)| l.to_vec()).unwrap();
    assert_eq!(r.schedule(usize::MAX - 50, Command::SetMute(ch, true)), Err(RenderError::OutOfRange));
    while let Some((l, _)) = r.render_block() { out.extend_from_slice(l); }
    assert_eq!(bits(&out), bits(&reference.left));

    // scheduled while the latency was 0; an insert added afterwards makes `at + 100` overflow
    let (mut r, ch) = one_track(&x, 0.0);
    r.schedule(usize::MAX - 50, Command::SetMute(ch, true)).unwrap();
    r.apply(Command::InsertEffect(ch, 0, Box::new(DelayFx::new(100, 100)))).unwrap();
    let out = r.render();
    assert_eq!(bits(&out.left), bits(&reference.left));
}

fn voice_clean(enable: bool) -> Box<tapehand_engine::denoise::VoiceClean> {
    use tapehand_engine::denoise::{p, VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
    use tapehand_engine::params::{MeterBank, ParamBank};
    let pb = ParamBank::new(&DENOISE_PARAMS);
    pb.set(p::ENABLE, if enable { 1.0 } else { 0.0 });
    Box::new(VoiceClean::new(pb, MeterBank::new(&DENOISE_METERS)))
}

/// Voice Clean with blocks split by scheduled commands: the renderer puts it in its
/// variable-block mode (constant 960-sample latency, compensated), so splits change nothing and
/// the track stays sample-aligned (it used to pad once and drift 480 samples late).
#[test]
fn voice_clean_keeps_its_timing_when_blocks_split() {
    let x: Vec<f32> = sine(180.0, 0.4, 48_000).iter().zip(sine(2_300.0, 0.05, 48_000)).map(|(a, b)| a + b).collect();
    let render = |enable: bool, splits: bool| {
        let (mut r, ch) = one_track(&x, -1.0);
        let other = r.add_track(BufferSource::mono(x.clone())).unwrap();
        r.set_pan(other, 1.0).unwrap();
        r.apply(Command::InsertEffect(ch, 0, voice_clean(enable))).unwrap();
        if splits {
            for at in [100usize, 1_000, 1_001, 7_777, 20_000, 33_333] {
                r.schedule(at, Command::SetPan(ch, -1.0)).unwrap();
            }
        }
        let out = r.render();
        assert_eq!(r.latency(), 960);
        out
    };
    // ENABLE on: split and unsplit renders are bit-identical
    let (a, b) = (render(true, false), render(true, true));
    assert!(a.left.iter().any(|v| v.abs() > 0.1), "Voice Clean passes the tone");
    assert_eq!(bits(&a.left), bits(&b.left));
    assert_eq!(bits(&a.right), bits(&b.right));
    // ENABLE off (dry through the same frame path): sample-aligned with the plain track
    let out = render(false, true);
    let (el, _) = hard_lr(&x, &x);
    let (d, i) = max_dev(&out.left, &el, 1.0);
    assert!(d < 1e-6, "disabled Voice Clean track strays from the plain one by {d} at {i}");
}
