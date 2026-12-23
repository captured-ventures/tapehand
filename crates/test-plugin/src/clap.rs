//! The CLAP plugins. They are strict: a host that breaks a rule of CLAP's headers they can see
//! gets errors instead of sound. And they do what real ones do: the look-ahead changes when the
//! plugin is activated, which it asks for; the main thread learns of new values in a callback; a
//! preset is taken up by a timer, on macOS by the main dispatch queue; the ports are surround until stereo is chosen.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr};
use std::{ptr, slice};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{clap_event_param_value, CLAP_EVENT_PARAM_VALUE};
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::audio_ports_config::{clap_audio_ports_config, clap_plugin_audio_ports_config, CLAP_EXT_AUDIO_PORTS_CONFIG};
use clap_sys::ext::latency::{clap_plugin_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::params::*;
use clap_sys::ext::preset_load::{clap_host_preset_load, clap_plugin_preset_load, CLAP_EXT_PRESET_LOAD};
use clap_sys::ext::render::{clap_plugin_render, clap_plugin_render_mode, CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE};
use clap_sys::ext::tail::{clap_plugin_tail, CLAP_EXT_TAIL};
use clap_sys::ext::thread_check::{clap_host_thread_check, CLAP_EXT_THREAD_CHECK};
use clap_sys::ext::timer_support::{clap_host_timer_support, clap_plugin_timer_support, CLAP_EXT_TIMER_SUPPORT};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_FILE;
use clap_sys::host::clap_host;
use clap_sys::id::CLAP_INVALID_ID;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::*;
use clap_sys::version::CLAP_VERSION;

use crate::dsp::{plain, slot, Dsp, Shape, DEFAULTS, FAULT, FAULTS, GAIN, HIDDEN, LOOKAHEAD, MAX_LOOKAHEAD, METER, TAIL};

/// Two of the mono plugin that do nothing and have the same name, in different groups.
const TRIMS: [u32; 2] = [3000, 3001];

struct Shared<T>(T);
// SAFETY: constants only.
unsafe impl<T> Sync for Shared<T> {}

static GAIN_IS: Shared<[*const c_char; 4]> = Shared([c"audio-effect".as_ptr(), c"compressor".as_ptr(), c"stereo".as_ptr(), ptr::null()]);
static MONO_IS: Shared<[*const c_char; 3]> = Shared([c"audio-effect".as_ptr(), c"mono".as_ptr(), ptr::null()]);
static SYNTH_IS: Shared<[*const c_char; 2]> = Shared([c"instrument".as_ptr(), ptr::null()]);

const fn descriptor(id: &'static CStr, name: &'static CStr, features: *const *const c_char) -> clap_plugin_descriptor {
    let none = c"".as_ptr();
    clap_plugin_descriptor {
        clap_version: CLAP_VERSION, id: id.as_ptr(), name: name.as_ptr(), vendor: c"tapehand".as_ptr(), url: none, manual_url: none, support_url: none,
        version: c"1.2.3".as_ptr(), description: ptr::null(), features,
    }
}
static PLUGINS: [clap_plugin_descriptor; 3] = [
    descriptor(c"org.tapehand.test.Gain", c"Tapeh Test Gain", GAIN_IS.0.as_ptr()),
    descriptor(c"org.tapehand.test.Mono", c"Tapeh Test Mono", MONO_IS.0.as_ptr()),
    descriptor(c"org.tapehand.test.Synth", c"Tapeh Test Synth", SYNTH_IS.0.as_ptr()),
];
const SHAPES: [Shape; 3] = [Shape::Stereo, Shape::Mono, Shape::Synth];

struct Plugin {
    host: *const clap_host,
    shape: Shape,
    dsp: Dsp,
    /// What the main thread knows of the values.
    shown: Cell<[f64; 3]>,
    preset: RefCell<Option<[f64; 3]>>,
    /// Stereo ports were chosen.
    stereo: Cell<bool>,
    offline: Cell<bool>,
    active: Cell<bool>,
    processing: Cell<bool>,
    /// How often it was activated.
    starts: Cell<u32>,
    steady: Cell<i64>,
    /// The host broke a rule.
    wrong: Cell<bool>,
}

unsafe fn me<'a>(p: *const clap_plugin) -> &'a Plugin { &*((*p).plugin_data as *const Plugin) }

impl Plugin {
    unsafe fn host_ext<T>(&self, id: &CStr) -> Option<&'static T> { ((*self.host).get_extension?(self.host, id.as_ptr()) as *const T).as_ref() }

    fn must(&self, ok: bool, what: &str) {
        if ok || self.wrong.replace(true) { return; }
        eprintln!("the host broke a rule: {what}");
    }

    unsafe fn on_main(&self, what: &str) { self.thread(true, what); }
    unsafe fn on_audio(&self, what: &str) { self.thread(false, what); }
    unsafe fn thread(&self, main: bool, what: &str) {
        let t = self.host_ext::<clap_host_thread_check>(CLAP_EXT_THREAD_CHECK).expect("the host has a thread check");
        self.must((t.is_main_thread.unwrap()(self.host), t.is_audio_thread.unwrap()(self.host)) == (main, !main), what);
    }

    fn channels(&self) -> u32 { match self.shape { Shape::Mono => 1, _ if self.stereo.get() => 2, _ => 6 } }
}

unsafe extern "C" fn init(p: *const clap_plugin) -> bool {
    let s = me(p);
    s.on_main("init is for the main thread");
    let mut id = 0;
    s.host_ext::<clap_host_timer_support>(CLAP_EXT_TIMER_SUPPORT).is_some_and(|t| t.register_timer.unwrap()(s.host, 10, &mut id) && id != CLAP_INVALID_ID)
}
unsafe extern "C" fn destroy(p: *const clap_plugin) {
    assert!(!me(p).active.get(), "destroyed while active");
    drop(Box::from_raw((*p).plugin_data as *mut Plugin));
    drop(Box::from_raw(p.cast_mut()));
}
unsafe extern "C" fn activate(p: *const clap_plugin, rate: f64, min: u32, max: u32) -> bool {
    let s = me(p);
    s.on_main("activate is for the main thread");
    s.must(!s.active.replace(true) && rate == 48_000.0 && min >= 1 && max >= min, "activated twice, or for no real rate and size");
    s.starts.set(s.starts.get() + 1);
    s.dsp.activate();
    true
}
unsafe extern "C" fn deactivate(p: *const clap_plugin) {
    let s = me(p);
    s.on_main("deactivate is for the main thread");
    s.must(s.active.replace(false) && !s.processing.get(), "deactivated while processing, or not active");
}
unsafe extern "C" fn start_processing(p: *const clap_plugin) -> bool {
    let s = me(p);
    s.on_audio("start_processing is for the audio thread");
    s.must(s.active.get() && !s.processing.replace(true), "started while not active");
    true
}
unsafe extern "C" fn stop_processing(p: *const clap_plugin) {
    let s = me(p);
    s.on_audio("stop_processing is for the audio thread");
    s.must(s.processing.replace(false), "stopped, but not started");
}
unsafe extern "C" fn reset(_: *const clap_plugin) {}

unsafe extern "C" fn process(p: *const clap_plugin, d: *const clap_process) -> clap_process_status {
    let (s, d) = (me(p), &*d);
    s.on_audio("process is for the audio thread");
    s.must(s.processing.get() && s.offline.get(), "processing without start_processing or offline mode");
    s.must(d.steady_time >= s.steady.get() && !d.transport.is_null(), "steady_time went back, or there is no transport");
    s.steady.set(d.steady_time + d.frames_count as i64);
    // the smallest normal number, halved
    s.must(std::hint::black_box(f32::MIN_POSITIVE) * std::hint::black_box(0.5) == 0.0, "denormal numbers are not zero on the audio thread");
    let n = d.frames_count as usize;
    // before looking at the values
    if n == 0 { return CLAP_PROCESS_CONTINUE; }
    let list = &*d.in_events;
    for i in 0..list.size.unwrap()(list) {
        let h = list.get.unwrap()(list, i);
        if (*h).type_ != CLAP_EVENT_PARAM_VALUE { continue; }
        let e = &*(h as *const clap_event_param_value);
        s.must((*h).size as usize == size_of::<clap_event_param_value>() && (e.note_id, e.port_index, e.channel, e.key) == (-1, -1, -1, -1), "not an event for everything");
        s.must(e.cookie.is_null() || e.cookie as usize == e.param_id as usize + 1, "another parameter's cookie");
        if let Some(k) = slot(e.param_id) {
            let mut v = s.dsp.values.get();
            // a fault is a whole number: the rest is cut off
            v[k] = if e.param_id == FAULT { e.value.trunc() } else { e.value };
            s.dsp.values.set(v);
            (*s.host).request_callback.unwrap()(s.host);
        }
    }
    // some know only after they ran that they have to be started again
    if s.shape == Shape::Mono && s.starts.get() < 3 { (*s.host).request_restart.unwrap()(s.host); }
    if s.shape == Shape::Synth { return CLAP_PROCESS_CONTINUE; }
    let (ins, outs) = (slice::from_raw_parts(d.audio_inputs, d.audio_inputs_count as usize), slice::from_raw_parts(d.audio_outputs, d.audio_outputs_count as usize));
    let sizes = |b: &[clap_sys::audio_buffer::clap_audio_buffer]| b.iter().map(|b| b.channel_count).collect::<Vec<_>>();
    s.must((sizes(ins), sizes(outs)) == if s.shape == Shape::Mono { (vec![1], vec![1]) } else { (vec![2, 1], vec![2]) }, "not the ports it has");
    if let Some(side) = ins.get(1) { s.must(side.constant_mask == 1 && slice::from_raw_parts(*side.data32, n).iter().all(|v| *v == 0.0), "a side chain that isn't silent"); }
    if s.wrong.get() { return CLAP_PROCESS_ERROR; }
    let of = |b: &clap_sys::audio_buffer::clap_audio_buffer| slice::from_raw_parts(b.data32, b.channel_count as usize);
    let started = s.shape != Shape::Mono || s.starts.get() >= 3 || of(&ins[0]).iter().all(|x| **x == 0.0);
    if started && s.dsp.process(of(&ins[0]), of(&outs[0]), n) { CLAP_PROCESS_CONTINUE } else { CLAP_PROCESS_ERROR }
}

unsafe extern "C" fn on_main_thread(p: *const clap_plugin) {
    let s = me(p);
    s.on_main("on_main_thread is for the main thread");
    s.shown.set(s.dsp.values.get());
    if s.active.get() && s.dsp.values.get()[1].round() as u32 != s.dsp.latency() { (*s.host).request_restart.unwrap()(s.host); }
}

unsafe extern "C" fn param_count(p: *const clap_plugin) -> u32 { if me(p).shape == Shape::Mono { 7 } else { 5 } }
unsafe extern "C" fn param_info(p: *const clap_plugin, i: u32, info: *mut clap_param_info) -> bool {
    let auto = CLAP_PARAM_IS_AUTOMATABLE;
    let (id, name, module, min, max, flags) = match i {
        0 => (GAIN, "Gain", "", -20.0, 20.0, auto),
        1 => (LOOKAHEAD, "Look-ahead", "", 0.0, MAX_LOOKAHEAD, auto),
        2 => (FAULT, "Fault", "", 0.0, (FAULTS.len() - 1) as f64, CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_ENUM),
        3 => (METER, "Meter", "", -60.0, 0.0, CLAP_PARAM_IS_READONLY),
        4 => (HIDDEN, "Hidden", "", 0.0, 1.0, CLAP_PARAM_IS_HIDDEN),
        5 if param_count(p) > 5 => (TRIMS[0], "Trim", "Input", -6.0, 6.0, auto),
        6 if param_count(p) > 5 => (TRIMS[1], "Trim", "/Output/Main/", -6.0, 6.0, auto),
        _ => return false,
    };
    let q = &mut *info;
    (q.id, q.flags, q.cookie, q.min_value, q.max_value) = (id, flags, (id as usize + 1) as *mut c_void, min, max);
    q.default_value = slot(id).map_or(0.0, |k| plain(DEFAULTS)[k]);
    put(name, q.name.as_mut_ptr(), q.name.len());
    put(module, q.module.as_mut_ptr(), q.module.len());
    true
}
unsafe fn put(text: &str, to: *mut c_char, size: usize) {
    let n = text.len().min(size - 1);
    ptr::copy_nonoverlapping(text.as_ptr() as *const c_char, to, n);
    *to.add(n) = 0;
}
unsafe extern "C" fn param_value(p: *const clap_plugin, id: u32, v: *mut f64) -> bool {
    let s = me(p);
    s.on_main("get_value is for the main thread");
    *v = slot(id).map_or(0.0, |k| s.shown.get()[k]);
    true
}
unsafe extern "C" fn param_text(_: *const clap_plugin, id: u32, v: f64, to: *mut c_char, size: u32) -> bool {
    let text = match id {
        GAIN | METER => format!("{v:.1} dB"),
        LOOKAHEAD => format!("{v:.0} samples"),
        FAULT => FAULTS[v as usize].to_string(),
        HIDDEN => return false,
        _ => format!("{v:.1} dB"),
    };
    put(&text, to, size as usize);
    true
}
unsafe extern "C" fn param_parse(_: *const clap_plugin, id: u32, text: *const c_char, v: *mut f64) -> bool {
    let text = CStr::from_ptr(text).to_string_lossy();
    let number = || text.split_whitespace().next()?.parse::<f64>().ok();
    let got = match id {
        // more than it goes to is what it goes to
        GAIN => number().map(|x| x.clamp(-20.0, 20.0)),
        FAULT => FAULTS.iter().position(|f| f.eq_ignore_ascii_case(&text)).map(|i| i as f64),
        // it writes the look-ahead and can't read it, as LSP's plugins do
        _ => None,
    };
    if let Some(x) = got { *v = x; }
    got.is_some()
}
/// Not called: a plugin that is active gets its values in blocks.
unsafe extern "C" fn param_flush(p: *const clap_plugin, _: *const clap_sys::events::clap_input_events, _: *const clap_sys::events::clap_output_events) { me(p).must(false, "flush, while it could be processing"); }

unsafe extern "C" fn port_count(p: *const clap_plugin, input: bool) -> u32 { match (me(p).shape, input) { (Shape::Synth, true) => 0, (Shape::Stereo, true) => 2, _ => 1 } }
unsafe extern "C" fn port(p: *const clap_plugin, i: u32, input: bool, info: *mut clap_audio_port_info) -> bool {
    let s = me(p);
    s.must(!s.active.get(), "ports asked for while active");
    if i >= port_count(p, input) { return false; }
    let q = &mut *info;
    (q.id, q.flags, q.channel_count) = if i == 0 { (0, CLAP_AUDIO_PORT_IS_MAIN, s.channels()) } else { (1, 0, 1) };
    q.port_type = if q.channel_count == 1 { CLAP_PORT_MONO.as_ptr() } else { CLAP_PORT_STEREO.as_ptr() };
    q.in_place_pair = CLAP_INVALID_ID;
    put(if i == 0 { "Main" } else { "Side chain" }, q.name.as_mut_ptr(), q.name.len());
    true
}
unsafe extern "C" fn config_count(_: *const clap_plugin) -> u32 { 2 }
unsafe extern "C" fn config(_: *const clap_plugin, i: u32, c: *mut clap_audio_ports_config) -> bool {
    let (id, channels) = if i == 0 { (60, 6) } else { (20, 2) };
    let c = &mut *c;
    (c.id, c.input_port_count, c.output_port_count, c.has_main_input, c.has_main_output) = (id, 2, 1, true, true);
    (c.main_input_channel_count, c.main_output_channel_count) = (channels, channels);
    true
}
unsafe extern "C" fn config_select(p: *const clap_plugin, id: u32) -> bool {
    let s = me(p);
    s.must(!s.active.get(), "ports changed while active");
    s.stereo.set(id == 20);
    true
}

unsafe extern "C" fn latency(p: *const clap_plugin) -> u32 {
    let s = me(p);
    s.on_main("latency is for the main thread");
    s.must(s.active.get(), "latency asked for while not active");
    s.dsp.latency()
}
unsafe extern "C" fn tail(p: *const clap_plugin) -> u32 { if me(p).shape == Shape::Mono { i32::MAX as u32 } else { TAIL } }
unsafe extern "C" fn hard_realtime(_: *const clap_plugin) -> bool { false }
unsafe extern "C" fn render_mode(p: *const clap_plugin, mode: clap_plugin_render_mode) -> bool { me(p).offline.set(mode == CLAP_RENDER_OFFLINE); true }

/// A preset is three doubles: gain in dB, look-ahead in samples, fault.
unsafe extern "C" fn load_preset(p: *const clap_plugin, kind: u32, location: *const c_char, key: *const c_char) -> bool {
    let s = me(p);
    s.on_main("a preset is for the main thread");
    s.must(kind == CLAP_PRESET_DISCOVERY_LOCATION_FILE as u32 && key.is_null(), "a preset that isn't a file");
    let bytes = CStr::from_ptr(location).to_str().ok().and_then(|f| std::fs::read(f).ok()).unwrap_or_default();
    if bytes.len() != 24 {
        if let Some(f) = s.host_ext::<clap_host_preset_load>(CLAP_EXT_PRESET_LOAD).and_then(|x| x.on_error) { f(s.host, kind, location, key, 0, c"not a preset of Tapeh Test".as_ptr()); }
        return false;
    }
    *s.preset.borrow_mut() = Some(std::array::from_fn(|i| f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())));
    #[cfg(target_os = "macos")]
    {
        // what a plugin's `dispatch_async` to the main queue comes to
        extern "C" {
            static _dispatch_main_q: c_void;
            fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: unsafe extern "C" fn(*mut c_void));
        }
        unsafe extern "C" fn work(p: *mut c_void) { take_up(p as *const clap_plugin); }
        dispatch_async_f(&raw const _dispatch_main_q, p as *mut c_void, work);
    }
    true
}
unsafe fn take_up(p: *const clap_plugin) {
    let s = me(p);
    s.on_main("a preset is taken up on the main thread");
    if let Some(v) = s.preset.take() {
        s.dsp.values.set(v);
        s.shown.set(v);
    }
}
unsafe extern "C" fn on_timer(p: *const clap_plugin, _: u32) {
    me(p).on_main("a timer is for the main thread");
    if cfg!(not(target_os = "macos")) { take_up(p); }
}

unsafe extern "C" fn extension(p: *const clap_plugin, id: *const c_char) -> *const c_void {
    static PARAMS: clap_plugin_params = clap_plugin_params { count: Some(param_count), get_info: Some(param_info), get_value: Some(param_value), value_to_text: Some(param_text), text_to_value: Some(param_parse), flush: Some(param_flush) };
    static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(port_count), get: Some(port) };
    static CONFIGS: clap_plugin_audio_ports_config = clap_plugin_audio_ports_config { count: Some(config_count), get: Some(config), select: Some(config_select) };
    static LATENCY: clap_plugin_latency = clap_plugin_latency { get: Some(latency) };
    static TAILS: clap_plugin_tail = clap_plugin_tail { get: Some(tail) };
    static RENDER: clap_plugin_render = clap_plugin_render { has_hard_realtime_requirement: Some(hard_realtime), set: Some(render_mode) };
    static PRESETS: clap_plugin_preset_load = clap_plugin_preset_load { from_location: Some(load_preset) };
    static TIMER: clap_plugin_timer_support = clap_plugin_timer_support { on_timer: Some(on_timer) };
    let (id, shape) = (CStr::from_ptr(id), me(p).shape);
    if id == CLAP_EXT_PARAMS { return &PARAMS as *const _ as *const c_void; }
    if id == CLAP_EXT_AUDIO_PORTS { return &PORTS as *const _ as *const c_void; }
    if id == CLAP_EXT_AUDIO_PORTS_CONFIG && shape == Shape::Stereo { return &CONFIGS as *const _ as *const c_void; }
    if id == CLAP_EXT_LATENCY { return &LATENCY as *const _ as *const c_void; }
    if id == CLAP_EXT_TAIL { return &TAILS as *const _ as *const c_void; }
    if id == CLAP_EXT_RENDER { return &RENDER as *const _ as *const c_void; }
    // the mono one can't load presets
    if id == CLAP_EXT_PRESET_LOAD && shape == Shape::Stereo { return &PRESETS as *const _ as *const c_void; }
    if id == CLAP_EXT_TIMER_SUPPORT { return &TIMER as *const _ as *const c_void; }
    ptr::null()
}

unsafe extern "C" fn plugin_count(_: *const clap_plugin_factory) -> u32 { PLUGINS.len() as u32 }
unsafe extern "C" fn plugin_descriptor(_: *const clap_plugin_factory, i: u32) -> *const clap_plugin_descriptor { PLUGINS.get(i as usize).map_or(ptr::null(), |d| d) }
unsafe extern "C" fn create(_: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    let Some(i) = PLUGINS.iter().position(|d| CStr::from_ptr(d.id) == CStr::from_ptr(id)) else { return ptr::null() };
    let plugin = Plugin {
        host, shape: SHAPES[i], dsp: Dsp::default(), shown: Cell::new(plain(DEFAULTS)), preset: RefCell::default(), stereo: Cell::new(false), offline: Cell::new(false),
        active: Cell::new(false), processing: Cell::new(false), starts: Cell::new(0), steady: Cell::new(0), wrong: Cell::new(false),
    };
    Box::into_raw(Box::new(clap_plugin {
        desc: &PLUGINS[i], plugin_data: Box::into_raw(Box::new(plugin)) as *mut c_void,
        init: Some(init), destroy: Some(destroy), activate: Some(activate), deactivate: Some(deactivate), start_processing: Some(start_processing), stop_processing: Some(stop_processing),
        reset: Some(reset), process: Some(process), get_extension: Some(extension), on_main_thread: Some(on_main_thread),
    }))
}

unsafe extern "C" fn entry_init(path: *const c_char) -> bool { CStr::from_ptr(path).to_bytes().ends_with(b".clap") }
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    static FACTORY: clap_plugin_factory = clap_plugin_factory { get_plugin_count: Some(plugin_count), get_plugin_descriptor: Some(plugin_descriptor), create_plugin: Some(create) };
    if CStr::from_ptr(id) == CLAP_PLUGIN_FACTORY_ID { &FACTORY as *const _ as *const c_void } else { ptr::null() }
}

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(entry_init), deinit: Some(entry_deinit), get_factory: Some(entry_factory) };
