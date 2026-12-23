//! Small helpers: UTC timestamps without a date crate, run ids, finding programs on PATH.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// (year, month, day) of a day count since 1970-01-01 (Howard Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn parts(t: SystemTime) -> (i64, u32, u32, u64, u64, u64, u32) {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let (y, mo, day) = civil((secs / 86_400) as i64);
    let s = secs % 86_400;
    (y, mo, day, s / 3600, (s / 60) % 60, s % 60, d.subsec_millis())
}

/// `2026-12-21T15:30:12.345Z`.
pub fn timestamp(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s, ms) = parts(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

/// Now, as [timestamp].
pub fn now() -> String { timestamp(SystemTime::now()) }

/// A run id: `20261221T153012Z-<pid>` (sortable, unique per process and second).
pub fn run_id() -> String {
    let (y, mo, d, h, mi, s, _) = parts(SystemTime::now());
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z-{}", std::process::id())
}

/// Find a program: a name with a path separator is taken as a path (it must exist); a bare name
/// is looked up on PATH (on Windows also with each PATHEXT extension, since `Command` does not
/// try `.cmd` / `.bat` on its own).
pub fn find_program(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let exts: Vec<String> = if cfg!(windows) {
        let pe = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        std::iter::once(String::new()).chain(pe.split(';').filter(|e| !e.is_empty()).map(|e| e.to_ascii_lowercase())).collect()
    } else {
        vec![String::new()]
    };
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let c = dir.join(format!("{name}{ext}"));
            if c.is_file() {
                // On Windows a bare name without an extension is usually not runnable (e.g. a
                // shell script next to the .cmd npm writes); prefer one with an extension.
                if cfg!(windows) && ext.is_empty() && c.extension().is_none() { continue; }
                return Some(c);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2026-12-21T15:30:12.345Z
        let t = UNIX_EPOCH + Duration::from_millis(1_797_867_012_345);
        assert_eq!(timestamp(t), "2026-12-21T15:30:12.345Z");
        // A leap day.
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert_eq!(timestamp(t), "2000-02-29T00:00:00.000Z");
        let id = run_id();
        assert!(id.contains('T') && id.contains("Z-"), "{id}");
    }

    #[test]
    fn programs() {
        assert!(find_program("tapeh-surely-not-a-program-xyz").is_none());
        assert!(find_program("./no/such/file").is_none());
        let me = std::env::current_exe().unwrap();
        assert_eq!(find_program(me.to_str().unwrap()), Some(me));
    }
}
