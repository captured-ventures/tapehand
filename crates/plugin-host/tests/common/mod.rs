//! Builds `tapeh-plugin-host` and the test plugin, and puts the plugin where one is installed: a
//! `.vst3` bundle and a `.clap` (a file; on macOS a bundle too), each in a folder of its own.
//! Included by the tests of other crates too.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const GAIN: &str = "54415045544553544741494E00000001";
pub const MONO: &str = "54415045544553544D4F4E4F00000002";
pub const SYNTH: &str = "544150455445535453594E5400000003";

pub const CLAP_GAIN: &str = "org.tapehand.test.Gain";
pub const CLAP_MONO: &str = "org.tapehand.test.Mono";
pub const CLAP_SYNTH: &str = "org.tapehand.test.Synth";

pub struct Built {
    pub host: PathBuf,
    /// The folder with the bundle in it (for `TAPEH_PLUGIN_PATH`).
    pub folder: PathBuf,
    pub bundle: PathBuf,
    /// The same for the CLAP plugin.
    pub clap_folder: PathBuf,
    pub clap: PathBuf,
}

/// Build once per test program. Cargo says where the files are: where it puts them is its own
/// business.
pub fn built() -> &'static Built {
    static B: OnceLock<Built> = OnceLock::new();
    B.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(cargo)
            .args(["build", "--locked", "--message-format=json", "-p", "tapehand-plugin-host", "-p", "tapehand-test-plugin"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run cargo");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let mut files = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let v: serde_json::Value = serde_json::from_str(line).expect("cargo prints JSON");
            files.extend(v["filenames"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(PathBuf::from));
            files.extend(v["executable"].as_str().map(PathBuf::from));
        }
        let find = |name: &str| files.iter().find(|f| f.file_name().is_some_and(|n| n == name)).unwrap_or_else(|| panic!("cargo built no {name}: {files:?}")).clone();
        let host = find(&format!("tapeh-plugin-host{}", std::env::consts::EXE_SUFFIX));
        let library = find(&format!("{}tapehand_test_plugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("vst3-{}", std::process::id()));
        let bundle = folder.join("Tapeh Test.vst3");
        if cfg!(target_os = "macos") {
            mac_bundle(&bundle, &library);
        } else {
            let (system, name) = if cfg!(windows) { ("x86_64-win", "Tapeh Test.vst3") } else { ("x86_64-linux", "Tapeh Test.so") };
            let dir = bundle.join("Contents").join(system);
            std::fs::create_dir_all(&dir).expect("make the bundle");
            std::fs::copy(&library, dir.join(name)).expect("copy the plugin");
        }
        let clap_folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("clap-{}", std::process::id()));
        let clap = clap_folder.join("Tapeh Test.clap");
        std::fs::create_dir_all(&clap_folder).expect("make a folder");
        if cfg!(target_os = "macos") { mac_bundle(&clap, &library); } else { std::fs::copy(library, &clap).expect("copy the plugin"); }
        Built { host, folder, bundle, clap_folder, clap }
    })
}

/// The library is named by the bundle's Info.plist, not after the bundle.
fn mac_bundle(bundle: &Path, library: &Path) {
    let dir = bundle.join("Contents/MacOS");
    std::fs::create_dir_all(&dir).expect("make the bundle");
    std::fs::copy(library, dir.join("the plugin")).expect("copy the plugin");
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>the plugin</string>
<key>CFBundleIdentifier</key><string>org.tapehand.test</string>
<key>CFBundlePackageType</key><string>BNDL</string>
</dict></plist>
"#;
    std::fs::write(bundle.join("Contents/Info.plist"), plist).expect("write Info.plist");
}
