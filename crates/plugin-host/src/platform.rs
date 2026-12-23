//! What differs between the systems.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::time::{Duration, Instant};

use libloading::Library;

/// The real stdout, for the protocol; anything a plugin prints from now on goes to stderr.
#[cfg(unix)]
pub fn take_stdout() -> io::Result<File> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain descriptor calls; the new descriptor is owned by the File alone.
    unsafe {
        let mine = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
        if mine < 0 || libc::dup2(2, 1) < 0 { return Err(io::Error::last_os_error()); }
        Ok(File::from_raw_fd(mine))
    }
}

/// As on Unix. A C runtime takes the standard handles when it starts, and plugins bring their
/// own or load the shared one after this; a runtime that was there before would still write to
/// the pipe, which `tapeh` notices ([tapehand_plugins::proto]).
#[cfg(windows)]
pub fn take_stdout() -> io::Result<File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    // SAFETY: the stdout handle is given to the File alone: from here on the process's stdout is stderr's.
    unsafe {
        let mine = GetStdHandle(STD_OUTPUT_HANDLE);
        if mine.is_null() || mine == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
        let err = GetStdHandle(STD_ERROR_HANDLE);
        if err.is_null() || err == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
        if SetStdHandle(STD_OUTPUT_HANDLE, err) == 0 { return Err(io::Error::last_os_error()); }
        Ok(File::from_raw_handle(mine))
    }
}

/// Once, before a plugin is loaded.
pub fn prepare() {
    #[cfg(windows)]
    // SAFETY: called once, on the main thread, before anything else runs.
    unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX};
        // a crash or a missing DLL ends the process instead of asking someone who isn't there
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }
    flush_denormals();
}

/// Denormal numbers become zero, as on the audio thread of any host: plugins count on it.
fn flush_denormals() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: sets the FTZ and DAZ bits of this thread's MXCSR, nothing else.
    unsafe {
        let mut csr: u32 = 0;
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack));
        csr |= 0x8040;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack));
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: sets the FZ bit of this thread's FPCR, nothing else.
    unsafe {
        let mut fpcr: u64;
        std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack));
        fpcr |= 1 << 24;
        std::arch::asm!("msr fpcr, {}", in(reg) fpcr, options(nomem, nostack));
    }
}

/// Let a plugin finish what it does "later": on Windows such work arrives as window messages on
/// this thread, on macOS through the main thread's run loop (its main dispatch queue too);
/// elsewhere on a thread of its own, or when `work` is called.
pub fn settle(time: Duration, mut work: impl FnMut()) {
    let until = Instant::now() + time;
    loop {
        #[cfg(windows)]
        // SAFETY: an ordinary message loop on the thread that owns the windows.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
            let mut m: MSG = std::mem::zeroed();
            while PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        #[cfg(target_os = "macos")]
        // SAFETY: called on the main thread; each call returns after one piece of work, or at once.
        unsafe {
            use core_foundation_sys::runloop::{kCFRunLoopDefaultMode, kCFRunLoopRunHandledSource, CFRunLoopRunInMode};
            while CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, 1) == kCFRunLoopRunHandledSource && Instant::now() < until {}
        }
        work();
        if Instant::now() >= until { return; }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Load a plugin's library, and its handle. It is never unloaded: the process loads one and ends.
///
/// # Safety
/// This runs the plugin's own code, which is what the program is for.
pub unsafe fn open(at: &Path) -> Result<(&'static Library, *mut c_void), String> {
    let r = unsafe { load(at) };
    r.map(|(lib, handle)| (&*Box::leak(Box::new(lib)), handle)).map_err(|e| {
        let why = cause(&e);
        format!("cannot load {}: {}", at.file_name().unwrap_or(at.as_os_str()).display(), other_processor(&why).or_else(|| if cfg!(windows) { other_machine(at) } else { None }).unwrap_or(why))
    })
}

/// What macOS says of a library for another processor, without the list of places it looked in:
/// `… (mach-o file, but is an incompatible architecture (have 'x86_64', need 'arm64e' or 'arm64')), …`.
fn other_processor(why: &str) -> Option<String> {
    let has = why.split_once("incompatible architecture (have '")?.1.split_once('\'')?.0;
    Some(not_for_this(&has.replace(',', " and ")))
}
fn not_for_this(has: &str) -> String { format!("it is for another kind of processor: it has {has}, and this tapeh-plugin-host is {}", if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" }) }

/// The same for a Windows library, from its header: Windows itself only says that it is not a
/// valid application.
fn other_machine(at: &Path) -> Option<String> {
    use std::io::Read;
    let mut b = Vec::new();
    File::open(at).ok()?.take(4096).read_to_end(&mut b).ok()?;
    machine(&b).filter(|m| *m != "x86_64").map(not_for_this)
}
fn machine(b: &[u8]) -> Option<&'static str> {
    let pe = u32::from_le_bytes(b.get(0x3c..0x40)?.try_into().ok()?) as usize;
    match b.get(pe..)?.get(..6)? {
        [b'P', b'E', 0, 0, 0x4c, 0x01] => Some("x86 (32-bit)"),
        [b'P', b'E', 0, 0, 0x64, 0xaa] => Some("arm64"),
        [b'P', b'E', 0, 0, 0x64, 0x86] => Some("x86_64"),
        _ => None,
    }
}

/// A bundle on macOS: the library its `Info.plist` names, and the `CFBundleRef` a VST3 plugin
/// is given. The reference is never released, as the library is never unloaded.
#[cfg(target_os = "macos")]
pub fn bundle(path: &Path) -> Option<(PathBuf, *mut c_void)> {
    use core_foundation_sys::base::{kCFAllocatorDefault, CFRelease};
    use core_foundation_sys::bundle::{CFBundleCopyExecutableURL, CFBundleCreate};
    use core_foundation_sys::url::{CFURLCreateFromFileSystemRepresentation, CFURLGetFileSystemRepresentation};
    use std::os::unix::ffi::OsStrExt;
    let p = path.as_os_str().as_bytes();
    let mut at = [0u8; 4096];
    // SAFETY: every pointer is to a live object of the declared type, and what is created or
    // copied here is released once.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(kCFAllocatorDefault, p.as_ptr(), p.len() as _, 1);
        if url.is_null() { return None; }
        let bundle = CFBundleCreate(kCFAllocatorDefault, url);
        CFRelease(url.cast());
        if bundle.is_null() { return None; }
        let library = CFBundleCopyExecutableURL(bundle);
        if library.is_null() { return None; }
        let ok = CFURLGetFileSystemRepresentation(library, 1, at.as_mut_ptr(), at.len() as _) != 0;
        CFRelease(library.cast());
        let n = at.iter().position(|c| *c == 0)?;
        ok.then(|| (PathBuf::from(std::ffi::OsStr::from_bytes(&at[..n])), bundle.cast()))
    }
}

#[cfg(windows)]
unsafe fn load(at: &Path) -> Result<(Library, *mut c_void), libloading::Error> {
    // its own folder is where its other DLLs are
    use libloading::os::windows::{Library as L, LOAD_WITH_ALTERED_SEARCH_PATH};
    Ok((unsafe { L::load_with_flags(at, LOAD_WITH_ALTERED_SEARCH_PATH) }?.into(), std::ptr::null_mut()))
}
#[cfg(not(windows))]
unsafe fn load(at: &Path) -> Result<(Library, *mut c_void), libloading::Error> {
    use libloading::os::unix::{Library as L, RTLD_LOCAL, RTLD_NOW};
    unsafe {
        let handle = L::open(Some(at), RTLD_NOW | RTLD_LOCAL)?.into_raw();
        Ok((L::from_raw(handle).into(), handle))
    }
}

/// An error with what caused it (libloading's own text on Windows is only "LoadLibraryExW failed").
fn cause(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut next = e.source();
    while let Some(c) = next {
        s += &format!(": {c}");
        next = c.source();
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_library_for_another_processor() {
        let of = |s: &str| super::other_processor(s);
        let e = of("dlopen(/a/b, 0x0006): tried: '/a/b' (mach-o file, but is an incompatible architecture (have 'x86_64', need 'arm64e' or 'arm64')), '/b' (no such file)").unwrap();
        assert!(e.contains("it has x86_64,") && !e.contains("tried"), "{e}");
        assert!(of("... incompatible architecture (have 'i386,x86_64', need 'arm64')").unwrap().contains("i386 and x86_64"));
        assert_eq!(of("dlopen(/a/b, 0x0006): tried: '/a/b' (no such file)"), None);
    }

    #[test]
    fn a_windows_library_for_another_processor() {
        let dll = |machine: [u8; 2]| [&[0; 0x3c][..], &[0x80, 0, 0, 0], &[0; 0x40], b"PE\0\0", &machine, &[0; 40]].concat();
        assert_eq!([[0x4c, 0x01], [0x64, 0xaa], [0x64, 0x86], [1, 2]].map(|m| super::machine(&dll(m))), [Some("x86 (32-bit)"), Some("arm64"), Some("x86_64"), None]);
        for n in 0..0x86 { assert_eq!(super::machine(&dll([0x4c, 0x01])[..n]), None, "cut at {n}"); }
        assert_eq!(super::machine(&[0xff; 100]), None);
    }
}
