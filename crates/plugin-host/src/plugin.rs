//! One plugin, set up and processing. What the formats have in common; each has a [Face].
//!
//! Setting up, in this order: the format's own part ([Face], up to where the plugin can be
//! activated: created, its preset loaded, in stereo); the parameter values; activate; a block of
//! silence that carries the values to the processor; deactivate and activate again, for what a
//! plugin works out only then, such as its latency; ask for latency and tail; a little silence
//! ([LEAD_IN_S]), values or not. Some fade in when they are started, or glide from their defaults
//! to the values, which in a DAW is over before anyone presses play.

use std::path::Path;
use std::time::Duration;

use tapehand_plugins::proto::{self, ClassInfo, Format, Loaded, Param};
use tapehand_plugins::reading::{differs, position, with_units};

/// Time for what a plugin does after being set: a little always, more after a preset, which may
/// make it load files.
pub const SETTLE: Duration = Duration::from_millis(30);
pub const SETTLE_PRESET: Duration = Duration::from_millis(300);
/// Silence before the first sound, in seconds of audio (it takes some milliseconds).
const LEAD_IN_S: f64 = 0.4;
/// Parameters told apart from the plugin's own.
pub const MAX_PARAMS: u32 = 20_000;
/// How often a plugin that asks for it is started again.
const RESTARTS: usize = 3;

/// A parameter as the format describes it. Values are the format's own: 0..=1 for VST3, plain
/// ones for CLAP.
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub id: u32,
    pub title: String,
    pub units: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// 0: continuous; n: n + 1 settings.
    pub steps: i32,
    /// Only whole numbers are values.
    pub whole: bool,
    /// For the user: not read-only, hidden or a MIDI controller.
    pub shown: bool,
}

impl Info {
    fn at(&self, x: f64) -> f64 { proto::value_at(self.min, self.max, self.whole, x) }
}

/// What to set up.
pub struct Setup<'a> {
    pub file: &'a Path,
    pub class: &'a str,
    pub rate: u32,
    pub max_block: u32,
    pub preset: Option<&'a Path>,
}

/// A plugin that is ready to be activated.
pub struct Opened {
    pub face: Box<dyn Face>,
    pub class: ClassInfo,
    /// The channels of every port (bus), the main one first.
    pub ins: Vec<usize>,
    pub outs: Vec<usize>,
    pub notes: Vec<String>,
}

/// What a format does its own way. Everything is called on the main thread.
pub trait Face {
    /// Every parameter, those not for the user too.
    fn infos(&self) -> Vec<Info>;
    fn value(&self, id: u32) -> Option<f64>;
    fn text(&self, id: u32, value: f64) -> String;
    fn parse(&self, id: u32, text: &str) -> Option<f64>;
    /// Give the half that answers questions the values of the half that processes, if there are two.
    fn sync(&self) {}
    /// Tell that half about values that come with the next block.
    fn announce(&self, _params: &[(u32, f64)]) {}
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    /// Process `n` frames with these values set at the first, `time` frames into the program.
    fn block(&mut self, audio: &mut Audio, n: usize, params: &[(u32, f64)], time: i64) -> Result<(), String>;
    fn latency(&self) -> u32;
    /// None: without end, or it can't say.
    fn tail(&self) -> Option<u32>;
    /// Let it do what it put off.
    fn settle(&self, time: Duration);
    /// Did it ask to be stopped and started? Forgets it.
    fn wants_restart(&self) -> bool { false }
    /// Shut it down, stopped.
    fn close(&mut self);
}

/// The buffers of every port, in and out.
pub struct Audio {
    pub inputs: Ports,
    pub outputs: Ports,
}

pub struct Ports {
    /// Of each port, its channels.
    channels: Vec<Vec<Vec<f32>>>,
    pointers: Vec<Vec<*mut f32>>,
}

impl Ports {
    fn new(channels: &[usize], frames: usize) -> Self {
        Self { channels: channels.iter().map(|&n| vec![vec![0.0; frames]; n]).collect(), pointers: channels.iter().map(|&n| vec![std::ptr::null_mut(); n]).collect() }
    }

    /// For each port the pointers to its channels, taken afresh for one call into the plugin.
    pub fn pointers(&mut self) -> &mut [Vec<*mut f32>] {
        for (p, c) in self.pointers.iter_mut().flatten().zip(self.channels.iter_mut().flatten()) { *p = c.as_mut_ptr(); }
        &mut self.pointers
    }

    fn silence(&mut self, n: usize) { for c in self.channels.iter_mut().flatten() { c[..n].fill(0.0); } }
}

pub struct Plugin {
    face: Box<dyn Face>,
    audio: Audio,
    max_block: usize,
    running: bool,
    time: i64,
}

/// The plugins in a file.
pub fn scan(file: &Path) -> Result<Vec<ClassInfo>, String> {
    match format(file)? {
        Format::Vst3 => crate::vst::scan(file),
        Format::Clap => crate::clap::scan(file),
    }
}

fn format(file: &Path) -> Result<Format, String> { Format::of(file).ok_or_else(|| "it is neither a .vst3 nor a .clap".into()) }

impl Plugin {
    pub fn load(s: &Setup, params: &[(u32, f64)]) -> Result<(Plugin, Loaded), String> {
        let Opened { face, class, ins, outs, mut notes } = match format(s.file)? {
            Format::Vst3 => crate::vst::open(s)?,
            Format::Clap => crate::clap::open(s)?,
        };
        match (ins[0], outs[0]) {
            (1, 1) => notes.push("it is mono: it hears left and right summed, and its sound is the same on both sides".into()),
            (1, _) => notes.push("its input is mono: it hears left and right summed".into()),
            (_, 1) => notes.push("its output is mono: the same on both sides".into()),
            _ => {}
        }
        let max_block = s.max_block.max(1) as usize;
        let mut p = Plugin { face, audio: Audio { inputs: Ports::new(&ins, max_block), outputs: Ports::new(&outs, max_block) }, max_block, running: false, time: 0 };
        p.known(params)?;
        p.face.announce(params);
        p.start()?;
        p.flush(params)?;
        let lead_in = (LEAD_IN_S * s.rate as f64 / max_block as f64).ceil() as usize;
        let (mut latency, mut tail) = (0, None);
        for _ in 0..RESTARTS {
            p.stop();
            // what it asked for until now, this start does
            p.face.wants_restart();
            p.start()?;
            tail = p.face.tail();
            latency = p.face.latency();
            for _ in 0..lead_in { p.flush(&[])?; }
            if !p.face.wants_restart() { break; }
        }
        Ok((p, Loaded { class, latency, tail, notes }))
    }

    fn start(&mut self) -> Result<(), String> {
        self.face.start()?;
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) { if std::mem::take(&mut self.running) { self.face.stop(); } }

    pub fn close(mut self) {
        self.stop();
        self.face.close();
    }

    /// Carry parameter values to the processor in a block of silence. Not in an empty block, which
    /// VST3's documentation has for this, nor with CLAP's flush: many plugins (all made with DPF,
    /// LSP's) return from an empty block before they look at the values.
    fn flush(&mut self, params: &[(u32, f64)]) -> Result<(), String> {
        self.audio.inputs.silence(self.max_block);
        self.face.block(&mut self.audio, self.max_block, params, 0).map_err(|e| format!("it failed to process a block of silence{e}"))
    }

    /// A block: the [proto] payload in, the same out.
    pub fn process(&mut self, payload: &[u8], answer: &mut Vec<u8>) -> Result<(), String> {
        let n = proto::frames(payload).filter(|n| (1..=self.max_block).contains(n)).ok_or("tapeh sent a block of a wrong size")?;
        match self.audio.inputs.channels[0].as_mut_slice() {
            [one] => {
                let mut r = vec![0.0; n];
                proto::get_audio(payload, &mut one[..n], &mut r);
                for (l, r) in one.iter_mut().zip(r) { *l = 0.5 * (*l + r); }
            }
            [l, r, ..] => { proto::get_audio(payload, &mut l[..n], &mut r[..n]); }
            [] => {}
        }
        // what a plugin that writes nothing gives is silence, not the block before
        self.audio.outputs.silence(n);
        self.face.block(&mut self.audio, n, &[], self.time).map_err(|e| format!("it failed to process a block{e}"))?;
        self.time += n as i64;
        let out = &self.audio.outputs.channels[0];
        let (l, r) = (&out[0][..n], &out[out.len().min(2) - 1][..n]);
        if l.iter().chain(r).any(|v| !v.is_finite()) { return Err("it put out samples that are not numbers".into()); }
        proto::put_audio(l, r, answer);
        Ok(())
    }

    /// Refuse ids the plugin doesn't have, which it would ignore, and values it doesn't.
    fn known(&self, params: &[(u32, f64)]) -> Result<(), String> {
        if params.is_empty() { return Ok(()); }
        let infos: std::collections::HashMap<u32, Info> = self.face.infos().into_iter().map(|p| (p.id, p)).collect();
        for (id, v) in params {
            let p = infos.get(id).ok_or_else(|| format!("it has no parameter {id}"))?;
            if !(p.min..=p.max).contains(v) { return Err(format!("its parameter {id} ({}) goes from {} to {}, not to {v}", p.title, p.min, p.max)); }
        }
        Ok(())
    }

    fn describe(&self, p: &Info) -> Param {
        let value = self.face.value(p.id).unwrap_or(p.default);
        let points = if (1..=24).contains(&p.steps) { p.steps } else { 4 };
        Param {
            id: p.id,
            title: p.title.clone(),
            units: p.units.clone(),
            min: p.min,
            max: p.max,
            whole: p.whole,
            value,
            text: self.face.text(p.id, value),
            scale: (0..=points).map(|i| self.face.text(p.id, p.at(i as f64 / points as f64))).collect(),
            steps: p.steps,
        }
    }

    /// The parameters a user would set.
    pub fn params(&self) -> Vec<Param> {
        self.face.sync();
        self.face.infos().iter().filter(|p| p.shown).map(|p| self.describe(p)).collect()
    }

    /// Set values, and describe those parameters.
    pub fn set(&mut self, params: &[(u32, f64)]) -> Result<Vec<Param>, String> {
        self.known(params)?;
        self.face.announce(params);
        self.flush(params)?;
        self.face.settle(SETTLE);
        let infos = self.face.infos();
        Ok(params.iter().filter_map(|(id, _)| infos.iter().find(|p| p.id == *id)).map(|p| self.describe(p)).collect())
    }

    /// The value a text means to a parameter: what the plugin makes of it if that reads so, or
    /// else the one that does. Some plugins can't read even what they write, and some take "99 s"
    /// for the 10 s they go to, or any word for their first setting.
    pub fn parse(&self, id: u32, text: &str) -> Option<f64> {
        let p = self.face.infos().into_iter().find(|p| p.id == id)?;
        let read = |v: f64| with_units(&self.face.text(id, v), &p.units);
        let own = self.face.parse(id, text).filter(|v| (p.min..=p.max).contains(v) && !differs(text, &read(*v)));
        if own.is_some() && p.steps == 0 { return own; }
        position(text, p.steps, |x| read(p.at(x))).map(|x| p.at(x)).or(own)
    }
}
