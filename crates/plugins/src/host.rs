//! One `tapeh-plugin-host` process.

use std::io::{BufReader, BufWriter, Read};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::proto::{self, Loaded, Reply, Request};
use crate::Error;

/// Pipe buffer size for frames: holds a full stereo block (3.8 KiB) with room for parameter lists.
const PIPE_BUF: usize = 16 * 1024;
/// How long a plugin may take to answer. A block is 10 ms of sound, but loading may unpack
/// samples or ask a licence server.
const TIMEOUT: Duration = Duration::from_secs(60);
/// What it may take to shut down before it is killed.
const QUIT_TIMEOUT: Duration = Duration::from_secs(2);
/// [TIMEOUT] in seconds, for a plugin that needs longer (or to give up sooner).
pub const TIMEOUT_VAR: &str = "TAPEH_PLUGIN_TIMEOUT";

/// Shared with the watchdog, which kills the process when an answer is late: the read waiting
/// for it then ends.
struct Watched {
    child: Mutex<Child>,
    origin: Instant,
    /// Deadline in ms since `origin` (0: idle). Stored atomically so per-block IPC takes no lock.
    deadline_ms: AtomicU64,
    stop: Mutex<bool>,
    wake: Condvar,
    late: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

impl Watched {
    fn run(&self) {
        let mut stop = lock(&self.stop);
        while !*stop {
            let dl = self.deadline_ms.load(Ordering::Acquire);
            if dl != 0 && (self.origin.elapsed().as_millis() as u64) >= dl {
                self.late.store(true, Ordering::SeqCst);
                let _ = lock(&self.child).kill();
                return;
            }
            // the deadline moves with every block: looking at it now and then is enough
            stop = self.wake.wait_timeout(stop, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

fn timeout_ms(t: Duration) -> u64 { (t.as_millis().min(u64::MAX as u128) as u64).max(1) }

/// A helper process, with at most one plugin in it. Dropping it ends the process.
pub struct Host {
    /// The plugin, for messages.
    what: String,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    watched: Arc<Watched>,
    watchdog: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<String>>,
    buf: Vec<u8>,
    timeout: Duration,
    timeout_ms: u64,
    /// Why it is unusable.
    dead: Option<Error>,
}

impl Host {
    /// Start a helper. `what` names the plugin in error messages.
    pub fn start(exe: &Path, what: &str) -> Result<Self, Error> {
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| Error(format!("cannot start {}: {e}{}", exe.display(), needs_glibc(&e))))?;
        let (stdin, stdout, stderr) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
        let watched = Arc::new(Watched {
            child: Mutex::new(child),
            origin: Instant::now(),
            deadline_ms: AtomicU64::new(0),
            stop: Mutex::new(false),
            wake: Condvar::new(),
            late: AtomicBool::new(false),
        });
        let w = watched.clone();
        let timeout = std::env::var(TIMEOUT_VAR).ok().and_then(|v| v.parse().ok()).filter(|s| *s > 0.0).and_then(|s| Duration::try_from_secs_f64(s).ok()).unwrap_or(TIMEOUT);
        Ok(Self {
            what: what.into(),
            stdin: Some(BufWriter::with_capacity(PIPE_BUF, stdin)),
            stdout: BufReader::with_capacity(PIPE_BUF, stdout),
            watched,
            watchdog: Some(std::thread::spawn(move || w.run())),
            stderr: Some(std::thread::spawn(move || last_words(stderr))),
            buf: Vec::new(),
            timeout,
            timeout_ms: timeout_ms(timeout),
            dead: None,
        })
    }

    /// Name used in error messages (e.g. when reusing a scanning helper for a loaded plugin).
    pub fn set_name(&mut self, what: &str) { self.what = what.into(); }

    /// Wait this long for each answer instead of a minute (or what [TIMEOUT_VAR] says).
    pub fn give_up_after(&mut self, t: Duration) {
        self.timeout = t;
        self.timeout_ms = timeout_ms(t);
    }

    /// Ask, and wait for the answer. [Reply::Failed] comes back as an error.
    pub fn ask(&mut self, r: &Request) -> Result<Reply, Error> {
        let payload = serde_json::to_vec(r).map_err(|e| Error(format!("{}: {e}", self.what)))?;
        self.exchange_with(|w| proto::write_frame(w, proto::JSON, &payload))?;
        self.reply()
    }

    /// Load a plugin.
    pub fn load(&mut self, r: &Request) -> Result<Loaded, Error> {
        match self.ask(r)? {
            Reply::Loaded(l) => Ok(l),
            r => Err(self.unexpected(&r)),
        }
    }

    /// Process a block in place.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<(), Error> {
        let kind = self.exchange_with(|w| proto::write_audio(w, left, right))?;
        if kind == proto::JSON {
            let r = self.reply()?;
            return Err(self.unexpected(&r));
        }
        if !proto::get_audio(&self.buf, left, right) { return Err(self.fail("answered with a block of another length".into())); }
        Ok(())
    }

    /// Send a frame and read one into `buf`.
    fn exchange_with(&mut self, write: impl FnOnce(&mut BufWriter<ChildStdin>) -> std::io::Result<()>) -> Result<u8, Error> {
        if let Some(e) = &self.dead { return Err(e.clone()); }
        let dl = (self.watched.origin.elapsed().as_millis() as u64).saturating_add(self.timeout_ms).max(1);
        self.watched.deadline_ms.store(dl, Ordering::Release);
        let r = match &mut self.stdin {
            Some(w) => write(w).and_then(|()| proto::read_frame(&mut self.stdout, &mut self.buf)),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        self.watched.deadline_ms.store(0, Ordering::Release);
        r.map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidData { return self.fail("wrote to the output that tapeh talks to it over".into()); }
            if self.watched.late.load(Ordering::SeqCst) { return self.fail(format!("did not answer within {} s and was stopped ({TIMEOUT_VAR} gives it longer)", self.timeout.as_secs_f64())); }
            // both pipes are closed: it is ending or has ended
            let status = self.wait(QUIT_TIMEOUT);
            self.fail(format!("crashed ({})", status.map_or_else(|| "it closed its output".into(), describe)))
        })
    }

    fn reply(&mut self) -> Result<Reply, Error> {
        match serde_json::from_slice::<Reply>(&self.buf) {
            Ok(Reply::Failed { error }) => Err(Error(format!("{}: {error}", self.what))),
            Ok(r) => Ok(r),
            Err(e) => Err(self.fail(format!("gave an answer tapeh doesn't understand ({e}): are tapeh and tapeh-plugin-host from the same release?"))),
        }
    }

    pub(crate) fn unexpected(&mut self, r: &Reply) -> Error { self.fail(format!("gave an unexpected answer ({r:?})")) }

    /// Give up on the process.
    fn fail(&mut self, why: String) -> Error {
        self.stdin = None;
        let _ = lock(&self.watched.child).kill();
        self.wait(QUIT_TIMEOUT);
        let said = self.stderr.take().and_then(|t| t.join().ok()).filter(|s| !s.is_empty()).map(|s| format!("; its last words: {s}")).unwrap_or_default();
        let e = Error(format!("the plugin {} {why}{said}", self.what));
        self.dead = Some(e.clone());
        e
    }

    fn wait(&self, at_most: Duration) -> Option<ExitStatus> {
        let start = Instant::now();
        let until = start + at_most;
        // Brief yield before sleeping: avoids a 15.6 ms Windows timer tick when the helper exits right away.
        let spin_until = start + Duration::from_millis(1);
        loop {
            match lock(&self.watched.child).try_wait() {
                Ok(Some(s)) => return Some(s),
                Ok(None) if Instant::now() < until => {}
                _ => return None,
            }
            if Instant::now() < spin_until {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // the end of its input tells it to stop
        self.stdin = None;
        let exited = self.wait(QUIT_TIMEOUT).is_some() || {
            let _ = lock(&self.watched.child).kill();
            self.wait(QUIT_TIMEOUT).is_some()
        };
        *lock(&self.watched.stop) = true;
        self.watched.wake.notify_all();
        if let Some(t) = self.watchdog.take() { let _ = t.join(); }
        if exited {
            if let Some(t) = self.stderr.take() { let _ = t.join(); }
        }
    }
}

/// The end of what it wrote to stderr, as one line.
fn last_words(mut r: impl Read) -> String {
    let (mut keep, mut buf) = (Vec::new(), [0u8; 4096]);
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 { break; }
        keep.extend_from_slice(&buf[..n]);
        if keep.len() > 8192 { keep.drain(..keep.len() - 4096); }
    }
    let text = String::from_utf8_lossy(&keep);
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let from = line.char_indices().rev().nth(299).map_or(0, |(i, _)| i);
    line[from..].to_string()
}

fn describe(s: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(n) = s.signal() {
            const BUS: i32 = if cfg!(target_os = "linux") { 7 } else { 10 };
            let name = match n { 4 => " (illegal instruction)", 5 => " (trap)", 6 => " (abort)", 8 => " (arithmetic error)", 11 | BUS => " (bad memory access)", _ => "" };
            return format!("signal {n}{name}");
        }
    }
    match s.code().map(|c| c as u32) {
        Some(0xC000_0005) => "bad memory access".into(),
        Some(c @ 0x8000_0000..) => format!("exception {c:#x}"),
        Some(c) => format!("exit code {c}"),
        None => s.to_string(),
    }
}

/// The Linux helper is a dynamic program: on a system without glibc its loader is missing, which
/// reads as if the file itself were.
fn needs_glibc(e: &std::io::Error) -> &'static str {
    if cfg!(target_os = "linux") && e.kind() == std::io::ErrorKind::NotFound {
        " (plugins for Linux need glibc, which Alpine and other small images don't have)"
    } else {
        ""
    }
}
