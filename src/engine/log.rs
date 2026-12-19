//! The log file, in `%LOCALAPPDATA%\AE-Booster\` (never in the game folder). Plain English
//! lines with the local time, so a user can send it along with a bug report.

use std::io::Write;
use std::path::PathBuf;

use super::sys;
use crate::test_mode;

/// `%LOCALAPPDATA%\AE-Booster`: the log and the settings live here.
pub fn app_dir() -> PathBuf {
    if let Some(test) = test_mode::folder() {
        return test.join("data");
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("AE-Booster")
}

pub struct FileLog {
    file: Option<std::fs::File>,
    pub path: PathBuf,
}

impl FileLog {
    /// Opens (appending) the log; past 5 MB the old one is kept as `booster.old.log`.
    pub fn open(path: Option<PathBuf>) -> Self {
        let path = path.unwrap_or_else(|| app_dir().join("booster.log"));
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 << 20) {
            let _ = std::fs::rename(&path, path.with_extension("old.log"));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Self { file, path }
    }

    pub fn line(&mut self, text: &str) {
        if let Some(f) = &mut self.file {
            let (y, mo, d, h, mi, s) = sys::local_time();
            let _ = writeln!(f, "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}  {text}");
        }
    }
}
