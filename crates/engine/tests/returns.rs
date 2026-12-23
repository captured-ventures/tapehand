//! Bus inserts and effect returns through the offline renderer.

use tapehand_engine::denoise::{VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
use tapehand_engine::tapehand_core::AudioEffect;
use tapehand_engine::offline::{BufferSource, RenderError, Rendered, Renderer};
use tapehand_engine::params::{MeterBank, ParamBank};
use tapehand_engine::reverb::{self, Reverb, REVERB_PARAMS};
use tapehand_engine::{pan_gains, BusId, ChannelId, Command, GlideParam, InputMode, SendTap};

const FX: BusId = BusId(1);

fn tone(f: f64, amp: f64, n: usize) -> Vec<f32> { (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / 48_000.0).sin()) as f32).collect() }

/// `FX` on as a return at `gain`.
fn a_return(r: &mut Renderer, gain: f32) {
    for c in [Command::SetBusActive(FX, true), Command::SetBusReturn(FX, true), Command::SetBusDucked(FX, true), Command::SetBusGain(FX, gain)] { r.apply(c).unwrap(); }
}
fn send(r: &mut Renderer, ch: ChannelId, gain: f32, tap: SendTap) { r.apply(Command::SetSend { ch, bus: FX, gain, mute: gain == 0.0, tap }).unwrap(); }

struct Gain(f32);
impl AudioEffect for Gain {
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) { for v in l.iter_mut().chain(r) { *v *= self.0; } }
}

fn wet() -> Box<dyn AudioEffect> {
    let p = ParamBank::new(&REVERB_PARAMS);
    p.set(reverb::p::MIX, 100.0);
    Box::new(Reverb::new(p))
}

fn max_diff(a: &[f32], b: &[f32]) -> f32 { a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max) }

#[test]
fn a_return_adds_its_sends_to_the_mix_from_the_first_sample() {
    let x = tone(300.0, 0.2, 5000);
    let mix = |bus: bool, level: f32, chain: bool, setup: &dyn Fn(&mut Renderer, ChannelId)| -> Rendered {
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
        r.apply(Command::SetGain(a, 0.5)).unwrap();
        if bus {
            a_return(&mut r, 1.0);
            send(&mut r, a, level, SendTap::PostFader);
            if chain { r.apply(Command::InsertBusEffect(FX, 0, Box::new(Gain(3.0)))).unwrap(); }
        }
        setup(&mut r, a);
        r.render()
    };
    let none = |_: &mut Renderer, _: ChannelId| {};
    let dry = mix(false, 0.0, false, &none);
    let times = |k: f32| dry.left.iter().map(|v| v * k).collect::<Vec<f32>>();
    assert!(mix(true, 1.0, false, &none).left == times(2.0), "a send at 0 dB doubles the track, sample 0 included");
    assert!(max_diff(&mix(true, 0.5, true, &none).left, &times(2.5)) < 1e-6, "send level and inserts");
    assert!(max_diff(&mix(true, 1.0, true, &|r, _| r.apply(Command::SetBusEffectBypass(FX, 0, true)).unwrap()).left, &times(2.0)) < 1e-7, "bypassed");
    assert!(mix(true, 1.0, true, &|r, _| r.apply(Command::SetBusMute(FX, true)).unwrap()).left == dry.left, "a muted return is not heard");
    assert!(mix(true, 1.0, true, &|r, a| r.apply(Command::SetMute(a, true)).unwrap()).left.iter().all(|v| *v == 0.0), "a post-fader send is muted with its track");
    // the master covers the return: fader, mute, and the limiter
    assert!(max_diff(&mix(true, 1.0, false, &|r, _| r.apply(Command::MasterGain(0.25)).unwrap()).left, &times(0.5)) < 1e-6);
    assert!(mix(true, 1.0, true, &|r, _| r.apply(Command::MasterMute(true)).unwrap()).left.iter().all(|v| *v == 0.0));
    let loud = mix(true, 4.0, true, &|r, _| r.enable_limiter(-6.0).unwrap());
    assert!(loud.left[500..].iter().all(|v| v.abs() <= 0.502), "{}", loud.left.iter().fold(0.0f32, |m, v| m.max(v.abs())));
    // rendered on its own: only what comes back
    let own = mix(true, 1.0, true, &|r, _| r.set_output_bus(FX).unwrap());
    assert!(max_diff(&own.left, &times(3.0)) < 1e-6);
    // a pre-fader send ignores the fader but not the pan
    let pre = mix(true, 1.0, false, &|r, a| {
        send(r, a, 1.0, SendTap::PreFader);
        r.apply(Command::SetPan(a, 1.0)).unwrap();
        r.set_output_bus(FX).unwrap();
    });
    let (l, r) = pan_gains(1.0);
    assert!(max_diff(&pre.left, &times(2.0 * l)) < 1e-6 && max_diff(&pre.right, &times(2.0 * r)) < 1e-6, "{l} and {r}");
}

/// The music's return goes down with the music while the voice speaks; the voice's doesn't.
#[test]
fn ducked_tracks_are_ducked_on_the_return_and_voices_are_not() {
    let n = 96_000;
    let (music, voice) = (tone(500.0, 0.1, n), tone(1700.0, 0.2, n));
    let mix = |with_voice: bool, sends: [f32; 2]| {
        let mut r = Renderer::new();
        let m = r.add_track(BufferSource::mono(music.clone())).unwrap();
        let v = r.add_track(BufferSource::mono(voice.clone())).unwrap();
        r.apply(Command::SetMic(v, true)).unwrap();
        if !with_voice { r.set_mute(v, true).unwrap(); }
        a_return(&mut r, 1.0);
        send(&mut r, m, sends[0], SendTap::PostFader);
        send(&mut r, v, sends[1], SendTap::PostFader);
        r.render()
    };
    let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
    let sub = |a: &Rendered, b: &Rendered| a.left[48_000..].iter().zip(&b.left[48_000..]).map(|(x, y)| x - y).collect::<Vec<f32>>();
    let none = mix(true, [0.0, 0.0]);
    let music_back = sub(&mix(true, [1.0, 0.0]), &none);
    let voice_back = sub(&mix(true, [0.0, 1.0]), &none);
    let plain = mix(false, [0.0, 0.0]);
    let down = 20.0 * (rms(&music_back) / rms(&plain.left[48_000..])).log10();
    assert!(down < -6.0, "the music comes back {down} dB");
    // exactly as far down as in the main mix
    let in_mix: Vec<f32> = none.left[48_000..].iter().zip(&voice[48_000..]).map(|(x, v)| x - v).collect();
    assert!(max_diff(&music_back, &in_mix) < 1e-5);
    assert!(max_diff(&voice_back, &voice[48_000..]) < 1e-5, "the voice comes back as it is");
}

#[test]
fn latency_is_compensated_on_tracks_and_refused_on_buses() {
    let clean = || Box::new(VoiceClean::new(ParamBank::new(&DENOISE_PARAMS), MeterBank::new(&DENOISE_METERS)));
    let mut r = Renderer::new();
    let a = r.add_track(BufferSource::mono(tone(300.0, 0.2, 9600))).unwrap();
    let b = r.add_track(BufferSource::mono(vec![0.0; 9600])).unwrap();
    a_return(&mut r, 1.0);
    send(&mut r, a, 1.0, SendTap::PostFader);
    send(&mut r, b, 0.0, SendTap::PostFader);
    assert_eq!(r.apply(Command::InsertBusEffect(FX, 0, clean())), Err(RenderError::BusLatency));
    // another track's latency moves neither the track nor its return
    r.apply(Command::InsertEffect(b, 0, clean())).unwrap();
    let out = r.render();
    assert!(r.latency() > 0);
    let want: Vec<f32> = tone(300.0, 0.2, 9600).iter().map(|v| v * 2.0).collect();
    assert!(max_diff(&out.left, &want) < 1e-6);
    // the main mix has no insert chain
    assert_eq!(r.apply(Command::InsertBusEffect(BusId::STREAM, 0, Box::new(Gain(1.0)))), Err(RenderError::Rejected));
}

/// A reverb on a return, with everything around it moving: the same however the blocks fall.
#[test]
fn returns_are_split_invariant() {
    let render = |splits: &[usize]| {
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(tone(300.0, 0.3, 48_000))).unwrap();
        let quiet = r.add_track(BufferSource::mono(vec![0.0; 100])).unwrap();
        a_return(&mut r, 0.5);
        send(&mut r, a, 0.7, SendTap::PostFader);
        send(&mut r, quiet, 0.0, SendTap::PostFader);
        r.apply(Command::InsertBusEffect(FX, 0, wet())).unwrap();
        r.set_tail(24_000).unwrap();
        r.schedule(10_000, Command::Glide { ch: a, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.2, frames: 5000 }).unwrap();
        r.schedule(30_000, Command::SetMute(a, true)).unwrap();
        for s in splits { r.schedule(*s, Command::SetInputMode(quiet, InputMode::Stereo)).unwrap(); }
        r.render()
    };
    let whole = render(&[]);
    assert!(whole == render(&[1, 479, 5000, 10_001, 29_999, 47_123, 60_000]));
    let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
    assert!(rms(&whole.left[31_000..33_000]) > 0.005, "the reverb rings on after the track is muted");
}
