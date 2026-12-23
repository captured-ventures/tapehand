//! The agent tasks in corpus/agent load, are well-formed and cover every preset.

use std::path::Path;

use tapehand_agent::eval::load_tasks;
use tapehand_agent::gen::Input;
use tapehand_agent::Preset;

#[test]
fn agent_tasks_are_well_formed() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/agent");
    let tasks = load_tasks(&dir).unwrap();
    assert!(tasks.len() >= 10, "spec §9: at least 10 tasks, found {}", tasks.len());
    let mut names = std::collections::BTreeSet::new();
    for t in &tasks {
        assert!(names.insert(t.name.clone()), "duplicate task name {}", t.name);
        assert!(dir.join(format!("{}.json", t.name)).is_file(), "{}: the file name must be the task name", t.name);
        assert!(!t.goal.trim().is_empty() && !t.description.trim().is_empty(), "{}", t.name);
        let seconds = match &t.input {
            Input::Podcast { seconds, voices, .. } => {
                assert_eq!(t.preset, Preset::PodcastClean, "{}", t.name);
                assert!(!t.forbidden_cuts.is_empty(), "{}: podcast tasks protect the speech", t.name);
                for v in voices {
                    for [a, b] in &v.talk { assert!(a < b && *b <= *seconds, "{}: talk span {a}..{b}", t.name); }
                }
                *seconds
            }
            Input::Music { seconds, stems, .. } => {
                assert_eq!(t.preset, Preset::MusicBalance, "{}", t.name);
                assert!(stems.len() >= 2, "{}", t.name);
                *seconds
            }
            Input::Video { lines, .. } => {
                assert_eq!(t.preset, Preset::VideoMix, "{}", t.name);
                assert!(!lines.is_empty(), "{}", t.name);
                let c = t.preset.criteria().with_overrides(&t.criteria).unwrap();
                c.program_length.unwrap_or_else(|| panic!("{}: video tasks give the picture's length", t.name)) as f64 / 48_000.0
            }
        };
        assert!(seconds <= 20.0, "{}: keep inputs short (generated on every run)", t.name);
        for f in &t.forbidden_cuts { assert!(f.start_s < f.end_s && f.end_s <= seconds, "{}: {f:?}", t.name); }
        assert!(t.max_budget_usd.is_none_or(|b| b > 0.0 && b <= 2.0), "{}: budget", t.name);
    }
    for p in Preset::ALL {
        assert!(tasks.iter().filter(|t| t.preset == p).count() >= 3, "too few {} tasks", p.name());
    }
}
