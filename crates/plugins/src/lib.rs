//! tapehand-plugins: installed audio plugins (VST3 and CLAP), found and run in a helper process.
//!
//! tapeh never loads a plugin itself. A plugin is someone else's native code: it can crash, hang
//! or print to stdout (which is the MCP protocol stream). Each one runs in its own
//! `tapeh-plugin-host` process ([Host]), which speaks [proto] over stdin and stdout; when it dies
//! or stops answering, the call fails with a reason. The Linux release of `tapeh` is a static
//! program, which can't load shared libraries at all, so the helper is a separate executable.
//!
//! A plugin is only ever found in the [folders] plugins are installed in, by id or name
//! ([Plugins::find]). Nothing here takes a path to a plugin from a project or an op argument.
//!
//! # Finding one
//!
//! What is in a `.vst3` or `.clap` is known only by loading it, one helper per file. [Plugins::find] tries
//! the files named like the plugin first, so one that is installed is normally found with one
//! load; what was found is remembered as long as the [Plugins] lives.

pub mod host;
pub mod preset;
pub mod proto;
pub mod reading;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub use host::Host;
pub use proto::Format;
use proto::{ClassInfo, Reply, Request};

/// Extra folders to search before the standard ones (separated like `PATH`).
pub const PATH_VAR: &str = "TAPEH_PLUGIN_PATH";
/// The same, for every host of CLAP plugins.
const CLAP_PATH_VAR: &str = "CLAP_PATH";
/// The helper executable, when it is not next to `tapeh`.
pub const HOST_VAR: &str = "TAPEH_PLUGIN_HOST";

/// What went wrong, for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for Error {}

/// An installed plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub format: Format,
    pub file: PathBuf,
    pub class: ClassInfo,
}

/// A file that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub file: PathBuf,
    pub why: String,
}

/// The folders plugins are installed in, in search order: those in [PATH_VAR] and `CLAP_PATH`,
/// then the standard ones of the two formats. Not all of them need exist.
pub fn folders() -> Vec<PathBuf> {
    // a relative one would depend on where tapeh was started
    let listed = |k: &str| -> Vec<PathBuf> { std::env::split_paths(&std::env::var_os(k).unwrap_or_default()).filter(|p| p.is_absolute()).collect() };
    let mut v = listed(PATH_VAR);
    v.extend(listed(CLAP_PATH_VAR));
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(windows) {
        let mine = var("LOCALAPPDATA").map(|p| p.join("Programs").join("Common"));
        let all = var("CommonProgramW6432").or_else(|| var("CommonProgramFiles")).unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        for name in ["VST3", "CLAP"] {
            v.extend(mine.as_ref().map(|p| p.join(name)));
            v.push(all.join(name));
        }
    } else if cfg!(target_os = "macos") {
        for name in ["VST3", "CLAP"] {
            let of = |root: PathBuf| root.join("Library/Audio/Plug-Ins").join(name);
            v.extend(var("HOME").map(of));
            v.push(of("/".into()));
        }
    } else {
        for name in ["vst3", "clap"] {
            v.extend(var("HOME").map(|p| p.join(format!(".{name}"))));
            v.extend(["/usr/lib64", "/usr/lib", "/usr/local/lib64", "/usr/local/lib"].map(|p| Path::new(p).join(name)));
        }
    }
    v
}

/// Every `.vst3` and `.clap`, file or bundle, in these folders and the folders in them, in order.
pub fn files(folders: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if Format::of(&p).is_some() {
                out.push(p);
            } else if depth > 0 && p.is_dir() {
                walk(&p, depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    // links are followed, so a loop of them must end somewhere
    for d in folders { walk(d, 8, &mut out); }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    out
}

/// The plugins in one file, keeping the helper alive so a load of the same file can reuse it.
fn read_keep(host: &Path, file: &Path) -> Result<(Vec<Installed>, Host), Error> {
    let format = Format::of(file).ok_or_else(|| Error(format!("{} is neither a .vst3 nor a .clap", file.display())))?;
    let mut h = Host::start(host, &file.display().to_string())?;
    match h.ask(&Request::Scan { file: file.to_path_buf() })? {
        Reply::Scanned { classes } => Ok((classes.into_iter().map(|class| Installed { format, file: file.to_path_buf(), class }).collect(), h)),
        r => Err(h.unexpected(&r)),
    }
}

/// The plugins in one file.
pub fn read(host: &Path, file: &Path) -> Result<Vec<Installed>, Error> {
    read_keep(host, file).map(|(v, _)| v)
}

/// Strip the leading file name from a scan error so it fits next to `file`.
fn scan_why(file: &Path, e: &Error) -> String {
    e.0.strip_prefix(&format!("{}: ", file.display())).unwrap_or(&e.0).to_string()
}

/// Read every file, several at a time; results in the order of `files`.
pub fn read_all(host: &Path, files: &[PathBuf]) -> (Vec<Installed>, Vec<Unreadable>) {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Result<Vec<Installed>, Error>)>> = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8).min(files.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(f) = files.get(i) else { return };
                let r = read(host, f);
                results.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|(i, _)| *i);
    let (mut found, mut bad) = (Vec::new(), Vec::new());
    for (i, r) in results {
        match r {
            Ok(v) => found.extend(v),
            // the error starts with the file, which stands next to it here
            Err(e) => bad.push(Unreadable { file: files[i].clone(), why: scan_why(&files[i], &e) }),
        }
    }
    (found, bad)
}

/// How a plugin is asked for.
#[derive(Clone, Copy, Debug)]
pub enum Wanted<'a> {
    /// By id. The name, or the name of the file it was in (empty: not known), says where to look
    /// first.
    Id { format: Format, id: &'a str, name: &'a str, file: &'a str },
    /// By name, whatever its case, or id. Without a format VST3 goes first.
    Named { format: Option<Format>, name: &'a str },
}

/// Do two ids name the same plugin? A VST3 one is hex digits, in whatever case, and in either of
/// two orders: Windows takes the first eight of its 16 bytes for the numbers of a GUID, low byte
/// first. Most plugins store them there so that the digits are the same on every system, but some
/// (all that are built with DPF, such as Dragonfly Reverb) store the same bytes everywhere, and
/// have another id on Windows. A project made there must find them elsewhere, and the reverse.
pub fn same_id(format: Format, a: &str, b: &str) -> bool { one_id(format, a) == one_id(format, b) }

/// The same text for every way to write an id: of a VST3 one's two orders, the smaller.
fn one_id(format: Format, id: &str) -> String {
    if format == Format::Clap { return id.to_string(); }
    let id = id.to_ascii_uppercase();
    if !is_class_id(&id) { return id; }
    let other = [3, 2, 1, 0, 5, 4, 7, 6].map(|i| &id[2 * i..2 * i + 2]).concat() + &id[16..];
    id.min(other)
}

/// A VST3 class id: 32 hex digits.
pub fn is_class_id(s: &str) -> bool { s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) }

/// The plugins of a computer: the folders they are in, the helper that runs them, and those found
/// so far. Clones share what was found.
#[derive(Clone, Debug)]
pub struct Plugins(Arc<Place>);

#[derive(Debug)]
struct Place {
    folders: Vec<PathBuf>,
    host: Option<PathBuf>,
    known: Mutex<HashMap<Key, Installed>>,
    /// Every file scanned so far in this process: avoids re-scanning on later finds and listings.
    scanned: Mutex<HashMap<PathBuf, Result<Vec<Installed>, String>>>,
}

/// A plugin's format, and its id as [one_id] has it.
type Key = (Format, String);
fn key(format: Format, id: &str) -> Key { (format, one_id(format, id)) }

impl Plugins {
    /// Those of this computer: the standard [folders], and the helper [HOST_VAR] names or the one
    /// next to this program.
    pub fn here() -> Self { Self::new(folders(), std::env::var_os(HOST_VAR).map(PathBuf::from)) }

    /// Those in these folders, run by `host` (None: `tapeh-plugin-host` next to this program).
    pub fn new(folders: Vec<PathBuf>, host: Option<PathBuf>) -> Self {
        Self(Arc::new(Place { folders, host, known: Mutex::default(), scanned: Mutex::default() }))
    }

    pub fn folders(&self) -> &[PathBuf] { &self.0.folders }

    /// The helper executable.
    pub fn host_exe(&self) -> Result<PathBuf, Error> {
        if let Some(p) = &self.0.host {
            return if p.is_file() { Ok(p.clone()) } else { Err(Error(format!("{HOST_VAR}: there is no file {}", p.display()))) };
        }
        let name = format!("tapeh-plugin-host{}", std::env::consts::EXE_SUFFIX);
        let me = std::env::current_exe().map_err(|e| Error(format!("cannot find my own executable: {e}")))?;
        let at = me.with_file_name(&name);
        if at.is_file() { return Ok(at); }
        Err(Error(format!("plugins run in {name}, which is not next to {} (it comes with tapeh: keep the two together, or set {HOST_VAR})", me.display())))
    }

    /// Every plugin installed, or every one of a format. Loads each file once per [Plugins].
    pub fn all(&self, format: Option<Format>) -> Result<(Vec<Installed>, Vec<Unreadable>), Error> {
        let host = self.host_exe()?;
        let files = self.files(format);
        let (found, bad, _) = self.scan_files(&host, &files, false);
        Ok((found, bad))
    }

    fn files(&self, format: Option<Format>) -> Vec<PathBuf> { files(&self.0.folders).into_iter().filter(|f| format.is_none() || Format::of(f) == format).collect() }

    fn known(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Installed>> { self.0.known.lock().unwrap_or_else(|e| e.into_inner()) }
    fn scanned(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Result<Vec<Installed>, String>>> { self.0.scanned.lock().unwrap_or_else(|e| e.into_inner()) }

    /// Scan `files`, reusing any already-scanned results in this [Plugins]. When `keep_hosts` is
    /// true (only for small tiers), keep the freshly spawned helper per newly scanned file so a
    /// `Load` of the same file can reuse it without spawning a second process.
    fn scan_files(&self, host: &Path, files: &[PathBuf], keep_hosts: bool) -> (Vec<Installed>, Vec<Unreadable>, HashMap<PathBuf, Host>) {
        let mut missing: Vec<PathBuf> = Vec::new();
        {
            let cache = self.scanned();
            for f in files {
                if !cache.contains_key(f) { missing.push(f.clone()); }
            }
        }
        let mut kept: HashMap<PathBuf, Host> = HashMap::new();
        if !missing.is_empty() {
            let keep = keep_hosts && missing.len() <= 4;
            let next = AtomicUsize::new(0);
            let results: Mutex<Vec<(usize, Result<(Vec<Installed>, Option<Host>), Error>)>> = Mutex::new(Vec::new());
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8).min(missing.len());
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(f) = missing.get(i) else { return };
                        let r = if keep {
                            read_keep(host, f).map(|(v, h)| (v, Some(h)))
                        } else {
                            read(host, f).map(|v| (v, None))
                        };
                        results.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
                    });
                }
            });
            let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
            results.sort_by_key(|(i, _)| *i);
            let mut cache = self.scanned();
            let mut known = self.known();
            for (i, r) in results {
                let f = &missing[i];
                match r {
                    Ok((v, h)) => {
                        for p in &v { known.entry(key(p.format, &p.class.id)).or_insert_with(|| p.clone()); }
                        if let Some(h) = h { kept.insert(f.clone(), h); }
                        cache.insert(f.clone(), Ok(v));
                    }
                    Err(e) => {
                        cache.insert(f.clone(), Err(scan_why(f, &e)));
                    }
                }
            }
        }
        let cache = self.scanned();
        let (mut found, mut bad) = (Vec::new(), Vec::new());
        for f in files {
            match cache.get(f) {
                Some(Ok(v)) => found.extend(v.iter().cloned()),
                Some(Err(why)) => bad.push(Unreadable { file: f.clone(), why: why.clone() }),
                None => {}
            }
        }
        (found, bad, kept)
    }

    /// Find an installed plugin. The first with that id in folder order is it, as the VST3
    /// documentation says; two different plugins with the asked name are an error naming both.
    pub fn find(&self, wanted: Wanted) -> Result<Installed, Error> {
        self.find_and_host(wanted).map(|(p, _)| p)
    }

    /// Like [Plugins::find], and returns a live [Host] that already scanned the matching file when
    /// one was just started, so the caller can send `Load` on it instead of spawning a second
    /// helper process.
    pub fn find_and_host(&self, wanted: Wanted) -> Result<(Installed, Option<Host>), Error> {
        let (format, id, name, hint) = match wanted {
            Wanted::Id { format, id, name, file } => (Some(format), id, name, file),
            Wanted::Named { format, name } => (format, name.trim(), name.trim(), ""),
        };
        let by_name = matches!(wanted, Wanted::Named { .. });
        for f in Format::ALL.into_iter().filter(|f| format.is_none_or(|w| w == *f)) {
            if let Some(p) = self.known().get(&key(f, id)).filter(|p| p.file.exists()) { return Ok((p.clone(), None)); }
        }
        let host = self.host_exe()?;
        let hit = |found: &[Installed]| -> Result<Option<Installed>, Error> {
            let mut hits: Vec<&Installed> = found.iter().filter(|p| same_id(p.format, &p.class.id, id) || by_name && p.class.name.trim().eq_ignore_ascii_case(name)).collect();
            // a plugin that is there in both formats is not two
            let first = hits.iter().map(|p| p.format).min();
            // nor is one installed twice
            let mut ids = std::collections::HashSet::new();
            hits.retain(|p| Some(p.format) == first && ids.insert(p.class.id.clone()));
            match hits.as_slice() {
                [] => Ok(None),
                [one] => Ok(Some((*one).clone())),
                many => {
                    let list: Vec<String> = many.iter().map(|p| format!("{} by {}", p.class.id, if p.class.vendor.is_empty() { "?" } else { &p.class.vendor })).collect();
                    Err(Error(format!("{} plugins are called {name:?}: use the id ({})", many.len(), list.join(", "))))
                }
            }
        };
        let (hinted, others): (Vec<PathBuf>, Vec<PathBuf>) = self.files(format).into_iter().partition(|f| !hint.is_empty() && f.file_name().is_some_and(|n| n == hint));
        let (likely, rest) = others.into_iter().partition(|f| names(f, name));
        let (mut found, mut bad) = (Vec::new(), Vec::new());
        for (keep, files) in [(true, hinted), (true, likely), (false, rest)] {
            if files.is_empty() { continue; }
            let (f, b, mut hosts) = self.scan_files(&host, &files, keep);
            found.extend(f);
            bad.extend(b);
            if let Some(p) = hit(&found)? {
                self.known().insert(key(p.format, &p.class.id), p.clone());
                let kept = hosts.remove(&p.file);
                return Ok((p, kept));
            }
        }
        let other = format.and_then(|f| self.files(None).into_iter().find(|p| Format::of(p) != Some(f) && names(p, name)));
        Err(Error(missing(format, if by_name { None } else { Some(id) }, name, &self.0.folders, &found, &bad, other.as_deref())))
    }
}

/// Does the name of this file say that the plugin is in it? One of the two has the other in it.
pub fn names(file: &Path, plugin: &str) -> bool {
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let want = plain(plugin);
    let stem = file.file_stem().map(|s| plain(&s.to_string_lossy())).unwrap_or_default();
    !want.is_empty() && !stem.is_empty() && (stem.contains(&want) || want.contains(&stem))
}

/// `other`: a file named like it, of another format.
fn missing(format: Option<Format>, id: Option<&str>, name: &str, folders: &[PathBuf], found: &[Installed], bad: &[Unreadable], other: Option<&Path>) -> String {
    let kind = format.map(|f| format!("{} ", f.as_str())).unwrap_or_default();
    let what = match (id, name.is_empty()) {
        (Some(id), true) => format!("with id {id}"),
        (Some(id), false) => format!("{name:?} (id {id})"),
        (None, _) => format!("{name:?}"),
    };
    let there: Vec<&str> = folders.iter().filter(|f| f.is_dir()).filter_map(|f| f.to_str()).collect();
    let mut m = format!("the {kind}plugin {what} is not installed here");
    if there.is_empty() {
        m += &format!(": there is no plugin folder (looked for {}; {PATH_VAR} adds one)", folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", "));
        return m;
    }
    m += &format!(" (looked in {}; {PATH_VAR} adds a folder)", there.join(", "));
    if let Some((f, k)) = other.and_then(|f| Some((f, Format::of(f)?.as_str()))) { m += &format!("; it seems to be there as a {k} plugin ({}): use kind {k}", f.display()); }
    if !found.is_empty() {
        let mut names: Vec<&str> = found.iter().map(|p| p.class.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let more = names.len().saturating_sub(20);
        names.truncate(20);
        m += &format!("; installed: {}{}", names.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() });
    }
    if !bad.is_empty() {
        m += &format!("; {} could not be read, the first: {}: {}", bad.len(), bad[0].file.display(), bad[0].why);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_named_like_the_plugin() {
        let is = |f: &str, name: &str| names(Path::new(&format!("/x/{f}.vst3")), name);
        for f in ["Valhalla Room_x64", "ValhallaRoom", "room"] { assert!(is(f, "Valhalla Room"), "{f}"); }
        assert!(!is("Other", "Valhalla Room") && !is("WaveShell1-VST3 14.0_x64", "SSL Channel"));
        assert!(!is("Other", ""), "no name: nothing is likely");
    }

    #[test]
    fn bundles_are_found_in_folders_and_not_looked_into() {
        let dir = std::env::temp_dir().join(format!("tapeh-plugins-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a.vst3/Contents/x86_64-win/a.vst3")).unwrap();
        std::fs::create_dir_all(dir.join("vendor/deep")).unwrap();
        std::fs::write(dir.join("vendor/deep/B.VST3"), "").unwrap();
        std::fs::write(dir.join("vendor/c.clap"), "").unwrap();
        std::fs::write(dir.join("vendor/readme.txt"), "").unwrap();
        let got = files(&[dir.clone(), dir.clone(), dir.join("none")]);
        assert_eq!(got, [dir.join("a.vst3"), dir.join("vendor/c.clap"), dir.join("vendor/deep/B.VST3")], "each once, though the folder is there twice");
        let p = Plugins::new(vec![dir.clone()], None);
        assert_eq!((p.files(Some(Format::Clap)), p.files(None).len()), (vec![dir.join("vendor/c.clap")], 3));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn class_ids() {
        assert!(same_id(Format::Vst3, "0Af", "0aF") && !same_id(Format::Clap, "org.A", "org.a") && same_id(Format::Clap, "org.a", "org.a"));
        // Dragonfly Hall Reverb on Windows and elsewhere
        let (win, other) = ("445046206173636C3172666400000000", "2046504473616C633172666400000000");
        assert!(same_id(Format::Vst3, win, other) && same_id(Format::Vst3, other, &win.to_lowercase()) && !same_id(Format::Clap, win, other));
        assert_eq!(key(Format::Vst3, win), key(Format::Vst3, other));
        assert!(!same_id(Format::Vst3, win, "445046206173636C3372666400000000"), "Room is another plugin");
        assert!(is_class_id("0123456789abcdefABCDEF0123456789"));
        assert!(!is_class_id("0123456789abcdefABCDEF012345678") && !is_class_id("Some plugin name of 32 letters, x"));
    }

    #[test]
    fn a_missing_plugin_says_where_was_looked() {
        let m = missing(Some(Format::Vst3), Some("00"), "Room", &[PathBuf::from("/no/such/folder")], &[], &[], None);
        assert!(m.contains("the vst3 plugin \"Room\" (id 00) is not installed") && m.contains("no plugin folder") && m.contains(PATH_VAR), "{m}");
        let m = missing(Some(Format::Vst3), None, "Room", &[std::env::temp_dir()], &[], &[], Some(Path::new("/x/Room.clap")));
        assert!(m.contains("there as a clap plugin") && m.contains("use kind clap"), "{m}");
    }
}
