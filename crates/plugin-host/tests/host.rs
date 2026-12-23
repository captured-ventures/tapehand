//! `tapeh-plugin-host` with the test plugin, over the real protocol. What both formats do is
//! tested with both. The CLAP plugins check their host too: they fail when it breaks a rule.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{built, CLAP_GAIN, CLAP_MONO, CLAP_SYNTH, GAIN, MONO, SYNTH};
use tapehand_plugins::proto::{value_at, Loaded, Param, Reply, Request};
use tapehand_plugins::{preset, Error, Format, Host};

const GAIN_P: u32 = 48;
const LOOKAHEAD: u32 = 7;
const FAULT: u32 = 1000;

fn start() -> Host { Host::start(&built().host, "Tapeh Test").unwrap() }

fn load(class: &str, preset: Option<PathBuf>, params: &[(u32, f64)]) -> Result<(Host, Loaded), Error> {
    let mut h = start();
    let file = if class.starts_with("org.") { &built().clap } else { &built().bundle };
    let l = h.load(&Request::Load { file: file.clone(), class: class.into(), sample_rate: 48_000, max_block: 480, preset, params: params.to_vec() })?;
    Ok((h, l))
}

fn gain(f: Format) -> &'static str { match f { Format::Vst3 => GAIN, Format::Clap => CLAP_GAIN } }

/// The value of the gain plugin's parameter at a position.
fn at(f: Format, id: u32, x: f64) -> (u32, f64) {
    let (min, max, whole) = match (f, id) { (Format::Vst3, _) => (0.0, 1.0, false), (_, GAIN_P) => (-20.0, 20.0, false), (_, LOOKAHEAD) => (0.0, 1000.0, false), _ => (0.0, 5.0, true) };
    (id, value_at(min, max, whole, x))
}

/// A ramp through the plugin in blocks of different sizes.
fn through(h: &mut Host, n: usize) -> Result<(Vec<f32>, Vec<f32>), Error> {
    let (mut l, mut r) = input(n);
    let (mut at, mut size) = (0, 480);
    while at < n {
        let to = (at + size).min(n);
        h.process(&mut l[at..to], &mut r[at..to])?;
        at = to;
        size = if size == 480 { 77 } else { 480 };
    }
    Ok((l, r))
}
fn input(n: usize) -> (Vec<f32>, Vec<f32>) { ((0..n).map(|i| (i + 1) as f32 * 1e-4).collect(), (0..n).map(|i| (i + 1) as f32 * -5e-5).collect()) }

fn params(h: &mut Host) -> Vec<Param> {
    match h.ask(&Request::Params).unwrap() { Reply::Params { params } => params, r => panic!("{r:?}") }
}

fn state(gain: f64, lookahead: f64) -> Vec<u8> { [gain, lookahead, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect() }

/// A preset of the gain plugin.
fn a_preset(f: Format, gain: f64, lookahead: f64) -> Vec<u8> {
    match f { Format::Vst3 => preset::write(GAIN, &state(gain, lookahead), Some(b"")), Format::Clap => state(at(f, GAIN_P, gain).1, at(f, LOOKAHEAD, lookahead).1) }
}

fn temp(name: &str, bytes: &[u8]) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-{name}", std::process::id()));
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn what_is_in_a_file() {
    let found = tapehand_plugins::read(&built().host, &built().bundle).unwrap();
    let c: Vec<_> = found.iter().map(|p| (p.class.id.as_str(), p.class.name.as_str(), p.class.vendor.as_str(), p.class.version.as_str(), p.class.categories.as_str())).collect();
    // the ids read the same on every system; the controller class is not a plugin
    assert_eq!(c, [
        (GAIN, "Tapeh Test Gain", "tapehand", "1.2.3", "Fx|Dynamics"),
        (MONO, "Tapeh Test Mono", "tapehand", "1.2.3", "Fx|Mono"),
        (SYNTH, "Tapeh Test Synth", "tapehand", "1.2.3", "Instrument|Synth"),
    ]);
    let found = tapehand_plugins::read(&built().host, &built().clap).unwrap();
    let c: Vec<_> = found.iter().map(|p| (p.format, p.class.id.as_str(), p.class.name.as_str(), p.class.vendor.as_str(), p.class.version.as_str(), p.class.categories.as_str())).collect();
    assert_eq!(c, [
        (Format::Clap, CLAP_GAIN, "Tapeh Test Gain", "tapehand", "1.2.3", "audio-effect|compressor|stereo"),
        (Format::Clap, CLAP_MONO, "Tapeh Test Mono", "tapehand", "1.2.3", "audio-effect|mono"),
        (Format::Clap, CLAP_SYNTH, "Tapeh Test Synth", "tapehand", "1.2.3", "instrument"),
    ]);
}

#[test]
fn files_that_are_no_plugin() {
    let host = &built().host;
    let junk = temp("junk.vst3", b"not a library");
    let e = tapehand_plugins::read(host, &junk).unwrap_err().0;
    assert!(e.contains("cannot load"), "{e}");
    // a bundle for another system says which it is for
    let other = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-other.vst3", std::process::id()));
    let system = if cfg!(target_os = "macos") { "x86_64-win" } else { "MacOS" };
    std::fs::create_dir_all(other.join("Contents").join(system)).unwrap();
    std::fs::create_dir_all(other.join("Contents/Resources")).unwrap();
    let e = tapehand_plugins::read(host, &other).unwrap_err().0;
    assert!(e.contains("not for this system") && e.contains(&format!("only {system})")), "{e}");
    // reading them all goes on past the bad ones
    let (found, bad) = tapehand_plugins::read_all(host, &[junk.clone(), built().bundle.clone(), other.clone()]);
    assert_eq!((found.len(), bad.len()), (3, 2));
    assert_eq!((&bad[0].file, &bad[1].file), (&junk, &other));
    assert!(bad[0].why.starts_with("cannot load ") && bad[1].why.starts_with("it is not for this system"), "{bad:?}");

    let e = tapehand_plugins::read(host, &temp("junk.clap", b"not a library")).unwrap_err().0;
    assert!(e.contains("cannot load"), "{e}");
    let mac = other.with_extension("clap");
    std::fs::create_dir_all(mac.join("Contents/MacOS")).unwrap();
    let e = tapehand_plugins::read(host, &mac).unwrap_err().0;
    assert!(e.contains(if cfg!(target_os = "macos") { "no library in Contents/MacOS" } else { "for macOS, not for this system" }), "{e}");
    let e = tapehand_plugins::read(host, &temp("plugin.dll", b"")).unwrap_err().0;
    assert!(e.contains("neither a .vst3 nor a .clap"), "{e}");
}

/// What Windows says of a library for another processor would help nobody.
#[test]
#[cfg(windows)]
fn a_32_bit_plugin_is_named_as_that() {
    let mut dll = [&b"MZ"[..], &[0; 0x3a], &[0x80, 0, 0, 0], &[0; 0x40], b"PE\0\0\x4c\x01"].concat();
    dll.resize(1024, 0);
    for name in ["old.vst3", "old.clap"] {
        let e = tapehand_plugins::read(&built().host, &temp(name, &dll)).unwrap_err().0;
        assert!(e.contains("it has x86 (32-bit), and this tapeh-plugin-host is x86_64"), "{e}");
    }
}

/// Some plugins have another id on Windows: the first eight of its bytes are in another order.
#[test]
fn an_id_from_another_system() {
    let other = [3, 2, 1, 0, 5, 4, 7, 6].map(|i| &GAIN[2 * i..2 * i + 2]).concat() + &GAIN[16..];
    assert_ne!(other, GAIN);
    let preset = temp("other-order.vstpreset", &preset::write(&other, &state(0.25, 0.1), None));
    let (_, l) = load(&other, Some(preset), &[]).unwrap();
    assert_eq!((l.latency, l.class.id.as_str()), (100, GAIN));
}

#[test]
fn at_its_defaults_it_changes_nothing() {
    for f in Format::ALL {
        let (mut h, l) = load(gain(f), None, &[]).unwrap();
        assert_eq!((l.latency, l.tail, l.class.name.as_str(), l.notes.len()), (0, Some(9600), "Tapeh Test Gain", 0), "{f:?}");
        assert_eq!(through(&mut h, 2000).unwrap(), input(2000), "{f:?}: to the bit");
    }
}

/// A value set before the start holds from the first sample: the plugin glides to one that
/// comes later.
#[test]
fn parameters_hold_from_the_first_sample() {
    for f in Format::ALL {
        let (mut h, _) = load(gain(f), None, &[at(f, GAIN_P, 0.65)]).unwrap();
        let (l, r) = through(&mut h, 1000).unwrap();
        let (il, ir) = input(1000);
        let g = 10f32.powf(6.0 / 20.0);
        for i in 0..1000 {
            assert!((l[i] / il[i] - g).abs() < 1e-5 && (r[i] / ir[i] - g).abs() < 1e-5, "{f:?} {i}: {} {}", l[i] / il[i], r[i] / ir[i]);
        }
    }
}

#[test]
fn latency_is_that_of_the_values_set() {
    for f in Format::ALL {
        let (mut h, l) = load(gain(f), None, &[at(f, LOOKAHEAD, 0.25)]).unwrap();
        assert_eq!(l.latency, 250, "{f:?}");
        let (l, _) = through(&mut h, 1000).unwrap();
        assert!(l[..250].iter().all(|v| *v == 0.0), "{f:?}");
        assert_eq!(l[250..], input(750).0, "{f:?}");
    }
}

#[test]
fn a_preset_and_values_over_it() {
    for f in Format::ALL {
        // a CLAP plugin's own format has any name
        let good = temp(if f == Format::Vst3 { "good.vstpreset" } else { "good.preset" }, &a_preset(f, 0.25, 0.1));
        let (mut h, l) = load(gain(f), Some(good.clone()), &[]).unwrap();
        assert_eq!(l.latency, 100, "{f:?}");
        let texts = |h: &mut Host| params(h).iter().take(2).map(|p| p.text.split(' ').next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(texts(&mut h), ["-10.0", "100"], "{f:?}");
        let (l, _) = through(&mut h, 500).unwrap();
        assert!((l[400] / input(500).0[300] - 10f32.powf(-0.5)).abs() < 1e-5, "{f:?}");
        // a value set too wins over the preset, the rest of which stays
        let (mut h, l) = load(gain(f), Some(good), &[at(f, GAIN_P, 0.5)]).unwrap();
        assert_eq!((l.latency, texts(&mut h)), (100, vec!["0.0".to_string(), "100".to_string()]), "{f:?}");
        let e = load(gain(f), Some("/no/such.vstpreset".into()), &[]).err().unwrap().0;
        assert!(e.contains("cannot read the preset"), "{f:?}: {e}");
    }
    for (class, name, bytes, says) in [
        (GAIN, "other.vstpreset", preset::write(SYNTH, &state(0.5, 0.0), None), "for another plugin"),
        (GAIN, "short.vstpreset", preset::write(GAIN, b"abc", None), "did not take the preset"),
        (GAIN, "text.vstpreset", b"hello".to_vec(), "not a VST3 preset"),
        (CLAP_GAIN, "short.preset", b"abc".to_vec(), "short.preset: not a preset of Tapeh Test"),
        (CLAP_MONO, "any.preset", b"abc".to_vec(), "it can't load preset files"),
    ] {
        let e = load(class, Some(temp(name, &bytes)), &[]).err().unwrap().0;
        assert!(e.contains(says), "{name}: {e}");
    }
}

#[test]
fn parameters_and_how_they_read() {
    let (mut h, _) = load(GAIN, None, &[]).unwrap();
    let p = params(&mut h);
    let brief: Vec<_> = p.iter().map(|p| (p.id, p.title.as_str(), p.units.as_str(), p.steps, p.text.as_str())).collect();
    assert_eq!(brief, [(GAIN_P, "Gain", "dB", 0, "0.0"), (LOOKAHEAD, "Look-ahead", "samples", 0, "0"), (FAULT, "Fault", "", 5, "None")], "without the read-only and the hidden one");
    assert_eq!(p[0].scale, ["-20.0", "-10.0", "0.0", "10.0", "20.0"]);
    let mut parse = |param: u32, text: &str| match h.ask(&Request::Parse { param, text: text.into() }).unwrap() { Reply::Parsed { value } => value, r => panic!("{r:?}") };
    assert_eq!(parse(GAIN_P, "-6 dB"), Some(0.35));
    assert_eq!(parse(FAULT, "hang"), Some(0.4));
    // the plugin can't read these: found by what it writes
    for text in ["250", "250 samples"] { assert!((parse(LOOKAHEAD, text).unwrap() - 0.25).abs() < 1e-3, "{text}"); }
    assert_eq!(parse(LOOKAHEAD, "1001"), None);
    assert_eq!((parse(GAIN_P, "loud"), parse(GAIN_P, "60"), parse(5, "1")), (None, None, None));
    match h.ask(&Request::Set { params: vec![(GAIN_P, 0.35)] }).unwrap() {
        Reply::Params { params } => assert_eq!((params.len(), params[0].text.as_str()), (1, "-6.0")),
        r => panic!("{r:?}"),
    }
    let e = h.ask(&Request::Set { params: vec![(5, 0.35)] }).unwrap_err().0;
    assert!(e.contains("no parameter 5"), "{e}");
    let e = load(GAIN, None, &[(5, 0.5)]).err().unwrap().0;
    assert!(e.contains("no parameter 5"), "{e}");
}

/// CLAP's values are in the plugin's own terms.
#[test]
fn parameters_of_a_clap_plugin() {
    let (mut h, _) = load(CLAP_GAIN, None, &[]).unwrap();
    let p = params(&mut h);
    let brief: Vec<_> = p.iter().map(|p| (p.id, p.title.as_str(), p.min, p.max, p.whole, p.steps, p.text.as_str())).collect();
    assert_eq!(brief, [(GAIN_P, "Gain", -20.0, 20.0, false, 0, "0.0 dB"), (LOOKAHEAD, "Look-ahead", 0.0, 1000.0, false, 0, "0 samples"), (FAULT, "Fault", 0.0, 5.0, true, 5, "None")]);
    assert_eq!(p[0].scale, ["-20.0 dB", "-10.0 dB", "0.0 dB", "10.0 dB", "20.0 dB"]);
    assert_eq!(p[2].scale, ["None", "Crash", "Hang", "Print", "Fail", "NaN"]);
    let mut parse = |param: u32, text: &str| match h.ask(&Request::Parse { param, text: text.into() }).unwrap() { Reply::Parsed { value } => value, r => panic!("{r:?}") };
    assert_eq!((parse(GAIN_P, "-6 dB"), parse(FAULT, "hang"), parse(GAIN_P, "60"), parse(GAIN_P, "loud")), (Some(-6.0), Some(2.0), None, None));
    assert!((parse(LOOKAHEAD, "250").unwrap() - 250.0).abs() < 1.0);
    // the main thread is told; a whole number is meant where only those are values
    match h.ask(&Request::Set { params: vec![(GAIN_P, -6.0), (FAULT, 2.9)] }).unwrap() {
        Reply::Params { params } => assert_eq!(params.iter().map(|p| (p.value, p.text.as_str())).collect::<Vec<_>>(), [(-6.0, "-6.0 dB"), (3.0, "Print")]),
        r => panic!("{r:?}"),
    }
    let e = h.ask(&Request::Set { params: vec![(GAIN_P, 20.5)] }).unwrap_err().0;
    assert!(e.contains("parameter 48 (Gain) goes from -20 to 20, not to 20.5"), "{e}");
    // two of the same name go by their groups too
    let (mut h, _) = load(CLAP_MONO, None, &[]).unwrap();
    assert_eq!(params(&mut h).iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Gain", "Look-ahead", "Fault", "Input Trim", "Output Main Trim"]);
}

#[test]
fn mono_and_instruments() {
    for (mono, synth, unknown, tail) in [(MONO, SYNTH, "00000000000000000000000000000000", Some(9600)), (CLAP_MONO, CLAP_SYNTH, "org.tapehand.test.gain", None)] {
        let (mut h, l) = load(mono, None, &[]).unwrap();
        assert!(l.notes.iter().any(|n| n.contains("mono")), "{:?}", l.notes);
        assert_eq!(l.tail, tail, "the CLAP one says it never ends");
        let (l, r) = through(&mut h, 600).unwrap();
        let (il, ir) = input(600);
        assert_eq!(l, r);
        assert!((0..600).all(|i| l[i] == 0.5 * (il[i] + ir[i])));
        let e = load(synth, None, &[]).err().unwrap().0;
        assert!(e.contains("only effects can be inserts"), "{e}");
        let e = load(unknown, None, &[]).err().unwrap().0;
        assert!(e.contains("no plugin with id"), "{e}");
    }
}

fn fault(f: Format, n: usize) -> (Host, Result<(Vec<f32>, Vec<f32>), Error>) {
    let (mut h, _) = load(gain(f), None, &[at(f, FAULT, n as f64 / 5.0)]).unwrap();
    h.give_up_after(Duration::from_secs(1));
    let r = through(&mut h, 2000);
    (h, r)
}

#[test]
fn a_crash_is_an_error_and_stays_one() {
    for f in Format::ALL {
        let (mut h, r) = fault(f, 1);
        let e = r.unwrap_err();
        assert!(e.0.starts_with("the plugin Tapeh Test crashed (") && e.0.contains("bad memory access"), "{f:?}: {e}");
        assert_eq!(through(&mut h, 100).unwrap_err(), e);
    }
}

#[test]
fn a_hang_is_ended() {
    built(); // waits for cargo, which isn't the plugin's time
    let t = Instant::now();
    let (h, r) = fault(Format::Clap, 2);
    let e = r.unwrap_err().0;
    assert!(e.contains("did not answer within 1 s"), "{e}");
    drop(h);
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
}

/// What a plugin prints doesn't get into the protocol.
#[test]
fn a_plugin_that_prints() {
    for f in Format::ALL { assert_eq!(fault(f, 3).1.unwrap(), input(2000), "{f:?}"); }
}

#[test]
fn a_block_that_fails_or_is_not_numbers() {
    for f in Format::ALL {
        let e = fault(f, 4).1.unwrap_err().0;
        assert!(e.contains("failed to process a block"), "{f:?}: {e}");
        let e = fault(f, 5).1.unwrap_err().0;
        assert!(e.contains("not numbers"), "{f:?}: {e}");
    }
}

#[test]
fn no_helper() {
    let e = Host::start(Path::new("/no/such/tapeh-plugin-host"), "X").err().unwrap().0;
    assert!(e.contains("cannot start"), "{e}");
}
