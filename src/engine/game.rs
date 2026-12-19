//! The game folder: where it is, and what is inside.
//!
//! ```text
//! ANOTHER EDEN\
//!   AnotherEden.exe
//!   files\                                    what the Steam install ships
//!   manifests\bundled\<variant>\bundled.manifest   the list of those files (key → md5)
//!   manifests\bundled\<variant>\phase.manifest.N   one descriptor per download phase
//!   contents\N\project.manifest.temp          phase N downloading (the remote manifest)
//!   contents\N\project.manifest               phase N done
//!   contents\N\<key>                          the files downloaded in phase N
//! ```
//!
//! The booster only reads here. The one thing of its own in this folder is where it is installed
//! (see [`crate::install`]).

use std::path::{Path, PathBuf};

use super::{manifest, net, sys};

pub const EXE: &str = "AnotherEden.exe";
pub const FOLDER: &str = "ANOTHER EDEN";
/// The game on Steam.
const APP_ID: &str = "1252600";
/// The game's properties in Steam, where its launch options are.
pub const STEAM_PROPERTIES: &str = "steam://gameproperties/1252600";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseState {
    /// Not started.
    Waiting,
    /// `project.manifest.temp` exists: the game is downloading it.
    Active,
    /// `project.manifest` exists and no `.temp`.
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameDir {
    pub root: PathBuf,
}

pub fn is_game_dir(root: &Path) -> bool {
    root.join("manifests").join("bundled").is_dir()
}

impl GameDir {
    pub fn open(root: &Path) -> Option<Self> {
        is_game_dir(root).then(|| Self {
            root: root.to_path_buf(),
        })
    }

    fn bundled_root(&self) -> PathBuf {
        self.root.join("manifests").join("bundled")
    }

    /// `windows`, `windows-ap`, `windows-eu`, `windows-us`...
    pub fn variants(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.bundled_root())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    pub fn variant_dir(&self, variant: &str) -> PathBuf {
        self.bundled_root().join(variant)
    }

    pub fn bundled_manifest(&self, variant: &str) -> PathBuf {
        self.variant_dir(variant).join("bundled.manifest")
    }

    /// The variant matching a phase's `packageUrl` (`.../us` → `windows-us`), or `windows`,
    /// or any variant that has a `bundled.manifest`.
    pub fn variant_for(&self, package_url: &str) -> Option<String> {
        if let Some(region) = region_of(package_url) {
            let v = format!("windows-{region}");
            if self.bundled_manifest(&v).is_file() {
                return Some(v);
            }
        }
        if self.bundled_manifest("windows").is_file() {
            return Some("windows".into());
        }
        self.variants()
            .into_iter()
            .find(|v| self.bundled_manifest(v).is_file())
    }

    /// The servers that the downloads come from, named by what the Steam install brings.
    pub fn cdn_hosts(&self) -> Vec<String> {
        let first_phases = self.variants().into_iter().map(|v| self.variant_dir(&v).join("phase.manifest.1"));
        let mut hosts: Vec<String> = first_phases
            .filter_map(|file| manifest::load_manifest(&file).ok())
            .filter_map(|m| net::origin(&m.package_url))
            .map(|origin| origin.host)
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    }

    /// How many phases the game has: the highest N among the `phase.manifest.N` files of any
    /// variant and among the `contents\N` folders.
    pub fn phase_count(&self) -> u32 {
        let mut max = 0;
        for v in self.variants() {
            for e in std::fs::read_dir(self.variant_dir(&v)).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(n) = name
                    .strip_prefix("phase.manifest.")
                    .and_then(|n| n.parse::<u32>().ok())
                {
                    max = max.max(n);
                }
            }
        }
        for e in std::fs::read_dir(self.root.join("contents")).into_iter().flatten().flatten() {
            if let Ok(n) = e.file_name().to_string_lossy().parse::<u32>() {
                if e.path().is_dir() {
                    max = max.max(n);
                }
            }
        }
        max.min(99)
    }

    pub fn contents(&self, phase: u32) -> PathBuf {
        self.root.join("contents").join(phase.to_string())
    }

    pub fn temp_manifest(&self, phase: u32) -> PathBuf {
        self.contents(phase).join("project.manifest.temp")
    }

    pub fn done_manifest(&self, phase: u32) -> PathBuf {
        self.contents(phase).join("project.manifest")
    }

    pub fn phase_state(&self, phase: u32) -> PhaseState {
        if self.temp_manifest(phase).is_file() {
            PhaseState::Active
        } else if self.done_manifest(phase).is_file() {
            PhaseState::Done
        } else {
            PhaseState::Waiting
        }
    }
}

/// The last path segment of a package URL: `https://host/us` → `us`.
pub fn region_of(package_url: &str) -> Option<String> {
    let rest = package_url.split_once("://").map_or(package_url, |(_, r)| r);
    let path = rest.split_once('/').map(|(_, p)| p)?;
    let seg = path.trim_end_matches('/').rsplit('/').next()?;
    let ok = !seg.is_empty() && seg.len() <= 8 && seg.chars().all(|c| c.is_ascii_alphanumeric());
    ok.then(|| seg.to_ascii_lowercase())
}

/// The game folder in some Steam library, if installed.
pub fn find_installed() -> Option<PathBuf> {
    for lib in steam_libraries() {
        let common = lib.join("steamapps").join("common");
        let direct = common.join(FOLDER);
        if is_game_dir(&direct) {
            return Some(direct);
        }
        for e in std::fs::read_dir(&common).into_iter().flatten().flatten() {
            let p = e.path();
            if p.join(EXE).is_file() && is_game_dir(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// Steam's own folder plus every library listed in `libraryfolders.vdf`.
pub fn steam_libraries() -> Vec<PathBuf> {
    let mut libs = Vec::new();
    if let Some(steam) = sys::steam_path() {
        libs.push(steam.clone());
        let vdf = steam.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = std::fs::read_to_string(vdf) {
            for p in parse_library_paths(&text) {
                if !libs.iter().any(|l| same_path(l, &p)) {
                    libs.push(p);
                }
            }
        }
    }
    libs
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// The `"path"` values of a `libraryfolders.vdf`.
pub fn parse_library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let t = quoted(line);
            (t.len() >= 2 && t[0].eq_ignore_ascii_case("path"))
                .then(|| PathBuf::from(t[1].replace("\\\\", "\\")))
        })
        .collect()
}

/// What a Steam account on this computer has in the game's launch options.
pub struct LaunchOptions {
    /// When Steam saved them: some time after they change (when a game closes, for one), not at
    /// once.
    pub saved: std::time::SystemTime,
    pub line: Option<String>,
}

/// One for each account.
pub fn launch_options() -> Vec<LaunchOptions> {
    let Some(steam) = sys::steam_path() else {
        return Vec::new();
    };
    std::fs::read_dir(steam.join("userdata"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|account| {
            let file = account.path().join("config").join("localconfig.vdf");
            let saved = std::fs::metadata(&file).and_then(|m| m.modified()).ok()?;
            let vdf = std::fs::read(&file).ok()?;
            Some(LaunchOptions {
                saved,
                line: parse_launch_options(&String::from_utf8_lossy(&vdf)),
            })
        })
        .collect()
}

/// The game's `"LaunchOptions"` in a `localconfig.vdf`, inside `"apps"` and its id.
pub fn parse_launch_options(vdf: &str) -> Option<String> {
    let mut path: Vec<String> = Vec::new();
    let mut name = String::new();
    for line in vdf.lines() {
        match (line.trim(), &quoted(line)[..]) {
            ("{", _) => path.push(std::mem::take(&mut name)),
            ("}", _) => {
                path.pop();
            }
            (_, [section]) => name = section.clone(),
            (_, [key, value]) if key.eq_ignore_ascii_case("LaunchOptions") => {
                if let [.., apps, id] = &path[..] {
                    if apps.eq_ignore_ascii_case("apps") && id == APP_ID {
                        return Some(value.replace("\\\"", "\"").replace("\\\\", "\\"));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// The quoted strings of a VDF line (escaped quotes kept as `\"`).
fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (&mut cur, c) {
            (Some(s), '\\') => {
                s.push('\\');
                if let Some(n) = chars.next() {
                    s.push(n);
                }
            }
            (Some(_), '"') => out.push(cur.take().unwrap()),
            (Some(s), c) => s.push(c),
            (None, '"') => cur = Some(String::new()),
            (None, _) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_paths() {
        let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
	}
	"1"
	{
		"path"		"E:\\SteamLibrary"
		"apps"
		{
			"228980"		"0"
		}
	}
}"#;
        assert_eq!(
            parse_library_paths(vdf),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"E:\SteamLibrary")
            ]
        );
    }

    #[test]
    fn launch_options_of_the_game() {
        let vdf = r#""UserLocalConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"228980"
					{
						"LaunchOptions"		"-other"
					}
					"1252600"
					{
						"LastPlayed"		"1797640000"
						"cloud"
						{
							"last_sync_state"		"synchronized"
						}
						"LaunchOptions"		"\"C:\\Users\\A B\\ae-booster.exe\" --play %command%"
					}
				}
			}
		}
	}
	"apptickets"
	{
		"1252600"		"0a"
	}
}"#;
        assert_eq!(
            parse_launch_options(vdf).as_deref(),
            Some(r#""C:\Users\A B\ae-booster.exe" --play %command%"#)
        );
        assert_eq!(parse_launch_options(&vdf.replace("1252600", "1252601")), None);
        assert_eq!(parse_launch_options(&vdf.replace("\"LaunchOptions\"\t\t\"\\", "\"Other\"\t\t\"\\")), None);
        assert_eq!(parse_launch_options(""), None);
    }

    #[test]
    fn regions() {
        assert_eq!(region_of("https://cdn.example.net/us").as_deref(), Some("us"));
        assert_eq!(region_of("https://cdn.example.net/eu/").as_deref(), Some("eu"));
        assert_eq!(region_of("http://cdn.test:8080/ap").as_deref(), Some("ap"));
        assert_eq!(region_of("https://cdn.example.net"), None);
    }

    #[test]
    fn layout() {
        let root = std::env::temp_dir().join(format!("aeb-game-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(r"manifests\bundled\windows")).unwrap();
        std::fs::create_dir_all(root.join(r"manifests\bundled\windows-us")).unwrap();
        std::fs::write(root.join(r"manifests\bundled\windows\bundled.manifest"), "{}").unwrap();
        std::fs::write(root.join(r"manifests\bundled\windows-us\bundled.manifest"), "{}").unwrap();
        for n in 1..=16 {
            std::fs::write(
                root.join(format!(r"manifests\bundled\windows-us\phase.manifest.{n}")),
                "{}",
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join(r"contents\1")).unwrap();
        std::fs::create_dir_all(root.join(r"contents\2")).unwrap();
        std::fs::write(root.join(r"contents\1\project.manifest"), "{}").unwrap();
        std::fs::write(root.join(r"contents\2\project.manifest.temp"), "{}").unwrap();

        let g = GameDir::open(&root).unwrap();
        assert_eq!(g.phase_count(), 16);
        assert_eq!(g.phase_state(1), PhaseState::Done);
        assert_eq!(g.phase_state(2), PhaseState::Active);
        assert_eq!(g.phase_state(3), PhaseState::Waiting);
        assert_eq!(g.variant_for("https://x/us").as_deref(), Some("windows-us"));
        assert_eq!(g.variant_for("https://x/eu").as_deref(), Some("windows"));

        assert!(g.cdn_hosts().is_empty(), "they don't name any");
        for (variant, url) in [
            ("windows-us", "https://cdn.example.net/us"),
            ("windows-ap", "https://cdn.example.net/ap"),
            ("windows-eu", "https://another.example.net/eu"),
        ] {
            let dir = root.join(r"manifests\bundled").join(variant);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("phase.manifest.1"), format!(r#"{{"packageUrl": "{url}"}}"#)).unwrap();
        }
        assert_eq!(g.cdn_hosts(), ["another.example.net", "cdn.example.net"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
