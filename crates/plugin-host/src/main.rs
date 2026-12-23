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
use plugin::{Plugin, Setup};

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
    let (mut r, mut w) = (BufReader::new(std::io::stdin().lock()), BufWriter::new(out));
    let mut plugin: Option<Plugin> = None;
    let (mut buf, mut answer) = (Vec::new(), Vec::new());
    // ends when tapeh closes the pipe, or is gone
    while let Ok(kind) = proto::read_frame(&mut r, &mut buf) {
        let sent = if kind == proto::AUDIO {
            match plugin.as_mut().ok_or_else(|| "no plugin is loaded".to_string()).and_then(|p| p.process(&buf, &mut answer)) {
                Ok(()) => proto::write_frame(&mut w, proto::AUDIO, &answer),
                Err(error) => proto::write_json(&mut w, &Reply::Failed { error }),
            }
        } else {
            let reply = match serde_json::from_slice::<Request>(&buf) {
                Ok(q) => handle(q, &mut plugin).unwrap_or_else(|error| Reply::Failed { error }),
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

fn handle(q: Request, plugin: &mut Option<Plugin>) -> Result<Reply, String> {
    let need = "no plugin is loaded";
    match q {
        Request::Scan { file } => Ok(Reply::Scanned { classes: plugin::scan(&file)? }),
        Request::Load { file, class, sample_rate, max_block, preset, params } => {
            let (p, loaded) = Plugin::load(&Setup { file: &file, class: &class, rate: sample_rate, max_block, preset: preset.as_deref() }, &params)?;
            *plugin = Some(p);
            Ok(Reply::Loaded(loaded))
        }
        Request::Params => Ok(Reply::Params { params: plugin.as_ref().ok_or(need)?.params() }),
        Request::Parse { param, text } => Ok(Reply::Parsed { value: plugin.as_ref().ok_or(need)?.parse(param, &text) }),
        Request::Set { params } => Ok(Reply::Params { params: plugin.as_mut().ok_or(need)?.set(&params)? }),
    }
}
