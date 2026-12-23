//! `tapeh-corpus`: generate the corpus inputs, or bless the expected metrics.
//!
//! ```sh
//! cargo run -p tapehand-corpus -- generate   # corpus/projects/inputs/*.wav (git-ignored)
//! cargo run -p tapehand-corpus -- check      # render every case and compare (what the test does)
//! cargo run -p tapehand-corpus -- check path/to/tapeh   # the same, every second render by that program
//! cargo run -p tapehand-corpus -- bless      # rewrite corpus/expected/*.json (reference platform)
//! ```

use std::process::ExitCode;

fn main() -> ExitCode {
    let corpus = tapehand_corpus::corpus_dir();
    let projects = corpus.join("projects");
    let expected = corpus.join("expected");
    let scratch = std::env::temp_dir().join(format!("tapeh-corpus-{}", std::process::id()));
    let what = std::env::args().nth(1).unwrap_or_default();
    // absolute, because it is run with other paths
    let exe = std::env::args().nth(2).map(|p| std::path::absolute(&p).unwrap_or_else(|_| p.into()));
    let res = match what.as_str() {
        "generate" => tapehand_corpus::generate_inputs(&projects.join("inputs")).map(|h| {
            for (k, v) in h { println!("{v}  {k}"); }
            Vec::new()
        }).map_err(|e| e.to_string()),
        "check" | "bless" => {
            if what == "bless" && !tapehand_corpus::is_reference_platform() {
                eprintln!("note: blessing on {}, not the reference platform {}", tapehand_corpus::platform(), tapehand_corpus::REFERENCE_PLATFORM);
            }
            let r = tapehand_corpus::check(&projects, &expected, &scratch, what == "bless", exe.as_deref());
            let _ = std::fs::remove_dir_all(&scratch);
            r
        }
        _ => {
            eprintln!("usage: tapeh-corpus generate | check [<tapeh program>] | bless");
            return ExitCode::from(2);
        }
    };
    match res {
        Ok(p) if p.is_empty() => {
            if what != "generate" { println!("{what}: ok"); }
            ExitCode::SUCCESS
        }
        Ok(p) => {
            for l in p { eprintln!("{l}"); }
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
