//! The VST3 plugins.

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::{ptr, slice};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{uid, Class, ComRef, ComWrapper};

use crate::dsp::{plain, slot, Dsp, Shape, DEFAULTS, FAULT, FAULTS, GAIN, HIDDEN, LOOKAHEAD, MAX_LOOKAHEAD, METER, TAIL};

const GAIN_CID: TUID = uid(0x54415045, 0x54455354, 0x4741494E, 0x00000001);
const MONO_CID: TUID = uid(0x54415045, 0x54455354, 0x4D4F4E4F, 0x00000002);
const SYNTH_CID: TUID = uid(0x54415045, 0x54455354, 0x53594E54, 0x00000003);
const CONTROLLER_CID: TUID = uid(0x54415045, 0x54455354, 0x4354524C, 0x00000004);

fn put_wide(src: &str, dst: &mut [TChar]) {
    for (i, d) in dst.iter_mut().enumerate() { *d = src.encode_utf16().nth(i).unwrap_or(0) as TChar; }
}
fn put(src: &str, dst: &mut [c_char]) {
    for (i, d) in dst.iter_mut().enumerate() { *d = src.bytes().nth(i).unwrap_or(0) as c_char; }
}

struct Processor {
    shape: Shape,
    /// 0..=1.
    values: Cell<[f64; 3]>,
    dsp: Dsp,
}

impl Class for Processor {
    type Interfaces = (IComponent, IAudioProcessor);
}

impl Processor {
    fn new(shape: Shape) -> Self { Self { shape, values: Cell::new(DEFAULTS), dsp: Dsp::default() } }
    fn set(&self, values: [f64; 3]) {
        self.values.set(values);
        self.dsp.values.set(plain(values));
    }
    fn arrangement(&self) -> SpeakerArrangement { if self.shape == Shape::Mono { SpeakerArr::kMono } else { SpeakerArr::kStereo } }
    fn buses(&self, media: MediaType, dir: BusDirection) -> i32 {
        (media == MediaTypes_::kAudio as MediaType && (dir == BusDirections_::kOutput as BusDirection || self.shape != Shape::Synth)) as i32
    }
}

impl IPluginBaseTrait for Processor {
    unsafe fn initialize(&self, _: *mut FUnknown) -> tresult { kResultOk }
    unsafe fn terminate(&self) -> tresult { kResultOk }
}

/// Three doubles, little-endian.
unsafe fn save(values: [f64; 3], s: *mut IBStream) -> tresult {
    let Some(s) = ComRef::from_raw(s) else { return kInvalidArgument };
    let mut b: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    s.write(b.as_mut_ptr() as *mut c_void, b.len() as i32, ptr::null_mut())
}
unsafe fn restore(s: *mut IBStream) -> Option<[f64; 3]> {
    let mut b = [0u8; 24];
    let mut n = 0;
    ComRef::from_raw(s)?.read(b.as_mut_ptr() as *mut c_void, 24, &mut n);
    (n == 24).then(|| std::array::from_fn(|i| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap())))
}

impl IComponentTrait for Processor {
    unsafe fn getControllerClassId(&self, id: *mut TUID) -> tresult { *id = CONTROLLER_CID; kResultOk }
    unsafe fn setIoMode(&self, _: IoMode) -> tresult { kResultOk }
    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> i32 { self.buses(media, dir) }
    unsafe fn getBusInfo(&self, media: MediaType, dir: BusDirection, index: i32, bus: *mut BusInfo) -> tresult {
        if index != 0 || self.buses(media, dir) == 0 { return kInvalidArgument; }
        let b = &mut *bus;
        b.mediaType = media;
        b.direction = dir;
        b.channelCount = self.arrangement().count_ones() as i32;
        put_wide("Main", &mut b.name);
        b.busType = BusTypes_::kMain as BusType;
        b.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }
    unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult { kNotImplemented }
    unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: i32, _: TBool) -> tresult { kResultOk }
    unsafe fn setActive(&self, on: TBool) -> tresult {
        if on != 0 { self.dsp.activate(); }
        kResultOk
    }
    unsafe fn setState(&self, s: *mut IBStream) -> tresult {
        match restore(s) { Some(v) => { self.set(v); kResultOk } None => kResultFalse }
    }
    unsafe fn getState(&self, s: *mut IBStream) -> tresult { save(self.values.get(), s) }
}

impl IAudioProcessorTrait for Processor {
    unsafe fn setBusArrangements(&self, ins: *mut SpeakerArrangement, n_in: i32, outs: *mut SpeakerArrangement, n_out: i32) -> tresult {
        let ok = n_out == 1 && *outs == self.arrangement() && (self.shape == Shape::Synth && n_in == 0 || n_in == 1 && *ins == self.arrangement());
        if ok { kResultTrue } else { kResultFalse }
    }
    unsafe fn getBusArrangement(&self, dir: BusDirection, index: i32, a: *mut SpeakerArrangement) -> tresult {
        if index != 0 || self.buses(MediaTypes_::kAudio as MediaType, dir) == 0 { return kInvalidArgument; }
        *a = self.arrangement();
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, size: i32) -> tresult { if size == SymbolicSampleSizes_::kSample32 as i32 { kResultOk } else { kResultFalse } }
    unsafe fn getLatencySamples(&self) -> u32 { self.dsp.latency() }
    unsafe fn setupProcessing(&self, s: *mut ProcessSetup) -> tresult { if (*s).processMode == ProcessModes_::kOffline as i32 { kResultOk } else { kResultFalse } }
    unsafe fn setProcessing(&self, _: TBool) -> tresult { kNotImplemented }
    unsafe fn getTailSamples(&self) -> u32 { TAIL }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let d = &*data;
        let n = d.numSamples as usize;
        // before looking at the values
        if n == 0 { return kResultOk; }
        if let Some(changes) = ComRef::from_raw(d.inputParameterChanges) {
            for i in 0..changes.getParameterCount() {
                let Some(q) = ComRef::from_raw(changes.getParameterData(i)) else { continue };
                let (mut at, mut v) = (0, 0.0);
                if let (Some(k), true) = (slot(q.getParameterId()), q.getPoint(q.getPointCount() - 1, &mut at, &mut v) == kResultOk) {
                    let mut values = self.values.get();
                    values[k] = v;
                    self.set(values);
                }
            }
        }
        if d.numInputs < 1 || d.numOutputs < 1 { return kResultOk; }
        let (i, o) = (&*d.inputs, &*d.outputs);
        let (ins, outs) = (slice::from_raw_parts(i.__field0.channelBuffers32, i.numChannels as usize), slice::from_raw_parts(o.__field0.channelBuffers32, o.numChannels as usize));
        if self.dsp.process(ins, outs, n) { kResultOk } else { kInternalError }
    }
}

struct Controller {
    values: Cell<[f64; 3]>,
}

impl Class for Controller {
    type Interfaces = (IEditController,);
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _: *mut FUnknown) -> tresult { kResultOk }
    unsafe fn terminate(&self) -> tresult { kResultOk }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, s: *mut IBStream) -> tresult {
        match restore(s) { Some(v) => { self.values.set(v); kResultOk } None => kResultFalse }
    }
    unsafe fn setState(&self, _: *mut IBStream) -> tresult { kResultOk }
    unsafe fn getState(&self, _: *mut IBStream) -> tresult { kResultOk }
    unsafe fn getParameterCount(&self) -> i32 { 5 }
    unsafe fn getParameterInfo(&self, i: i32, info: *mut ParameterInfo) -> tresult {
        use ParameterInfo_::ParameterFlags_::*;
        let (id, title, units, steps, flags) = match i {
            0 => (GAIN, "Gain", "dB", 0, kCanAutomate as i32),
            1 => (LOOKAHEAD, "Look-ahead", "samples", 0, kCanAutomate as i32),
            2 => (FAULT, "Fault", "", FAULTS.len() as i32 - 1, kIsList as i32),
            3 => (METER, "Meter", "dB", 0, kIsReadOnly as i32),
            4 => (HIDDEN, "Hidden", "", 0, kIsHidden as i32),
            _ => return kInvalidArgument,
        };
        let p = &mut *info;
        p.id = id;
        put_wide(title, &mut p.title);
        put_wide(title, &mut p.shortTitle);
        put_wide(units, &mut p.units);
        p.stepCount = steps;
        p.defaultNormalizedValue = slot(id).map_or(0.0, |k| DEFAULTS[k]);
        p.unitId = 0;
        p.flags = flags;
        kResultOk
    }
    unsafe fn getParamStringByValue(&self, id: u32, v: f64, s: *mut String128) -> tresult {
        let text = match id {
            GAIN => format!("{:.1}", v * 40.0 - 20.0),
            LOOKAHEAD => format!("{:.0}", v * MAX_LOOKAHEAD),
            FAULT => FAULTS[(v * (FAULTS.len() - 1) as f64).round() as usize].to_string(),
            _ => return kInvalidArgument,
        };
        put_wide(&text, &mut *s);
        kResultOk
    }
    unsafe fn getParamValueByString(&self, id: u32, s: *mut TChar, v: *mut f64) -> tresult {
        let text: Vec<u16> = (0..128).map(|i| *s.add(i) as u16).take_while(|c| *c != 0).collect();
        let text = String::from_utf16_lossy(&text);
        let number = || text.split_whitespace().next()?.parse::<f64>().ok();
        let got = match id {
            // more than it goes to is what it goes to
            GAIN => number().map(|x| ((x + 20.0) / 40.0).clamp(0.0, 1.0)),
            // it writes these and can't read them, as LSP's plugins do
            LOOKAHEAD => None,
            FAULT => FAULTS.iter().position(|f| f.eq_ignore_ascii_case(&text)).map(|i| i as f64 / (FAULTS.len() - 1) as f64),
            _ => None,
        };
        match got { Some(x) => { *v = x; kResultOk } None => kResultFalse }
    }
    unsafe fn normalizedParamToPlain(&self, _: u32, v: f64) -> f64 { v }
    unsafe fn plainParamToNormalized(&self, _: u32, v: f64) -> f64 { v }
    unsafe fn getParamNormalized(&self, id: u32) -> f64 { slot(id).map_or(0.0, |k| self.values.get()[k]) }
    unsafe fn setParamNormalized(&self, id: u32, v: f64) -> tresult {
        let Some(k) = slot(id) else { return kInvalidArgument };
        let mut values = self.values.get();
        values[k] = v;
        self.values.set(values);
        kResultOk
    }
    unsafe fn setComponentHandler(&self, _: *mut IComponentHandler) -> tresult { kResultOk }
    unsafe fn createView(&self, _: *const c_char) -> *mut IPlugView { ptr::null_mut() }
}

const CLASSES: [(TUID, &str, &str, &str); 4] = [
    (GAIN_CID, "Audio Module Class", "Tapeh Test Gain", "Fx|Dynamics"),
    (MONO_CID, "Audio Module Class", "Tapeh Test Mono", "Fx|Mono"),
    (SYNTH_CID, "Audio Module Class", "Tapeh Test Synth", "Instrument|Synth"),
    (CONTROLLER_CID, "Component Controller Class", "Tapeh Test Controller", ""),
];

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory2,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        put("tapehand", &mut (*info).vendor);
        put("", &mut (*info).url);
        put("", &mut (*info).email);
        (*info).flags = PFactoryInfo_::FactoryFlags_::kUnicode as i32;
        kResultOk
    }
    unsafe fn countClasses(&self) -> i32 { CLASSES.len() as i32 }
    unsafe fn getClassInfo(&self, i: i32, info: *mut PClassInfo) -> tresult {
        let Some((cid, category, name, _)) = CLASSES.get(i as usize) else { return kInvalidArgument };
        (*info).cid = *cid;
        (*info).cardinality = PClassInfo_::ClassCardinality_::kManyInstances as i32;
        put(category, &mut (*info).category);
        put(name, &mut (*info).name);
        kResultOk
    }
    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        let made = match *(cid as *const TUID) {
            GAIN_CID => ComWrapper::new(Processor::new(Shape::Stereo)).to_com_ptr::<FUnknown>(),
            MONO_CID => ComWrapper::new(Processor::new(Shape::Mono)).to_com_ptr::<FUnknown>(),
            SYNTH_CID => ComWrapper::new(Processor::new(Shape::Synth)).to_com_ptr::<FUnknown>(),
            CONTROLLER_CID => ComWrapper::new(Controller { values: Cell::new(DEFAULTS) }).to_com_ptr::<FUnknown>(),
            _ => None,
        };
        match made {
            Some(p) => { let p = p.as_ptr(); ((*(*p).vtbl).queryInterface)(p, iid as *const TUID, obj) }
            None => kInvalidArgument,
        }
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, i: i32, info: *mut PClassInfo2) -> tresult {
        let Some((cid, category, name, sub)) = CLASSES.get(i as usize) else { return kInvalidArgument };
        let p = &mut *info;
        p.cid = *cid;
        p.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as i32;
        put(category, &mut p.category);
        put(name, &mut p.name);
        p.classFlags = 0;
        put(sub, &mut p.subCategories);
        // the vendor is the factory's
        put("", &mut p.vendor);
        put("1.2.3", &mut p.version);
        put("VST 3.8.0", &mut p.sdkVersion);
        kResultOk
    }
}

#[cfg(windows)]
#[no_mangle]
extern "system" fn InitDll() -> bool { true }
#[cfg(windows)]
#[no_mangle]
extern "system" fn ExitDll() -> bool { true }
/// The host has to hand over the handle dlopen gave.
#[cfg(target_os = "linux")]
#[no_mangle]
extern "system" fn ModuleEntry(handle: *mut c_void) -> bool { !handle.is_null() }
#[cfg(target_os = "linux")]
#[no_mangle]
extern "system" fn ModuleExit() -> bool { true }
/// The host has to hand over the `CFBundleRef` of the bundle.
#[cfg(target_os = "macos")]
#[no_mangle]
unsafe extern "system" fn bundleEntry(bundle: *const c_void) -> bool {
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFGetTypeID(object: *const c_void) -> usize;
        fn CFBundleGetTypeID() -> usize;
    }
    !bundle.is_null() && CFGetTypeID(bundle) == CFBundleGetTypeID()
}
#[cfg(target_os = "macos")]
#[no_mangle]
extern "system" fn bundleExit() -> bool { true }

#[no_mangle]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory).to_com_ptr::<IPluginFactory>().map_or(ptr::null_mut(), |p| p.into_raw())
}
