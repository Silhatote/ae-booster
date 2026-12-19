//! What the game still has to download in a phase, and how far it got.
//!
//! The game downloads only the entries of the phase's remote manifest whose md5 differs from
//! its local copy: the Steam install's `bundled.manifest` (or, after a game update, the phase's
//! previous `project.manifest`). Measured on phase 1: 26,876 of 78.7 thousand entries. Those
//! are the only files worth warming.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::manifest::{self, Manifest, Md5, DOWNLOAD_SUCCESS};

#[derive(Clone, Debug)]
pub struct PlanAsset {
    pub key: String,
    pub url: Arc<str>,
    /// Hash of the URL: the file's identity for the warmer.
    pub id: u64,
    pub size: u64,
    /// The game already marked it downloaded (`downloadState` 2) in the manifest.
    pub marked: bool,
}

#[derive(Clone, Debug)]
pub struct PhasePlan {
    pub package_url: String,
    /// Entries in the remote manifest.
    pub remote_total: usize,
    /// The download: what differs from the local copy, sorted by key.
    pub assets: Vec<PlanAsset>,
    pub index: HashMap<String, usize>,
    pub total_bytes: u64,
    /// Compared with the phase's previous manifest (a game update) instead of the Steam list.
    pub update: bool,
    /// When the phase's download started (the `.temp` file's creation). In an update, files on
    /// disk older than this belong to the previous version.
    pub started: Option<SystemTime>,
}

/// A file to warm.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    pub url: Arc<str>,
}

/// The phases also list the game's scripts, but the PC game uses the ones Steam installs: in a full
/// download it fetched none of the 153 listed, and the total it announces doesn't count them.
const FROM_STEAM: &str = "lua/";

/// `<packageUrl without the final slash>/<path>`.
pub fn url_of(package_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        package_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// The phase's download: the remote entries whose md5 differs from `base` (or that `base`
/// doesn't have).
pub fn build(
    remote: &Manifest,
    base: &HashMap<String, Md5>,
    update: bool,
    started: Option<SystemTime>,
) -> PhasePlan {
    let mut assets: Vec<PlanAsset> = remote
        .assets
        .iter()
        .filter(|(key, a)| !key.starts_with(FROM_STEAM) && base.get(*key) != Some(&a.md5))
        .map(|(key, a)| {
            let path = if a.path.is_empty() { key } else { &a.path };
            let url = url_of(&remote.package_url, path);
            PlanAsset {
                key: key.clone(),
                id: manifest::hash64(&url),
                url: url.into(),
                size: a.size,
                marked: a.download_state == Some(DOWNLOAD_SUCCESS),
            }
        })
        .collect();
    assets.sort_by(|a, b| a.key.cmp(&b.key));
    let index = assets
        .iter()
        .enumerate()
        .map(|(i, a)| (a.key.clone(), i))
        .collect();
    PhasePlan {
        package_url: remote.package_url.clone(),
        remote_total: remote.assets.len(),
        total_bytes: assets.iter().map(|a| a.size).sum(),
        assets,
        index,
        update,
        started,
    }
}

/// How far the game got, from what is on disk in `contents\N`.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub done: Vec<bool>,
    /// Files of the download that are done, and their size.
    pub files: usize,
    pub bytes: u64,
    /// Keys the game is downloading right now (a `<key>.tmp` exists).
    pub downloading: HashSet<String>,
    /// Folders with a download in progress.
    pub busy_dirs: HashSet<String>,
}

impl Progress {
    pub fn remaining_files(&self, plan: &PhasePlan) -> usize {
        plan.assets.len().saturating_sub(self.files)
    }
    pub fn remaining_bytes(&self, plan: &PhasePlan) -> u64 {
        plan.total_bytes.saturating_sub(self.bytes)
    }
}

fn parent(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Walks `contents\N`: a file of the download counts as done when it is on disk under its
/// final name (the game writes `<key>.tmp` and renames it when complete) or when the manifest
/// marks it downloaded.
pub fn scan(contents: &Path, plan: &PhasePlan) -> Progress {
    let mut p = Progress {
        done: plan.assets.iter().map(|a| a.marked).collect(),
        ..Default::default()
    };
    let fresh_after = plan
        .started
        .and_then(|t| t.checked_sub(Duration::from_secs(120)));
    walk(contents, &mut |rel, meta| {
        if let Some(key) = rel.strip_suffix(".tmp") {
            p.busy_dirs.insert(parent(key).to_string());
            p.downloading.insert(key.to_string());
            return;
        }
        if let Some(&i) = plan.index.get(rel) {
            if plan.update {
                if let (Some(after), Ok(modified)) = (fresh_after, meta.modified()) {
                    if modified < after {
                        return;
                    }
                }
            }
            p.done[i] = true;
        }
    });
    for (i, d) in p.done.iter().enumerate() {
        if *d {
            p.files += 1;
            p.bytes += plan.assets[i].size;
        }
    }
    p
}

/// Every file under `root`, with its path relative to it (`/` separators).
fn walk(root: &Path, f: &mut impl FnMut(&str, &std::fs::Metadata)) {
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            // On Windows this comes from the directory listing itself (no extra call).
            let Ok(meta) = e.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push((e.path(), path));
            } else {
                f(&path, &meta);
            }
        }
    }
}

/// The files to warm, in order: not done, not being downloaded this instant, not bigger than
/// `max_size` (0 = no limit); first the folders the game is working in, then the smallest.
pub fn queue(plan: &PhasePlan, progress: &Progress, max_size: u64) -> Vec<Job> {
    let mut v: Vec<(bool, u64, usize)> = plan
        .assets
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            !progress.done[*i]
                && !progress.downloading.contains(&a.key)
                && (max_size == 0 || a.size <= max_size)
        })
        .map(|(i, a)| (!progress.busy_dirs.contains(parent(&a.key)), a.size, i))
        .collect();
    v.sort_unstable();
    v.into_iter()
        .map(|(_, _, i)| {
            let a = &plan.assets[i];
            Job {
                id: a.id,
                url: a.url.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::manifest::Asset;

    fn asset(md5: u128, size: u64, state: Option<i64>) -> Asset {
        Asset {
            md5,
            path: String::new(),
            size,
            download_state: state,
        }
    }

    fn remote() -> Manifest {
        let mut m = Manifest {
            package_url: "https://cdn.test/us/".into(),
            ..Default::default()
        };
        let mut add = |key: &str, md5, size, state| {
            let mut a = asset(md5, size, state);
            a.path = format!("v1/contents/{key}");
            m.assets.insert(key.into(), a);
        };
        add("files/i18n/a.tenc", 1, 3000, None); // same as Steam: skipped
        add("files/i18n/b.tenc", 2, 3100, None); // changed
        add("files/i18n/c.tenc", 3, 2900, Some(2)); // changed, marked done
        add("files/spine/d.atlas", 4, 15000, None); // new
        add("files/movie_pc/e.usm", 5, 9_000_000, None); // new, big
        add("lua/bootstrap/f.enc", 6, 768, None); // a script: Steam's is used
        m
    }

    fn base() -> HashMap<String, Md5> {
        HashMap::from([
            ("files/i18n/a.tenc".to_string(), 1),
            ("files/i18n/b.tenc".to_string(), 20),
            ("files/i18n/c.tenc".to_string(), 30),
        ])
    }

    #[test]
    fn diff_against_the_steam_list() {
        let plan = build(&remote(), &base(), false, None);
        assert_eq!(plan.remote_total, 6);
        let keys: Vec<_> = plan.assets.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            keys,
            ["files/i18n/b.tenc", "files/i18n/c.tenc", "files/movie_pc/e.usm", "files/spine/d.atlas"]
        );
        assert_eq!(
            &*plan.assets[0].url,
            "https://cdn.test/us/v1/contents/files/i18n/b.tenc"
        );
        assert_eq!(plan.total_bytes, 3100 + 2900 + 9_000_000 + 15000);
    }

    #[test]
    fn progress_and_queue() {
        let plan = build(&remote(), &base(), false, None);
        let dir = std::env::temp_dir().join(format!("aeb-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(r"files\i18n")).unwrap();
        std::fs::create_dir_all(dir.join(r"files\spine")).unwrap();
        // b is on disk; d is being downloaded.
        std::fs::write(dir.join(r"files\i18n\b.tenc"), "x").unwrap();
        std::fs::write(dir.join(r"files\spine\d.atlas.tmp"), "x").unwrap();
        std::fs::write(dir.join("project.manifest.temp"), "{}").unwrap();
        let p = scan(&dir, &plan);
        // b (on disk) and c (marked) are done.
        assert_eq!(p.files, 2);
        assert_eq!(p.bytes, 3100 + 2900);
        assert!(p.downloading.contains("files/spine/d.atlas"));
        assert!(p.busy_dirs.contains("files/spine"));
        // d is being downloaded (skipped); e is too big for a 2 MB limit.
        assert!(queue(&plan, &p, 2 << 20).is_empty());
        let q = queue(&plan, &p, 0);
        assert_eq!(q.len(), 1);
        assert!(q[0].url.ends_with("e.usm"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_prefers_busy_folders_then_small_files() {
        let mut m = Manifest {
            package_url: "https://cdn.test/us".into(),
            ..Default::default()
        };
        for (key, size) in [
            ("files/a/1", 500u64),
            ("files/a/2", 100),
            ("files/b/1", 50),
            ("files/b/2", 900),
        ] {
            m.assets.insert(key.into(), asset(7, size, None));
        }
        let plan = build(&m, &HashMap::new(), false, None);
        let mut p = Progress {
            done: vec![false; plan.assets.len()],
            ..Default::default()
        };
        p.busy_dirs.insert("files/b".into());
        let order: Vec<String> = queue(&plan, &p, 0)
            .iter()
            .map(|j| j.url.trim_start_matches("https://cdn.test/us/").to_string())
            .collect();
        // files/b first (busy): 50, 900; then files/a by size: 100, 500.
        assert_eq!(order, ["files/b/1", "files/b/2", "files/a/2", "files/a/1"]);
    }
}
