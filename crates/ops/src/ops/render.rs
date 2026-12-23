//! `render`: the project to a WAV file ([crate::render::render]).

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::render::{Format, RenderReport};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Render;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Output WAV path, relative to the project directory (or absolute). Replaced if it exists, but
    /// never this or another project file, audio or a plugin preset the project uses, or anything in .tapeh/;
    /// missing folders inside the project directory are created.
    pub output: String,
    /// f32 (default), pcm24 or pcm16 (rounded, no dither).
    #[serde(default)]
    pub format: Format,
    /// Render this bus instead of the main mix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// Write only this part of the render (a preview): `[start, end)` in OUTPUT time (the edited
    /// render), samples or time strings; an end past the render is cut to it. The whole program
    /// is still rendered, so the part is bit-identical to the same samples of a full render
    /// (loudness gain included). Omitted or null: everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

/// An output-time range.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Range {
    #[serde(with = "tapehand_project::time")]
    #[schemars(schema_with = "tapehand_project::time_schema")]
    pub start: u64,
    #[serde(with = "tapehand_project::time")]
    #[schemars(schema_with = "tapehand_project::time_schema")]
    pub end: u64,
}

impl Op for Render {
    const NAME: &'static str = "render";
    const DESCRIPTION: &'static str = "Render the project offline (deterministic) to a stereo 48 kHz WAV: tracks resampled and edited, inserts, fader/pan/mute, ducking, \
        automation, master gain/limiter, latency compensated. Returns frames, the file's SHA-256, peak dBFS per channel, per-track lengths, the applied cuts and notes. \
        output is relative to the project directory; format f32|pcm24|pcm16; bus=<id> renders a bus instead of the main mix; range={start, end} (output time) writes only that part (a preview). \
        With master.loudness set the render is loudness-normalized in two passes (measure, static master gain, true-peak limiter at the ceiling, re-measure; \
        a third pass corrects when the limiter moved it): the report's loudness gives measured, gain, achieved LUFS and true-peak and pass/fail (±0.5 LU, true-peak ≤ ceiling). Overwrites output, but refuses one that is this or another project file, audio or a preset the project uses, or in .tapeh/; missing folders inside the project directory are created.";
    const KIND: Kind = Kind::Destructive;
    const CHANGES_PROJECT: bool = false;
    const RECORDS_HISTORY: bool = false;
    type Args = Args;
    type Report = RenderReport;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<RenderReport>, OpError> {
        if a.output.trim().is_empty() { return Err(OpError::Usage("output: empty".into())); }
        Ok(Done::read(crate::render::render(ctx, p, &a.output, a.format.into(), a.bus.as_deref(), a.range.map(|r| (r.start, r.end)))?))
    }
}
