//! A VST3 plugin. (From the upstream's live host, for offline use: no editor, no real-time
//! thread, `kOffline`.)
//!
//! Its part of the set-up, in this order: create and initialize the processor and its controller;
//! connect them; the preset's state; stereo buses; `setupProcessing`.

mod module;
mod objects;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use tapehand_plugins::proto::ClassInfo;
use tapehand_plugins::{same_id, Format};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper, Interface};

use crate::plugin::{Audio, Face, Info, Opened, Ports, Setup, MAX_PARAMS, SETTLE, SETTLE_PRESET};
pub use module::Module;
use module::wide_text;
use objects::{ComponentHandler, HostApplication, MemoryStream, ParamChanges};

const AUDIO: MediaType = MediaTypes_::kAudio as MediaType;
const INPUT: BusDirection = BusDirections_::kInput as BusDirection;
const OUTPUT: BusDirection = BusDirections_::kOutput as BusDirection;

struct Vst {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    /// The controller is an object of its own.
    separate: bool,
    connected: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    empty_in_changes: ComWrapper<ParamChanges>,
    out_changes: ComWrapper<ParamChanges>,
    in_buses: Vec<AudioBusBuffers>,
    out_buses: Vec<AudioBusBuffers>,
    cached_infos: RefCell<Option<Vec<Info>>>,
    synced: Cell<bool>,
    ctx: ProcessContext,
    /// Kept for the plugin, which only borrows them.
    _host: ComWrapper<HostApplication>,
    handler: ComWrapper<ComponentHandler>,
}

fn stream(data: &[u8]) -> ComWrapper<MemoryStream> { ComWrapper::new(MemoryStream::new(data.to_vec())) }
fn stream_ptr(s: &ComWrapper<MemoryStream>) -> *mut IBStream { s.as_com_ref::<IBStream>().map_or(ptr::null_mut(), |r| r.as_ptr()) }
fn code(r: tresult) -> String { format!("error {:#x}", r as u32) }

pub fn scan_keep(file: &Path) -> Result<(Vec<ClassInfo>, Module), String> {
    let module = Module::load(file)?;
    let classes = module.effects().into_iter().map(|c| c.info).collect();
    Ok((classes, module))
}

pub fn open_with(s: &Setup, module: Option<Module>) -> Result<Opened, String> {
    let module = match module { Some(m) => m, None => Module::load(s.file)? };
    let class = module.effects().into_iter().find(|c| same_id(Format::Vst3, &c.info.id, s.class)).ok_or_else(|| format!("it has no plugin with id {}", s.class))?;
    let bytes = s.preset.map(|p| std::fs::read(p).map_err(|e| format!("cannot read the preset {}: {e}", p.display()))).transpose()?;
    let state = bytes.as_deref().map(|b| tapehand_plugins::preset::parse(b).map_err(|e| format!("preset {}: {e}", s.preset.unwrap_or(Path::new("")).display()))).transpose()?;
    if let Some(p) = state.as_ref().filter(|p| !same_id(Format::Vst3, &p.class, &class.info.id)) {
        return Err(format!("the preset is for another plugin (class id {}, this one is {})", p.class, class.info.id));
    }
    let mut notes = Vec::new();
    // SAFETY: calls into the plugin in the order the VST3 documentation gives, on one
    // thread, with pointers to live objects of the declared types.
    unsafe {
        let host = ComWrapper::new(HostApplication);
        let handler = ComWrapper::new(ComponentHandler::new());
        let context = host.as_com_ref::<IHostApplication>().map_or(ptr::null_mut(), |r| r.as_ptr() as *mut FUnknown);
        if let Some(f3) = module.factory.cast::<IPluginFactory3>() { f3.setHostContext(context); }

        let component: ComPtr<IComponent> = create(&module, &class.cid).ok_or("it could not be created")?;
        component.setIoMode(IoModes_::kOfflineProcessing as IoMode);
        let r = component.initialize(context);
        if r != kResultOk { return Err(format!("it could not be started ({})", code(r))); }
        let processor = component.cast::<IAudioProcessor>().ok_or("it does not process audio")?;

        let mut controller = component.cast::<IEditController>();
        let mut separate = false;
        if controller.is_none() {
            let mut cid: TUID = [0; 16];
            if component.getControllerClassId(&mut cid) == kResultOk && cid != [0; 16] {
                if let Some(c) = create::<IEditController>(&module, &cid).filter(|c| c.initialize(context) == kResultOk) {
                    controller = Some(c);
                    separate = true;
                }
            }
        }
        let mut connected = None;
        if let Some(c) = &controller {
            c.setComponentHandler(handler.as_com_ref::<IComponentHandler>().map_or(ptr::null_mut(), |r| r.as_ptr()));
            if separate {
                if let (Some(a), Some(b)) = (component.cast::<IConnectionPoint>(), c.cast::<IConnectionPoint>()) {
                    a.connect(b.as_ptr());
                    b.connect(a.as_ptr());
                    connected = Some((a, b));
                }
                let s = stream(&[]);
                if component.getState(stream_ptr(&s)) == kResultOk {
                    s.rewind();
                    c.setComponentState(stream_ptr(&s));
                }
            }
        } else {
            notes.push("it has no controller, so its parameters can't be seen or set".into());
        }

        if let Some(s) = &state {
            let comp = stream(s.component);
            let r = component.setState(stream_ptr(&comp));
            if r != kResultOk { return Err(format!("it did not take the preset ({})", code(r))); }
            if let Some(c) = &controller {
                comp.rewind();
                c.setComponentState(stream_ptr(&comp));
                if let Some(x) = s.controller { c.setState(stream_ptr(&stream(x))); }
            }
        }
        crate::platform::settle(if state.is_some() { SETTLE_PRESET } else { SETTLE }, || {});

        let (ins, outs) = arrange(&component, &processor)?;
        for (dir, n) in [(INPUT, &ins), (OUTPUT, &outs)] {
            // the first bus is the main one; side chains and extra outputs stay off
            for i in 0..n.len() { component.activateBus(AUDIO, dir, i as int32, (i == 0) as TBool); }
        }

        if processor.canProcessSampleSize(SymbolicSampleSizes_::kSample32 as int32) != kResultOk { return Err("it does not process 32-bit samples".into()); }
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kOffline as int32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
            maxSamplesPerBlock: s.max_block as int32,
            sampleRate: s.rate as f64,
        };
        let r = processor.setupProcessing(&mut setup);
        if r != kResultOk { return Err(format!("it does not run at {} Hz ({})", s.rate, code(r))); }

        let mut ctx: ProcessContext = std::mem::zeroed();
        {
            use ProcessContext_::StatesAndFlags_::*;
            ctx.state = kPlaying as u32 | kTempoValid as u32 | kTimeSigValid as u32 | kContTimeValid as u32;
        }
        ctx.sampleRate = s.rate as f64;
        ctx.tempo = 120.0;
        ctx.timeSigNumerator = 4;
        ctx.timeSigDenominator = 4;
        let face = Vst {
            component,
            processor,
            controller,
            separate,
            connected,
            empty_in_changes: ComWrapper::new(ParamChanges::default()),
            out_changes: ComWrapper::new(ParamChanges::default()),
            in_buses: Vec::with_capacity(ins.len()),
            out_buses: Vec::with_capacity(outs.len()),
            cached_infos: RefCell::new(None),
            synced: Cell::new(false),
            ctx,
            _host: host,
            handler,
        };
        Ok(Opened { face: Box::new(face), class: class.info, ins, outs, notes })
    }
}

/// Fill pre-allocated buses for one call into the plugin (zero allocations).
fn fill_buses(p: &mut Ports, out: &mut Vec<AudioBusBuffers>) {
    out.clear();
    out.extend(p.pointers().iter_mut().map(|c| AudioBusBuffers {
        numChannels: c.len() as int32,
        silenceFlags: 0,
        __field0: AudioBusBuffers__type0 { channelBuffers32: c.as_mut_ptr() },
    }));
}

impl Vst {
    fn info(&self, c: &ComPtr<IEditController>, i: i32) -> Option<Info> {
        use ParameterInfo_::ParameterFlags_::{kIsHidden, kIsReadOnly};
        // SAFETY: plain data, filled in by the controller.
        let p = unsafe {
            let mut p: ParameterInfo = std::mem::zeroed();
            (c.getParameterInfo(i, &mut p) == kResultOk).then_some(p)?
        };
        let title = wide_text(&p.title);
        // JUCE makes one for each MIDI controller of each channel
        let shown = p.flags & (kIsReadOnly as int32 | kIsHidden as int32) == 0 && !title.starts_with("MIDI CC ");
        Some(Info { id: p.id, title, units: wide_text(&p.units), min: 0.0, max: 1.0, default: p.defaultNormalizedValue, steps: p.stepCount, whole: false, shown })
    }
}

impl Face for Vst {
    fn infos(&self) -> Vec<Info> {
        if self.handler.take_params_dirty() { *self.cached_infos.borrow_mut() = None; }
        if let Some(cached) = self.cached_infos.borrow().as_ref() { return cached.clone(); }
        let Some(c) = &self.controller else { return Vec::new() };
        // SAFETY: as in `open`.
        let n = unsafe { c.getParameterCount() }.clamp(0, MAX_PARAMS as i32);
        let infos: Vec<Info> = (0..n).filter_map(|i| self.info(c, i)).collect();
        *self.cached_infos.borrow_mut() = Some(infos.clone());
        infos
    }

    // SAFETY: as in `open`.
    fn value(&self, id: u32) -> Option<f64> { self.controller.as_ref().map(|c| unsafe { c.getParamNormalized(id) }) }

    fn text(&self, id: u32, value: f64) -> String {
        let Some(c) = &self.controller else { return String::new() };
        let mut s: String128 = [0; 128];
        // SAFETY: the string is a buffer of the declared size.
        if unsafe { c.getParamStringByValue(id, value, &mut s) } == kResultOk { wide_text(&s) } else { String::new() }
    }

    fn parse(&self, id: u32, text: &str) -> Option<f64> {
        let c = self.controller.as_ref()?;
        let mut w = [0u16; 128];
        for (dst, src) in w[..127].iter_mut().zip(text.encode_utf16()) { *dst = src; }
        let mut v = 0.0;
        // SAFETY: the text is NUL-terminated and in a buffer as large as a String128.
        (unsafe { c.getParamValueByString(id, w.as_mut_ptr() as *mut TChar, &mut v) } == kResultOk).then_some(v)
    }

    /// Some controllers start with other values than the processor and are told only by a message
    /// loop that isn't there (Surge XT Effects: a mix of 0 % that is really 50 %).
    fn sync(&self) {
        if self.synced.get() { return; }
        let Some(c) = self.controller.as_ref().filter(|_| self.separate) else { return };
        let s = stream(&[]);
        // SAFETY: as in `open`.
        unsafe {
            if self.component.getState(stream_ptr(&s)) == kResultOk {
                s.rewind();
                c.setComponentState(stream_ptr(&s));
            }
        }
        self.synced.set(true);
    }

    fn announce(&self, params: &[(u32, f64)]) {
        if !params.is_empty() { self.synced.set(false); }
        // SAFETY: as in `open`.
        if let Some(c) = &self.controller { for &(id, v) in params { unsafe { c.setParamNormalized(id, v); } } }
    }

    fn start(&mut self) -> Result<(), String> {
        *self.cached_infos.borrow_mut() = None;
        self.synced.set(false);
        // SAFETY: as in `open`.
        unsafe {
            let r = self.component.setActive(1);
            if r != kResultOk { return Err(format!("it could not be activated ({})", code(r))); }
            // many answer that they don't implement it
            self.processor.setProcessing(1);
        }
        Ok(())
    }

    fn stop(&mut self) {
        // SAFETY: as in `open`.
        unsafe {
            self.processor.setProcessing(0);
            self.component.setActive(0);
        }
    }

    fn block(&mut self, audio: &mut Audio, n: usize, params: &[(u32, f64)], time: i64) -> Result<(), String> {
        let owned_changes = if params.is_empty() {
            None
        } else {
            self.synced.set(false);
            Some(ComWrapper::new(ParamChanges::new(params)))
        };
        let changes = owned_changes.as_ref().unwrap_or(&self.empty_in_changes);
        self.out_changes.clear();
        (self.ctx.projectTimeSamples, self.ctx.continousTimeSamples) = (time, time);
        fill_buses(&mut audio.inputs, &mut self.in_buses);
        fill_buses(&mut audio.outputs, &mut self.out_buses);
        let mut data = ProcessData {
            processMode: ProcessModes_::kOffline as int32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
            numSamples: n as int32,
            numInputs: self.in_buses.len() as int32,
            numOutputs: self.out_buses.len() as int32,
            inputs: self.in_buses.as_mut_ptr(),
            outputs: self.out_buses.as_mut_ptr(),
            inputParameterChanges: changes.as_com_ref::<IParameterChanges>().map_or(ptr::null_mut(), |r| r.as_ptr()),
            outputParameterChanges: self.out_changes.as_com_ref::<IParameterChanges>().map_or(ptr::null_mut(), |r| r.as_ptr()),
            inputEvents: ptr::null_mut(),
            outputEvents: ptr::null_mut(),
            processContext: &mut self.ctx,
        };
        // SAFETY: `data` points to live buffers of at least `n` frames.
        let r = unsafe { self.processor.process(&mut data) };
        if r == kResultOk { Ok(()) } else { Err(format!(" ({})", code(r))) }
    }

    // SAFETY: as in `open`.
    fn latency(&self) -> u32 { unsafe { self.processor.getLatencySamples() } }

    fn tail(&self) -> Option<u32> {
        // SAFETY: as in `open`.
        let tail = unsafe { self.processor.getTailSamples() };
        // the text says "no limit" with the largest number
        (tail != u32::MAX).then_some(tail)
    }

    fn settle(&self, time: Duration) {
        crate::platform::settle(time, || {});
        *self.cached_infos.borrow_mut() = None;
        self.synced.set(false);
    }

    /// In the order the documentation gives.
    fn close(&mut self) {
        // SAFETY: as in `open`; nothing of the plugin is called afterwards.
        unsafe {
            if let Some((a, b)) = self.connected.take() {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if let Some(c) = &self.controller {
                c.setComponentHandler(ptr::null_mut());
                if self.separate { c.terminate(); }
            }
            self.component.terminate();
        }
    }
}

unsafe fn create<I: Interface>(m: &Module, cid: &TUID) -> Option<ComPtr<I>> {
    let mut obj = ptr::null_mut();
    let r = m.factory.createInstance(cid.as_ptr() as FIDString, I::IID.as_ptr() as FIDString, &mut obj);
    if r != kResultOk { return None; }
    ComPtr::from_raw(obj as *mut I)
}

/// Ask for a stereo main bus in and out, and return the channels of every bus as they are then.
unsafe fn arrange(component: &ComPtr<IComponent>, processor: &ComPtr<IAudioProcessor>) -> Result<(Vec<usize>, Vec<usize>), String> {
    let count = |dir| component.getBusCount(AUDIO, dir).clamp(0, 64);
    let (n_in, n_out) = (count(INPUT), count(OUTPUT));
    if n_out == 0 { return Err("it puts out no audio".into()); }
    if n_in == 0 { return Err("it takes no audio: it is an instrument or a generator, and only effects can be inserts".into()); }
    let now = |dir: BusDirection, i: int32| -> SpeakerArrangement {
        let mut a: SpeakerArrangement = 0;
        if processor.getBusArrangement(dir, i, &mut a) == kResultOk { return a; }
        let mut b: BusInfo = std::mem::zeroed();
        match component.getBusInfo(AUDIO, dir, i, &mut b) == kResultOk {
            true if b.channelCount == 1 => SpeakerArr::kMono,
            true => (1u64 << b.channelCount.clamp(0, 63)) - 1,
            false => 0,
        }
    };
    let all = |dir, n| (0..n).map(|i| now(dir, i)).collect::<Vec<_>>();
    let (mut a, mut b) = (all(INPUT, n_in), all(OUTPUT, n_out));
    if a[0] != SpeakerArr::kStereo || b[0] != SpeakerArr::kStereo {
        a[0] = SpeakerArr::kStereo;
        b[0] = SpeakerArr::kStereo;
        // it answers false and offers something else; what it has then is what counts
        processor.setBusArrangements(a.as_mut_ptr(), n_in, b.as_mut_ptr(), n_out);
    }
    let channels = |dir, n| all(dir, n).into_iter().map(|a| a.count_ones() as usize).collect::<Vec<_>>();
    let (ins, outs) = (channels(INPUT, n_in), channels(OUTPUT, n_out));
    if !(1..=2).contains(&ins[0]) || !(1..=2).contains(&outs[0]) {
        return Err(format!("it does not work in stereo (it has {} channels in and {} out)", ins[0], outs[0]));
    }
    Ok((ins, outs))
}
