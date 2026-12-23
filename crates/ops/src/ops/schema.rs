//! `schema`: the registry as JSON (what the MCP server builds its tools from).

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Ctx, Done, Kind, Op, OpError, Scope};

pub struct Schema;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// One op by name (default: all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// Each op: name, description, kind (read|write|destructive), scope (project|new_project|none),
    /// changes_project, args_schema and report_schema (JSON Schema 2020-12).
    pub ops: Vec<Value>,
}

impl Op for Schema {
    const NAME: &'static str = "schema";
    const DESCRIPTION: &'static str = "List the ops with their descriptions, kinds and the JSON Schemas of their arguments and reports. op=<name> for one op. Needs no project.";
    const KIND: Kind = Kind::Read;
    const SCOPE: Scope = Scope::None;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, _: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let ops = match a.op {
            Some(name) => vec![crate::find(&name).ok_or_else(|| OpError::Usage(format!("unknown op {name:?}")))?.describe()],
            None => crate::registry().iter().map(|s| s.describe()).collect(),
        };
        Ok(Done::read(Report { ops }))
    }
}
