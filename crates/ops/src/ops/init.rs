//! `init`: create an empty project file.

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Ctx, Done, Kind, Op, OpError, Scope};

pub struct Init;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Replace an existing project file.
    #[serde(default)]
    pub force: bool,
    /// Crossfade at each edit join, ms (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade_ms: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// The project file.
    pub project: String,
    /// An existing file was replaced (`force`).
    pub replaced: bool,
}

impl Op for Init {
    const NAME: &'static str = "init";
    const DESCRIPTION: &'static str = "Create a new, empty project file (*.tapeh.json: version 1, 48 kHz, no tracks). \
        Fails if the file exists unless force is true. Next: add-track for each audio file.";
    const KIND: Kind = Kind::Write;
    const SCOPE: Scope = Scope::NewProject;
    const RECORDS_HISTORY: bool = false;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, _: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let file = ctx.project_file.as_ref().ok_or_else(|| OpError::Usage("init needs a project file path".into()))?;
        let exists = file.exists();
        if exists && !a.force {
            return Err(OpError::Invalid(format!("{} already exists (use force to replace it)", file.display())));
        }
        let mut p = Project::new();
        if let Some(c) = a.crossfade_ms { p.timeline.crossfade_ms = c; }
        Ok(Done::write(p, Report { project: file.display().to_string(), replaced: exists }))
    }
}
