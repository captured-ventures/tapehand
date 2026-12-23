//! `tapeh-plugin-host`: loads one VST3 or CLAP plugin and processes audio with it, for `tapeh`
//! ([tapehand_plugins], where the protocol and the reasons for a separate process are).
//! It is not meant to be run by hand.
//!
//! Everything runs on the main thread, in the order `tapeh` asks for it.

mod clap;
mod platform;
mod plugin;
mod vst;

use std::io::{BufReader, BufWriter, IsTerminal};

use tapehand_plugins::proto::{self, Reply, Request};
use plugin::{Plugin, Scanned, Setup};

const PIPE_BUF: usize = 16 * 1024;

fn main() {
    if std::io::stdin().is_terminal() {
        eprintln!("tapeh-plugin-host runs audio plugins for tapeh, which starts it itself. There is nothing to do with it by hand.");
        std::process::exit(2);
    }
    let out = match platform::take_stdout() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot take over stdout: {e}");
            std::process::exit(3);
        }
    };
    platform::prepare();
    let (mut r, mut w) = (BufReader::with_capacity(PIPE_BUF, std::io::stdin().lock()), BufWriter::with_capacity(PIPE_BUF, out));
    let mut plugin: Option<Plugin> = None;
    let mut scanned: Option<Scanned> = None;
    let mut buf = Vec::new();
    // ends when tapeh closes the pipe, or is gone
    while let Ok(kind) = proto::read_frame(&mut r, &mut buf) {
        let sent = if kind == proto::AUDIO {
            match plugin.as_mut().ok_or_else(|| "no plugin is loaded".to_string()).and_then(|p| p.process(&buf)) {
                Ok((l, r)) => proto::write_audio(&mut w, l, r),
                Err(error) => proto::write_json(&mut w, &Reply::Failed { error }),
            }
        } else {
            let reply = match serde_json::from_slice::<Request>(&buf) {
                Ok(q) => handle(q, &mut plugin, &mut scanned).unwrap_or_else(|error| Reply::Failed { error }),
                Err(e) => Reply::Failed { error: format!("tapeh-plugin-host doesn't understand the request ({e}): are tapeh and tapeh-plugin-host from the same release?") },
            };
            proto::write_json(&mut w, &reply)
        };
        if sent.is_err() { break; }
    }
    // Shut the plugin down properly, but leave its library loaded: many crash when unloaded, and
    // the process ends here anyway.
    if let Some(p) = plugin { p.close(); }
    std::process::exit(0);
}

fn handle(q: Request, plugin: &mut Option<Plugin>, scanned: &mut Option<Scanned>) -> Result<Reply, String> {
    let need = "no plugin is loaded";
    match q {
        Request::Scan { file } => {
            let (classes, s) = plugin::scan_keep(&file)?;
            *scanned = Some(s);
            Ok(Reply::Scanned { classes })
        }
        Request::Load { file, class, sample_rate, max_block, preset, params } => {
            let kept = scanned.take().filter(|s| s.matches(&file));
            let (p, loaded) = Plugin::load_with(&Setup { file: &file, class: &class, rate: sample_rate, max_block, preset: preset.as_deref() }, &params, kept)?;
            *plugin = Some(p);
            Ok(Reply::Loaded(loaded))
        }
        Request::Params => Ok(Reply::Params { params: plugin.as_ref().ok_or(need)?.params() }),
        Request::ParamsOf { ids, scale, text } => Ok(Reply::Params { params: plugin.as_ref().ok_or(need)?.params_of(&ids, scale, text) }),
        Request::Parse { param, text } => Ok(Reply::Parsed { value: plugin.as_ref().ok_or(need)?.parse(param, &text) }),
        Request::Set { params } => Ok(Reply::Params { params: plugin.as_mut().ok_or(need)?.set(&params)? }),
        Request::Latency => Ok(Reply::Latency { latency: plugin.as_mut().ok_or(need)?.recheck_latency()? }),
    }
}
