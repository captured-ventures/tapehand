//! What a CLAP plugin asks of its host. There is one plugin, and one thread that is by turns
//! CLAP's main thread and its audio thread; a plugin may call from threads of its own too, so
//! what they can reach is atomic or locked.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use clap_sys::ext::audio_ports::{clap_host_audio_ports, CLAP_EXT_AUDIO_PORTS};
use clap_sys::ext::audio_ports_config::{clap_host_audio_ports_config, CLAP_EXT_AUDIO_PORTS_CONFIG};
use clap_sys::ext::latency::{clap_host_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::log::{clap_host_log, clap_log_severity, CLAP_EXT_LOG, CLAP_LOG_WARNING};
use clap_sys::ext::params::{clap_host_params, clap_param_clear_flags, clap_param_rescan_flags, CLAP_EXT_PARAMS};
use clap_sys::ext::preset_load::{clap_host_preset_load, CLAP_EXT_PRESET_LOAD, CLAP_EXT_PRESET_LOAD_COMPAT};
use clap_sys::ext::state::{clap_host_state, CLAP_EXT_STATE};
use clap_sys::ext::tail::{clap_host_tail, CLAP_EXT_TAIL};
use clap_sys::ext::thread_check::{clap_host_thread_check, CLAP_EXT_THREAD_CHECK};
use clap_sys::ext::timer_support::{clap_host_timer_support, clap_plugin_timer_support, CLAP_EXT_TIMER_SUPPORT};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use clap_sys::version::CLAP_VERSION;

struct Timer {
    id: clap_id,
    every: Duration,
    next: Instant,
}

#[derive(Default)]
struct Timers {
    last: clap_id,
    all: Vec<Timer>,
}

/// The host. It is never freed: a plugin may hold on to it to the end.
pub struct Host {
    pub clap: clap_host,
    main: ThreadId,
    /// The thread is the audio thread now.
    audio: AtomicBool,
    callback: AtomicBool,
    restart: AtomicBool,
    params_dirty: AtomicBool,
    plugin: AtomicPtr<clap_plugin>,
    timers: Mutex<Timers>,
    /// What the plugin said of the preset it could not load.
    pub preset_error: Mutex<String>,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

/// A C string as text; "" for none.
///
/// # Safety
/// `s` is null or NUL-terminated.
pub unsafe fn text(s: *const c_char) -> String { if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().trim().to_string() } }

impl Host {
    pub fn new() -> &'static Host {
        const VERSION: &CStr = match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) { Ok(s) => s, Err(_) => c"" };
        let host = Box::leak(Box::new(Host {
            clap: clap_host {
                clap_version: CLAP_VERSION,
                host_data: ptr::null_mut(),
                name: c"tapehand".as_ptr(),
                vendor: c"tapehand".as_ptr(),
                url: c"".as_ptr(),
                version: VERSION.as_ptr(),
                get_extension: Some(get_extension),
                request_restart: Some(request_restart),
                // it processes whenever there is something to process
                request_process: Some(nothing),
                request_callback: Some(request_callback),
            },
            main: std::thread::current().id(),
            audio: AtomicBool::new(false),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            params_dirty: AtomicBool::new(false),
            plugin: AtomicPtr::new(ptr::null_mut()),
            timers: Mutex::default(),
            preset_error: Mutex::default(),
        }));
        host.clap.host_data = host as *mut Host as *mut c_void;
        host
    }

    /// The plugin made with this host.
    pub fn made(&self, plugin: *const clap_plugin) { self.plugin.store(plugin.cast_mut(), Ordering::Release); }

    /// Run a call that belongs to the audio thread.
    pub fn as_audio<T>(&self, f: impl FnOnce() -> T) -> T {
        // Only the main thread writes `audio`, and `is_main`/`is_audio` only act on it on the main thread.
        self.audio.store(true, Ordering::Relaxed);
        let r = f();
        self.audio.store(false, Ordering::Relaxed);
        r
    }

    /// Give the plugin the turn on the main thread it asked for.
    pub fn callbacks(&self) {
        if !self.callback.load(Ordering::Relaxed) || !self.callback.swap(false, Ordering::AcqRel) { return; }
        let p = self.plugin.load(Ordering::Acquire);
        // SAFETY: the plugin is alive as long as the main loop runs; this is its main thread.
        unsafe { if let Some(f) = p.as_ref().and_then(|p| p.on_main_thread) { f(p); } }
    }

    /// Fire the timers that are due.
    pub fn timers(&self) {
        let now = Instant::now();
        let due: Vec<clap_id> = lock(&self.timers).all.iter_mut().filter(|t| t.next <= now).map(|t| { t.next = now + t.every; t.id }).collect();
        if due.is_empty() { return; }
        let p = self.plugin.load(Ordering::Acquire);
        // SAFETY: as in `callbacks`; the extension is a struct of this type, or null.
        unsafe {
            let ext = p.as_ref().and_then(|p| p.get_extension).map_or(ptr::null(), |get| get(p, CLAP_EXT_TIMER_SUPPORT.as_ptr())) as *const clap_plugin_timer_support;
            let Some(fire) = ext.as_ref().and_then(|t| t.on_timer) else { return };
            for id in due {
                // one may have ended another
                if lock(&self.timers).all.iter().any(|t| t.id == id) { fire(p, id); }
            }
        }
    }

    /// Did it ask to be started again? Forgets it.
    pub fn wants_restart(&self) -> bool { self.restart.load(Ordering::Relaxed) && self.restart.swap(false, Ordering::AcqRel) }

    /// Did it ask for its parameter list to be rescanned? Forgets it.
    pub fn take_params_dirty(&self) -> bool { self.params_dirty.load(Ordering::Relaxed) && self.params_dirty.swap(false, Ordering::AcqRel) }
}

/// SAFETY of all below: the plugin calls them with the host it was given.
unsafe fn me<'a>(host: *const clap_host) -> &'a Host { unsafe { &*((*host).host_data as *const Host) } }

unsafe extern "C" fn nothing(_: *const clap_host) {}
unsafe extern "C" fn request_restart(h: *const clap_host) { unsafe { me(h) }.restart.store(true, Ordering::Release); }
unsafe extern "C" fn request_callback(h: *const clap_host) { unsafe { me(h) }.callback.store(true, Ordering::Release); }

/// An extension's functions, handed out as the plugin wants them.
struct Shared<T>(T);
// SAFETY: function pointers only.
unsafe impl<T> Sync for Shared<T> {}
impl<T> Shared<T> {
    const fn get(&'static self) -> *const c_void { &self.0 as *const T as *const c_void }
}

static LOG: Shared<clap_host_log> = Shared(clap_host_log { log: Some(log) });
static THREADS: Shared<clap_host_thread_check> = Shared(clap_host_thread_check { is_main_thread: Some(is_main), is_audio_thread: Some(is_audio) });
static PARAMS: Shared<clap_host_params> = Shared(clap_host_params { rescan: Some(rescan_params), clear: Some(clear_param), request_flush: Some(nothing) });
static LATENCY: Shared<clap_host_latency> = Shared(clap_host_latency { changed: Some(nothing) });
static TAIL: Shared<clap_host_tail> = Shared(clap_host_tail { changed: Some(nothing) });
static STATE: Shared<clap_host_state> = Shared(clap_host_state { mark_dirty: Some(nothing) });
static PORTS: Shared<clap_host_audio_ports> = Shared(clap_host_audio_ports { is_rescan_flag_supported: Some(no_rescan), rescan: Some(rescan_ports) });
static CONFIGS: Shared<clap_host_audio_ports_config> = Shared(clap_host_audio_ports_config { rescan: Some(nothing) });
static PRESETS: Shared<clap_host_preset_load> = Shared(clap_host_preset_load { on_error: Some(preset_failed), loaded: Some(preset_loaded) });
static TIMERS: Shared<clap_host_timer_support> = Shared(clap_host_timer_support { register_timer: Some(register_timer), unregister_timer: Some(unregister_timer) });

unsafe extern "C" fn get_extension(_: *const clap_host, id: *const c_char) -> *const c_void {
    if id.is_null() { return ptr::null(); }
    let id = unsafe { CStr::from_ptr(id) };
    let known: [(&CStr, *const c_void); 11] = [
        (CLAP_EXT_LOG, LOG.get()),
        (CLAP_EXT_THREAD_CHECK, THREADS.get()),
        (CLAP_EXT_PARAMS, PARAMS.get()),
        (CLAP_EXT_LATENCY, LATENCY.get()),
        (CLAP_EXT_TAIL, TAIL.get()),
        (CLAP_EXT_STATE, STATE.get()),
        (CLAP_EXT_AUDIO_PORTS, PORTS.get()),
        (CLAP_EXT_AUDIO_PORTS_CONFIG, CONFIGS.get()),
        (CLAP_EXT_PRESET_LOAD, PRESETS.get()),
        (CLAP_EXT_PRESET_LOAD_COMPAT, PRESETS.get()),
        (CLAP_EXT_TIMER_SUPPORT, TIMERS.get()),
    ];
    known.iter().find(|(k, _)| *k == id).map_or(ptr::null(), |(_, p)| *p)
}

/// What matters goes to stderr, whose end is quoted when a plugin dies.
unsafe extern "C" fn log(_: *const clap_host, severity: clap_log_severity, msg: *const c_char) { if severity >= CLAP_LOG_WARNING { eprintln!("{}", unsafe { text(msg) }); } }

unsafe extern "C" fn is_main(h: *const clap_host) -> bool {
    let h = unsafe { me(h) };
    std::thread::current().id() == h.main && !h.audio.load(Ordering::Relaxed)
}
unsafe extern "C" fn is_audio(h: *const clap_host) -> bool {
    let h = unsafe { me(h) };
    std::thread::current().id() == h.main && h.audio.load(Ordering::Relaxed)
}

unsafe extern "C" fn rescan_params(h: *const clap_host, _: clap_param_rescan_flags) { unsafe { me(h) }.params_dirty.store(true, Ordering::Release); }
unsafe extern "C" fn clear_param(h: *const clap_host, _: clap_id, _: clap_param_clear_flags) { unsafe { me(h) }.params_dirty.store(true, Ordering::Release); }
// The ports are asked for once, before the first start.
unsafe extern "C" fn no_rescan(_: *const clap_host, _: u32) -> bool { false }
unsafe extern "C" fn rescan_ports(_: *const clap_host, _: u32) {}

unsafe extern "C" fn preset_failed(h: *const clap_host, _: u32, _: *const c_char, _: *const c_char, os_error: i32, msg: *const c_char) {
    let mut said = unsafe { text(msg) };
    if said.is_empty() && os_error != 0 { said = std::io::Error::from_raw_os_error(os_error).to_string(); }
    *lock(&unsafe { me(h) }.preset_error) = said;
}
unsafe extern "C" fn preset_loaded(_: *const clap_host, _: u32, _: *const c_char, _: *const c_char) {}

unsafe extern "C" fn register_timer(h: *const clap_host, period_ms: u32, id: *mut clap_id) -> bool {
    if id.is_null() { return false; }
    let mut t = lock(&unsafe { me(h) }.timers);
    t.last += 1;
    let (n, every) = (t.last, Duration::from_millis(period_ms.max(1) as u64));
    t.all.push(Timer { id: n, every, next: Instant::now() + every });
    unsafe { *id = n; }
    true
}
unsafe extern "C" fn unregister_timer(h: *const clap_host, id: clap_id) -> bool {
    let mut t = lock(&unsafe { me(h) }.timers);
    let n = t.all.len();
    t.all.retain(|t| t.id != id);
    t.all.len() < n
}
