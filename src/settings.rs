//! What the user chose, saved as JSON next to the log in `%LOCALAPPDATA%\AE-Booster\`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::log::app_dir;
use crate::i18n::Language;
use crate::play;

/// The art behind the interface and, with it, where the interface's pieces go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Look {
    /// Two characters back to back: a boost on each side of them, the download in the sea below.
    #[default]
    Pair,
    /// Dewey AS in his swirl of water: everything in the calm side of a breaking wave.
    Solo,
}

impl Look {
    /// As given on the command line.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pair" => Some(Look::Pair),
            "solo" => Some(Look::Solo),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// Warm the CDN (off: only show the real progress).
    pub boost: bool,
    /// Requests at once (16–64).
    pub concurrency: usize,
    /// Files bigger than this many MB aren't warmed (0: no limit).
    pub max_size_mb: u32,
    /// Connect to the CDN servers the game uses.
    pub pin: bool,
    /// Also warm the server group DNS points to now.
    pub warm_next: bool,
    pub http1: bool,
    /// The game folder, chosen by hand (otherwise found automatically).
    pub game_dir: Option<PathBuf>,
    /// Keep connections to the game's server ready, while the game runs through the relay.
    pub connection: bool,
    /// The game was seen running through it: the line is in Steam's launch options.
    pub connection_seen: bool,
    /// Mute the game while another window is in front.
    pub mute_in_background: bool,
    pub look: Look,
    pub animated: bool,
    /// Ask GitHub for a newer version, once a day.
    pub check_updates: bool,
    /// When it last did, in Unix seconds.
    pub last_update_check: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Language::default(),
            boost: true,
            concurrency: 32,
            max_size_mb: 2,
            pin: true,
            warm_next: true,
            http1: false,
            game_dir: None,
            connection: true,
            connection_seen: false,
            mute_in_background: false,
            look: Look::default(),
            animated: true,
            check_updates: true,
            last_update_check: 0,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        Self::read(&file_in(&app_dir())).unwrap_or_default()
    }

    pub fn read(file: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(file).ok()?;
        // (Notepad and PowerShell may save with a BOM, which serde_json rejects.)
        let mut s: Self = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        s.concurrency = s.concurrency.clamp(1, 64);
        Some(s)
    }

    pub fn save(&self) {
        let path = file_in(&app_dir());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

pub fn file_in(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

/// Uninstalling with "delete the settings and the log too": the files written here, and the
/// folder if nothing else is in it.
pub fn delete_all() {
    let dir = app_dir();
    let files = [
        "settings.json",
        "booster.log",
        "booster.old.log",
        "demo.log",
        "demo.old.log",
        "connection.json",
        "connection.ways.json",
    ];
    for file in files {
        let _ = std::fs::remove_file(dir.join(file));
    }
    // (What stays for Steam can still undo a mute.)
    if !play::something_stayed() {
        let _ = std::fs::remove_file(play::muted_file());
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_versions_settings_are_still_read() {
        let dir = std::env::temp_dir().join(format!("ae-booster-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = file_in(&dir);
        for (saved, language) in [("Auto", Language::En), ("En", Language::En), ("Pt", Language::Pt)] {
            std::fs::write(&file, format!(r#"{{"language": "{saved}", "mute_in_background": true}}"#)).unwrap();
            let read = Settings::read(&file).expect(saved);
            assert!(read.language == language && read.mute_in_background, "{saved}: {read:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
