//! The stand-in for `claude` (`examples/tapeh-fake-claude.rs`). An example, because `cargo install`
//! would put a second program of this crate on people's `PATH`.

use std::process::Command;
use std::sync::OnceLock;

/// Its path. Built once per test program: cargo builds examples for `cargo test`, but not for
/// `cargo test --test <name>`, and only cargo knows where it puts them.
pub fn fake_claude() -> &'static str {
    static B: OnceLock<String> = OnceLock::new();
    B.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(cargo)
            .args(["build", "--locked", "--message-format=json", "-p", "tapehand-cli", "--example", "tapeh-fake-claude"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run cargo");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("cargo prints JSON"))
            .find_map(|v| v["executable"].as_str().filter(|e| e.contains("tapeh-fake-claude")).map(str::to_string))
            .expect("cargo built the example")
    })
}
