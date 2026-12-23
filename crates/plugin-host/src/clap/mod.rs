//! A CLAP plugin.
//!
//! Its part of the set-up, in this order: create and `init`; offline rendering; the preset; a
//! stereo configuration of its ports, if it has several.

mod host;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::{clap_audio_port_info, clap_plugin_audio_ports, CLAP_EXT_AUDIO_PORTS};
use clap_sys::ext::audio_ports_config::{clap_audio_ports_config, clap_plugin_audio_ports_config, CLAP_EXT_AUDIO_PORTS_CONFIG};
use clap_sys::ext::latency::{clap_plugin_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::params::*;
use clap_sys::ext::preset_load::{clap_plugin_preset_load, CLAP_EXT_PRESET_LOAD, CLAP_EXT_PRESET_LOAD_COMPAT};
use clap_sys::ext::render::{clap_plugin_render, CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE};
use clap_sys::ext::tail::{clap_plugin_tail, CLAP_EXT_TAIL};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_FILE;
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{clap_process, CLAP_PROCESS_ERROR};
use clap_sys::version::clap_version_is_compatible;
use tapehand_plugins::proto::ClassInfo;

use crate::plugin::{Audio, Face, Info, Opened, Ports, Setup, MAX_PARAMS, SETTLE, SETTLE_PRESET};
use host::{lock, text, Host};

/// The tempo tapeh tells plugins, as it knows none.
const BPM: f64 = 120.0;
const BEATS_PER_BAR: i64 = 4;

/// The library of a `.clap`: the file itself, or on macOS the one in the bundle.
fn library(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() { return Ok(path.to_path_buf()); }
    #[cfg(target_os = "macos")]
    return crate::platform::bundle(path).map(|(library, _)| library).ok_or_else(|| "it has no library in Contents/MacOS".into());
    #[cfg(not(target_os = "macos"))]
    Err(if path.join("Contents").is_dir() { "it is for macOS, not for this system" } else { "it is not a file" }.into())
}

fn factory(path: &Path) -> Result<*const clap_plugin_factory, String> {
    let at = library(path)?;
    let c_path = path_text(path)?;
    // SAFETY: this runs the plugin's own code, which is what the program is for; the symbol is a
    // struct of this type in any CLAP plugin, and it stays loaded.
    unsafe {
        let (lib, _) = crate::platform::open(&at)?;
        let entry = **lib.get::<*const clap_plugin_entry>(b"clap_entry").map_err(|_| "it is not a CLAP plugin (no clap_entry)")?;
        if !clap_version_is_compatible(entry.clap_version) { return Err(format!("it is for an old version of CLAP ({}.{})", entry.clap_version.major, entry.clap_version.minor)); }
        if !entry.init.is_some_and(|f| f(c_path.as_ptr())) { return Err("it refused to start".into()); }
        let f = entry.get_factory.map_or(ptr::null(), |f| f(CLAP_PLUGIN_FACTORY_ID.as_ptr())) as *const clap_plugin_factory;
        if f.is_null() { return Err("it has no plugin factory".into()); }
        Ok(f)
    }
}

fn path_text(p: &Path) -> Result<CString, String> { p.to_str().and_then(|s| CString::new(s).ok()).ok_or_else(|| format!("{} is not a path a plugin can be given", p.display())) }

/// The plugins in it.
fn descriptors(f: *const clap_plugin_factory) -> Vec<ClassInfo> {
    // SAFETY: the factory stays loaded, and gives null or a descriptor that stays too.
    unsafe {
        let (Some(count), Some(get)) = ((*f).get_plugin_count, (*f).get_plugin_descriptor) else { return Vec::new() };
        (0..count(f).min(4096)).filter_map(|i| get(f, i).as_ref()).filter(|d| clap_version_is_compatible(d.clap_version) && !d.id.is_null()).map(|d| info(d)).collect()
    }
}

/// # Safety
/// The descriptor is a plugin's: its texts and its list end where CLAP says they do.
unsafe fn info(d: &clap_plugin_descriptor) -> ClassInfo {
    unsafe {
        let mut features = Vec::new();
        let mut at = d.features;
        while !at.is_null() && !(*at).is_null() && features.len() < 100 {
            features.push(text(*at));
            at = at.add(1);
        }
        ClassInfo { id: text(d.id), name: text(d.name), vendor: text(d.vendor), version: text(d.version), categories: features.join("|") }
    }
}

pub type Factory = *const clap_plugin_factory;

pub fn scan_keep(file: &Path) -> Result<(Vec<ClassInfo>, Factory), String> {
    let f = factory(file)?;
    Ok((descriptors(f), f))
}

struct Clap {
    plugin: *const clap_plugin,
    host: &'static Host,
    params: Option<&'static clap_plugin_params>,
    latency: Option<&'static clap_plugin_latency>,
    tail: Option<&'static clap_plugin_tail>,
    rate: u32,
    max_block: u32,
    /// Frames it has processed since it was made.
    steady: i64,
    in_buffers: Vec<clap_audio_buffer>,
    out_buffers: Vec<clap_audio_buffer>,
    all_cache: RefCell<Option<Vec<(Info, *mut c_void)>>>,
}

/// One of the plugin's extensions.
///
/// # Safety
/// `T` is the struct CLAP defines for this id.
unsafe fn ext<T>(p: *const clap_plugin, id: &CStr) -> Option<&'static T> { unsafe { (*p).get_extension.map_or(ptr::null(), |get| get(p, id.as_ptr()) as *const T).as_ref() } }

pub fn open_with(s: &Setup, cached: Option<Factory>) -> Result<Opened, String> {
    let f = match cached { Some(f) => f, None => factory(s.file)? };
    let class = descriptors(f).into_iter().find(|c| c.id == s.class).ok_or_else(|| format!("it has no plugin with id {}", s.class))?;
    let id = CString::new(class.id.as_str()).map_err(|_| "its id has a NUL in it")?;
    // SAFETY: calls into the plugin in the order CLAP's headers give, on one thread, with
    // pointers to live objects of the declared types.
    unsafe {
        let host = Host::new();
        let p = (*f).create_plugin.map_or(ptr::null(), |make| make(f, &host.clap, id.as_ptr()));
        if p.is_null() { return Err("it could not be created".into()); }
        host.made(p);
        if !(*p).init.is_some_and(|init| init(p)) { return Err("it could not be started".into()); }
        if let Some(r) = ext::<clap_plugin_render>(p, CLAP_EXT_RENDER) {
            if r.has_hard_realtime_requirement.is_some_and(|f| f(p)) { return Err("it only works in real time, and tapeh renders faster or slower than that".into()); }
            if let Some(set) = r.set { set(p, CLAP_RENDER_OFFLINE); }
        }
        let mut face = Clap {
            plugin: p,
            host,
            params: ext(p, CLAP_EXT_PARAMS),
            latency: ext(p, CLAP_EXT_LATENCY),
            tail: ext(p, CLAP_EXT_TAIL),
            rate: s.rate,
            max_block: s.max_block,
            steady: 0,
            in_buffers: Vec::new(),
            out_buffers: Vec::new(),
            all_cache: RefCell::new(None),
        };
        if let Some(file) = s.preset { face.preset(file)?; }
        face.settle(if s.preset.is_some() { SETTLE_PRESET } else { SETTLE });
        let (ins, outs) = face.arrange()?;
        face.in_buffers.reserve(ins.len());
        face.out_buffers.reserve(outs.len());
        Ok(Opened { face: Box::new(face), class, ins, outs, notes: Vec::new() })
    }
}

/// How well a pair of main ports suits a stereo host; None: not at all.
fn suits(ins: usize, outs: usize) -> Option<usize> { ((1..=2).contains(&ins) && (1..=2).contains(&outs)).then_some(ins + 2 * outs) }

impl Clap {
    /// CLAP has no preset files of its own: a plugin reads the ones it writes.
    fn preset(&mut self, file: &Path) -> Result<(), String> {
        std::fs::File::open(file).map_err(|e| format!("cannot read the preset {}: {e}", file.display()))?;
        let path = path_text(file)?;
        // SAFETY: as in `open`.
        unsafe {
            let load = ext::<clap_plugin_preset_load>(self.plugin, CLAP_EXT_PRESET_LOAD).or_else(|| ext(self.plugin, CLAP_EXT_PRESET_LOAD_COMPAT)).and_then(|x| x.from_location)
                .ok_or("as a CLAP plugin it can't load preset files: set its parameters, or use its VST3 version if there is one")?;
            if load(self.plugin, CLAP_PRESET_DISCOVERY_LOCATION_FILE as u32, path.as_ptr(), ptr::null()) { return Ok(()); }
        }
        let why = lock(&self.host.preset_error).clone();
        Err(format!("it did not take the preset {}{}", file.display(), if why.is_empty() { " (it reads only files in its own format)".into() } else { format!(": {why}") }))
    }

    /// The channels of its ports in one direction.
    fn ports(&self, input: bool) -> Vec<usize> {
        // SAFETY: as in `open`; the info is plain data the plugin fills in.
        unsafe {
            // without the extension it has none
            let Some(x) = ext::<clap_plugin_audio_ports>(self.plugin, CLAP_EXT_AUDIO_PORTS) else { return Vec::new() };
            let (Some(count), Some(get)) = (x.count, x.get) else { return Vec::new() };
            (0..count(self.plugin, input).min(64)).map(|i| {
                let mut info: clap_audio_port_info = zeroed();
                if get(self.plugin, i, input, &mut info) { info.channel_count.min(64) as usize } else { 0 }
            }).collect()
        }
    }

    /// Choose the ports nearest to stereo in and out, and return the channels of all.
    fn arrange(&self) -> Result<(Vec<usize>, Vec<usize>), String> {
        let main = |v: &[usize]| v.first().copied().unwrap_or(0);
        let (mut ins, mut outs) = (self.ports(true), self.ports(false));
        // SAFETY: as in `ports`; it is not active yet.
        unsafe {
            if let Some(clap_plugin_audio_ports_config { count: Some(count), get: Some(get), select: Some(select) }) = ext(self.plugin, CLAP_EXT_AUDIO_PORTS_CONFIG) {
                let best = (0..count(self.plugin).min(256)).filter_map(|i| {
                    let mut c: clap_audio_ports_config = zeroed();
                    if !get(self.plugin, i, &mut c) || !c.has_main_input || !c.has_main_output { return None; }
                    Some((suits(c.main_input_channel_count as usize, c.main_output_channel_count as usize)?, c.id))
                    // the first of the best
                }).rev().max_by_key(|(n, _)| *n);
                if let Some((_, id)) = best.filter(|(n, _)| Some(*n) > suits(main(&ins), main(&outs))) {
                    if select(self.plugin, id) { (ins, outs) = (self.ports(true), self.ports(false)); }
                }
            }
        }
        if outs.is_empty() { return Err("it puts out no audio".into()); }
        if ins.is_empty() { return Err("it takes no audio: it is an instrument or a generator, and only effects can be inserts".into()); }
        if suits(main(&ins), main(&outs)).is_none() { return Err(format!("it does not work in stereo (it has {} channels in and {} out)", main(&ins), main(&outs))); }
        Ok((ins, outs))
    }

    /// Every parameter, with the pointer it finds it by.
    fn all(&self) -> Vec<(Info, *mut c_void)> {
        let Some(clap_plugin_params { count: Some(count), get_info: Some(get), .. }) = self.params else { return Vec::new() };
        let mut all = Vec::new();
        let mut paths = Vec::new();
        // SAFETY: as in `ports`.
        for i in 0..unsafe { count(self.plugin) }.min(MAX_PARAMS) {
            let mut p: clap_param_info = unsafe { zeroed() };
            if !unsafe { get(self.plugin, i, &mut p) } { continue; }
            let real = p.min_value.is_finite() && p.max_value.is_finite() && p.min_value <= p.max_value;
            let (min, max) = if real { (p.min_value, p.max_value) } else { (0.0, 0.0) };
            let whole = p.flags & CLAP_PARAM_IS_STEPPED != 0;
            paths.push(chars(&p.module).split('/').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
            all.push((Info {
                id: p.id, title: chars(&p.name), units: String::new(), min, max, default: p.default_value,
                steps: if whole { (max - min).min(i32::MAX as f64) as i32 } else { 0 },
                whole, shown: real && p.flags & (CLAP_PARAM_IS_READONLY | CLAP_PARAM_IS_HIDDEN) == 0,
            }, p.cookie));
        }
        // names need not be unique; with the group they are in they mostly are
        let mut times: HashMap<String, usize> = HashMap::new();
        for (p, _) in &all { if p.shown { *times.entry(p.title.to_lowercase()).or_default() += 1; } }
        for ((p, _), path) in all.iter_mut().zip(paths) {
            if times.get(&p.title.to_lowercase()).is_some_and(|n| *n > 1) && !path.is_empty() { p.title = format!("{path} {}", p.title); }
        }
        all
    }

    fn with_all<R>(&self, f: impl FnOnce(&[(Info, *mut c_void)]) -> R) -> R {
        if self.host.take_params_dirty() { *self.all_cache.borrow_mut() = None; }
        let mut cache = self.all_cache.borrow_mut();
        let slice = cache.get_or_insert_with(|| self.all());
        f(slice)
    }
}

/// NUL-terminated characters as text.
fn chars(b: &[c_char]) -> String {
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    // SAFETY: `c_char` and `u8` have identical size and alignment.
    let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<u8>(), n) };
    String::from_utf8_lossy(bytes).trim().to_string()
}

/// Fill pre-allocated buffers for one call into the plugin (zero allocations). `silent`: all but
/// the first hold only zeros.
fn fill_buffers(p: &mut Ports, silent: bool, out: &mut Vec<clap_audio_buffer>) {
    out.clear();
    out.extend(p.pointers().iter_mut().enumerate().map(|(i, c)| clap_audio_buffer {
        data32: c.as_mut_ptr(),
        data64: ptr::null_mut(),
        channel_count: c.len() as u32,
        latency: 0,
        constant_mask: if silent && i > 0 { 1u64.checked_shl(c.len() as u32).unwrap_or(0).wrapping_sub(1) } else { 0 },
    }));
}

fn header<T>(kind: clap_event_type) -> clap_event_header { clap_event_header { size: size_of::<T>() as u32, time: 0, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: kind, flags: 0 } }

unsafe extern "C" fn events_size(l: *const clap_input_events) -> u32 { unsafe { (&*((*l).ctx as *const Vec<clap_event_param_value>)).len() as u32 } }
unsafe extern "C" fn events_get(l: *const clap_input_events, i: u32) -> *const clap_event_header {
    unsafe { (&*((*l).ctx as *const Vec<clap_event_param_value>)).get(i as usize).map_or(ptr::null(), |e| &e.header) }
}
/// What it reports is read from it when it is wanted.
unsafe extern "C" fn events_drop(_: *const clap_output_events, _: *const clap_event_header) -> bool { true }

fn transport(rate: u32, time: i64) -> clap_event_transport {
    let seconds = time as f64 / rate as f64;
    let beats = seconds * BPM / 60.0;
    let bar = (beats / BEATS_PER_BAR as f64).floor() as i64;
    clap_event_transport {
        header: header::<clap_event_transport>(CLAP_EVENT_TRANSPORT),
        flags: CLAP_TRANSPORT_HAS_TEMPO | CLAP_TRANSPORT_HAS_BEATS_TIMELINE | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE | CLAP_TRANSPORT_HAS_TIME_SIGNATURE | CLAP_TRANSPORT_IS_PLAYING,
        song_pos_beats: (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64,
        song_pos_seconds: (seconds * CLAP_SECTIME_FACTOR as f64).round() as i64,
        tempo: BPM,
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: bar * BEATS_PER_BAR * CLAP_BEATTIME_FACTOR,
        bar_number: bar as i32,
        tsig_num: BEATS_PER_BAR as u16,
        tsig_denom: 4,
    }
}

impl Face for Clap {
    fn infos(&self) -> Vec<Info> { self.with_all(|all| all.iter().map(|(p, _)| p.clone()).collect()) }

    fn value(&self, id: u32) -> Option<f64> {
        let mut v = 0.0;
        // SAFETY: as in `open`.
        self.params.and_then(|x| x.get_value).filter(|get| unsafe { get(self.plugin, id, &mut v) })?;
        Some(v)
    }

    fn text(&self, id: u32, value: f64) -> String {
        let mut b = [0 as c_char; 256];
        // SAFETY: the buffer is as large as it is said to be.
        let ok = self.params.and_then(|x| x.value_to_text).is_some_and(|f| unsafe { f(self.plugin, id, value, b.as_mut_ptr(), b.len() as u32) });
        if ok { chars(&b) } else { String::new() }
    }

    fn parse(&self, id: u32, text: &str) -> Option<f64> {
        let (t, mut v) = (CString::new(text).ok()?, 0.0);
        // SAFETY: as in `open`.
        self.params.and_then(|x| x.text_to_value).filter(|f| unsafe { f(self.plugin, id, t.as_ptr(), &mut v) })?;
        Some(v)
    }

    fn start(&mut self) -> Result<(), String> {
        *self.all_cache.borrow_mut() = None;
        let p = self.plugin;
        // SAFETY: as in `open`; it is not active.
        unsafe {
            if !(*p).activate.is_some_and(|f| f(p, self.rate as f64, 1, self.max_block)) { return Err(format!("it could not be activated at {} Hz", self.rate)); }
            if !self.host.as_audio(|| (*p).start_processing.is_none_or(|f| f(p))) {
                if let Some(f) = (*p).deactivate { f(p); }
                return Err("it refused to start processing".into());
            }
        }
        self.host.callbacks();
        Ok(())
    }

    fn stop(&mut self) {
        let p = self.plugin;
        // SAFETY: as in `open`; it is active.
        unsafe {
            self.host.as_audio(|| if let Some(f) = (*p).stop_processing { f(p) });
            if let Some(f) = (*p).deactivate { f(p); }
        }
    }

    fn block(&mut self, audio: &mut Audio, n: usize, params: &[(u32, f64)], time: i64) -> Result<(), String> {
        let mut events: Vec<clap_event_param_value> = Vec::new();
        if !params.is_empty() {
            events = self.with_all(|all| {
                params.iter().map(|&(id, v)| {
                    let (whole, cookie) = all.iter().find(|(p, _)| p.id == id).map_or((false, ptr::null_mut()), |(p, c)| (p.whole, *c));
                    clap_event_param_value {
                        header: header::<clap_event_param_value>(CLAP_EVENT_PARAM_VALUE),
                        param_id: id, cookie, note_id: -1, port_index: -1, channel: -1, key: -1,
                        // the plugin cuts off what is behind the point
                        value: if whole { v.round() } else { v },
                    }
                }).collect()
            });
        }
        let in_events = clap_input_events { ctx: &mut events as *mut Vec<clap_event_param_value> as *mut c_void, size: Some(events_size), get: Some(events_get) };
        let out_events = clap_output_events { ctx: ptr::null_mut(), try_push: Some(events_drop) };
        let transport = transport(self.rate, time);
        fill_buffers(&mut audio.inputs, true, &mut self.in_buffers);
        fill_buffers(&mut audio.outputs, false, &mut self.out_buffers);
        let process = clap_process {
            steady_time: self.steady,
            frames_count: n as u32,
            transport: &transport,
            audio_inputs: self.in_buffers.as_ptr(),
            audio_outputs: self.out_buffers.as_mut_ptr(),
            audio_inputs_count: self.in_buffers.len() as u32,
            audio_outputs_count: self.out_buffers.len() as u32,
            in_events: &in_events,
            out_events: &out_events,
        };
        let p = self.plugin;
        // SAFETY: `process` points to live buffers of at least `n` frames and to live events.
        let status = self.host.as_audio(|| unsafe { (*p).process.map_or(CLAP_PROCESS_ERROR, |f| f(p, &process)) });
        self.steady += n as i64;
        if status == CLAP_PROCESS_ERROR { return Err(String::new()); }
        self.host.callbacks();
        Ok(())
    }

    // SAFETY: as in `open`; it is active.
    fn latency(&self) -> u32 { self.latency.and_then(|x| x.get).map_or(0, |f| unsafe { f(self.plugin) }) }

    fn tail(&self) -> Option<u32> {
        // SAFETY: as in `open`.
        let n = self.tail.and_then(|x| x.get).map(|f| unsafe { f(self.plugin) })?;
        // the header says "infinite" with any number from here on
        (n < i32::MAX as u32).then_some(n)
    }

    fn settle(&self, time: Duration) {
        crate::platform::settle(time, || {
            self.host.callbacks();
            self.host.timers();
        });
        *self.all_cache.borrow_mut() = None;
    }

    fn wants_restart(&self) -> bool { self.host.wants_restart() }

    fn close(&mut self) {
        // SAFETY: as in `open`; nothing of the plugin is called afterwards.
        unsafe { if let Some(f) = (*self.plugin).destroy { f(self.plugin); } }
        self.host.made(ptr::null());
    }
}
