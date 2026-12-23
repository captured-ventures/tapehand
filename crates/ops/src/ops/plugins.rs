//! `plugins`: the VST3 and CLAP plugins installed on this computer, and the parameters of one.

use tapehand_plugins::proto::Param;
use tapehand_plugins::reading::with_units;
use tapehand_plugins::{Installed, Wanted};
use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::plugins::{allowed, open, reading, PluginKind};
use crate::{Ctx, Done, Kind, Op, OpError, Scope};

pub struct Plugins;

/// Entries listed unless `limit` says otherwise.
const DEFAULT_LIMIT: usize = 100;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A plugin by name (or id): report its parameters instead of listing plugins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// Only this format. (Without it a plugin that is there in both is the VST3 one.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PluginKind>,
    /// Only what has this in its name: plugins (also by vendor and category), or with `plugin` parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// List at most this many (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// The folders looked in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// The plugins installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<Listed>>,
    /// Files that could not be read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<Unreadable>,
    /// With `plugin`: the one asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<Detail>,
    /// With `plugin`: its parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<ParamDoc>>,
    /// How many more there are than listed (raise limit, or search).
    pub omitted: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Listed {
    /// Its format, and the kind of insert it is.
    pub kind: PluginKind,
    pub name: String,
    pub vendor: String,
    /// What it says it is: `Fx|Reverb`, `audio-effect|reverb`, ... An instrument makes sound itself and can't be an insert.
    pub categories: String,
    /// Names it when two have the same name.
    pub id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Unreadable {
    pub file: String,
    pub why: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Detail {
    #[serde(flatten)]
    pub listed: Listed,
    pub version: String,
    pub file: String,
    /// Samples it delays the sound: compensated on a track; one that delays can't be on a bus.
    pub latency: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A parameter of a plugin.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ParamDoc {
    /// Its number (its title works too, when no other has it).
    pub id: u32,
    pub title: String,
    /// How it reads before anything is set.
    pub default: String,
    /// How positions spread evenly over 0..1 read: every setting of one with up to 25 of them, else five.
    pub scale: Vec<String>,
}

fn listed(p: &Installed) -> Listed { Listed { kind: p.format.into(), name: p.class.name.clone(), vendor: p.class.vendor.clone(), categories: p.class.categories.clone(), id: p.class.id.clone() } }

fn doc(p: &Param) -> ParamDoc {
    ParamDoc { id: p.id, title: p.title.clone(), default: reading(p), scale: p.scale.iter().map(|t| with_units(t, &p.units)).collect() }
}

/// The first `limit`, and how many are left out.
fn cut<T>(mut v: Vec<T>, limit: Option<usize>) -> (Vec<T>, usize) {
    let omitted = v.len().saturating_sub(limit.unwrap_or(DEFAULT_LIMIT));
    v.truncate(v.len() - omitted);
    (v, omitted)
}

impl Op for Plugins {
    const NAME: &'static str = "plugins";
    const DESCRIPTION: &'static str = "The VST3 and CLAP plugins installed on this computer: kind, name, vendor, categories. search and kind narrow the list. Reading every plugin can take a minute where many are installed. \
        With plugin=<name>: its parameters, each with its number, title, default and how its values read (what insert and set take as text), and whether it delays the sound. \
        Put one on a track or bus with insert (kind vst3 or clap, as listed). Needs no project.";
    const KIND: Kind = Kind::Read;
    const SCOPE: Scope = Scope::None;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, _: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let here = allowed(&ctx.plugins)?;
        let want = a.search.unwrap_or_default().trim().to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&want);
        if let Some(name) = a.plugin.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            let mut o = open(here, &ctx.dir, Wanted::Named { format: a.kind.map(Into::into), name }, None, &Default::default())?;
            let matching: Vec<u32> = o.params_brief()?.into_iter().filter(|p| has(&p.title)).map(|p| p.id).collect();
            let (ids, omitted) = cut(matching, a.limit);
            let params: Vec<ParamDoc> = if ids.is_empty() { Vec::new() } else { o.params_of(ids, true, true)?.iter().map(doc).collect() };
            let plugin = Detail { listed: listed(&o.found), version: o.found.class.version.clone(), file: o.found.file.display().to_string(), latency: o.loaded.latency, notes: o.loaded.notes.clone() };
            return Ok(Done::read(Report { folders: Vec::new(), plugins: None, unreadable: Vec::new(), plugin: Some(plugin), params: Some(params), omitted }));
        }
        let (found, bad) = here.all(a.kind.map(Into::into))?;
        let mut plugins: Vec<Listed> = found.iter().filter(|p| has(&p.class.name) || has(&p.class.vendor) || has(&p.class.categories)).map(listed).collect();
        plugins.sort_by(|a, b| (a.name.to_lowercase(), a.kind, &a.id).cmp(&(b.name.to_lowercase(), b.kind, &b.id)));
        // the same one installed twice
        plugins.dedup_by(|a, b| (a.kind, &a.id) == (b.kind, &b.id));
        let (plugins, omitted) = cut(plugins, a.limit);
        Ok(Done::read(Report {
            folders: here.folders().iter().filter(|f| f.is_dir()).map(|f| f.display().to_string()).collect(),
            plugins: Some(plugins),
            unreadable: bad.into_iter().map(|b| Unreadable { file: b.file.display().to_string(), why: b.why }).collect(),
            plugin: None,
            params: None,
            omitted,
        }))
    }
}
