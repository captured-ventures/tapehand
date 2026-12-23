//! A `.vst3` file or bundle: its library, and the classes in it.

use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};

use libloading::Library;
use tapehand_plugins::proto::ClassInfo;
use vst3::Steinberg::*;
use vst3::ComPtr;

const EFFECT: &str = "Audio Module Class";

/// A class of the factory.
pub struct Class {
    pub cid: TUID,
    pub info: ClassInfo,
}

/// A loaded library.
pub struct Module {
    pub factory: ComPtr<IPluginFactory>,
}

/// Where a bundle has the library for this system.
const PLACE: &str = if cfg!(windows) { "x86_64-win" } else if cfg!(target_os = "macos") { "MacOS" } else { "x86_64-linux" };

/// The library in a `.vst3`: the file itself (an old layout, Windows only), or in a bundle.
fn library(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() { return Ok(path.to_path_buf()); }
    in_bundle(path).ok_or_else(|| {
        let mut has: Vec<String> = std::fs::read_dir(path.join("Contents")).into_iter().flatten().flatten().filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !["Resources", "_CodeSignature", PLACE].contains(&n.as_str())).collect();
        has.sort();
        format!("it is not for this system: it has no {}Contents/{PLACE}{}", if path.join("Contents").join(PLACE).is_dir() { "library in " } else { "" }, if has.is_empty() { String::new() } else { format!(" (only {})", has.join(", ")) })
    })
}

/// `Contents/<system>/<name>`.
#[cfg(not(target_os = "macos"))]
fn in_bundle(path: &Path) -> Option<PathBuf> {
    let ext = if cfg!(windows) { "vst3" } else { "so" };
    let dir = path.join("Contents").join(PLACE);
    let at = dir.join(path.file_stem()?).with_added_extension(ext);
    if at.is_file() { return Some(at); }
    // a bundle that was renamed
    std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
}
#[cfg(target_os = "macos")]
fn in_bundle(path: &Path) -> Option<PathBuf> { crate::platform::bundle(path).map(|(library, _)| library) }

/// Call the library's entry function, if it has one (false: it refused).
#[cfg(windows)]
unsafe fn enter(lib: &Library, _: *mut c_void, _: &Path) -> bool { unsafe { lib.get::<unsafe extern "system" fn() -> bool>(b"InitDll").map_or(true, |f| f()) } }
/// It wants the bundle it is in.
#[cfg(target_os = "macos")]
unsafe fn enter(lib: &Library, _: *mut c_void, path: &Path) -> bool {
    let bundle = crate::platform::bundle(path).map_or(std::ptr::null_mut(), |(_, b)| b);
    unsafe { lib.get::<unsafe extern "system" fn(*mut c_void) -> bool>(b"bundleEntry").map_or(true, |f| f(bundle)) }
}
/// It wants the handle that dlopen gave.
#[cfg(not(any(windows, target_os = "macos")))]
unsafe fn enter(lib: &Library, handle: *mut c_void, _: &Path) -> bool { unsafe { lib.get::<unsafe extern "system" fn(*mut c_void) -> bool>(b"ModuleEntry").map_or(true, |f| f(handle)) } }

/// NUL-terminated bytes as text.
fn text(b: &[c_char]) -> String {
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    // SAFETY: `c_char` and `u8` have identical size and alignment.
    let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<u8>(), n) };
    String::from_utf8_lossy(bytes).trim().to_string()
}
/// NUL-terminated UTF-16 as text.
pub fn wide_text(b: &[u16]) -> String {
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n]).trim().to_string()
}

/// A class id as 32 hex digits, the way presets and other hosts write it.
pub fn id_text(t: &TUID) -> String {
    let b = t.map(|c| c as u8);
    // On Windows an id is a GUID: its first three fields are stored little-endian.
    let order: [usize; 16] = if cfg!(windows) { [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15] } else { std::array::from_fn(|i| i) };
    order.iter().map(|&i| format!("{:02X}", b[i])).collect()
}

impl Module {
    pub fn load(path: &Path) -> Result<Module, String> {
        let at = library(path)?;
        // SAFETY: this runs the plugin's own code, which is what the program is for.
        unsafe {
            let (lib, handle) = crate::platform::open(&at)?;
            if !enter(lib, handle, path) { return Err("it refused to start".into()); }
            let get = lib.get::<unsafe extern "system" fn() -> *mut IPluginFactory>(b"GetPluginFactory").map_err(|_| "it is not a VST3 plugin (no GetPluginFactory)")?;
            let factory = ComPtr::from_raw(get()).ok_or("it has no plugin factory")?;
            Ok(Module { factory })
        }
    }

    /// The effects and instruments in it.
    pub fn effects(&self) -> Vec<Class> {
        let f = &self.factory;
        let mut out = Vec::new();
        // SAFETY: the factory is alive, and every pointer is to a struct of the asked type.
        unsafe {
            let mut fi: PFactoryInfo = std::mem::zeroed();
            let vendor = if f.getFactoryInfo(&mut fi) == kResultOk { text(&fi.vendor) } else { String::new() };
            let (f2, f3) = (f.cast::<IPluginFactory2>(), f.cast::<IPluginFactory3>());
            for i in 0..f.countClasses().clamp(0, 4096) {
                let mut w: PClassInfoW = std::mem::zeroed();
                let mut a: PClassInfo2 = std::mem::zeroed();
                let mut one: PClassInfo = std::mem::zeroed();
                let (cid, category, mut info) = if f3.as_ref().is_some_and(|f| f.getClassInfoUnicode(i, &mut w) == kResultOk) {
                    (w.cid, text(&w.category), ClassInfo { name: wide_text(&w.name), vendor: wide_text(&w.vendor), version: wide_text(&w.version), categories: text(&w.subCategories), ..Default::default() })
                } else if f2.as_ref().is_some_and(|f| f.getClassInfo2(i, &mut a) == kResultOk) {
                    (a.cid, text(&a.category), ClassInfo { name: text(&a.name), vendor: text(&a.vendor), version: text(&a.version), categories: text(&a.subCategories), ..Default::default() })
                } else if f.getClassInfo(i, &mut one) == kResultOk {
                    (one.cid, text(&one.category), ClassInfo { name: text(&one.name), ..Default::default() })
                } else {
                    continue;
                };
                if category != EFFECT { continue; }
                info.id = id_text(&cid);
                if info.vendor.is_empty() { info.vendor = vendor.clone(); }
                out.push(Class { cid, info });
            }
        }
        out
    }
}
