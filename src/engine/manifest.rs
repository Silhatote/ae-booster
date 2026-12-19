//! The game's manifests: `bundled.manifest` (what the Steam install ships) and each phase's
//! remote manifest (`project.manifest.temp` while the phase downloads, `project.manifest` once
//! it is done). Both are JSON with the same entry format, the one of Cocos2d-x's
//! AssetsManagerEx; only the fields the booster needs are read.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Deserializer};

/// An MD5 as a number: millions of comparisons are cheaper than with strings.
pub type Md5 = u128;

/// The hex MD5 as a number. Anything that isn't 32 hex digits falls back to a hash of the
/// text (both sides of a comparison go through here, so equal texts stay equal).
pub fn parse_md5(s: &str) -> Md5 {
    let s = s.trim();
    if s.len() == 32 {
        if let Ok(v) = u128::from_str_radix(s, 16) {
            return v;
        }
    }
    // FNV-1a, 128 bits.
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in s.bytes() {
        h ^= b as u128;
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    h
}

/// A 64-bit FNV-1a hash, used as the identity of a URL.
pub fn hash64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn md5<'de, D: Deserializer<'de>>(d: D) -> Result<Md5, D::Error> {
    let s = String::deserialize(d)?;
    Ok(parse_md5(&s))
}

/// A number written as a number or as text (the files are generated; be lenient).
fn number<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        U(u64),
        F(f64),
        S(String),
    }
    Ok(match N::deserialize(d)? {
        N::U(v) => v,
        N::F(f) => f.max(0.0) as u64,
        N::S(s) => s.trim().parse().unwrap_or(0),
    })
}

fn state<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        I(i64),
        F(f64),
        S(String),
    }
    Ok(match Option::<N>::deserialize(d)? {
        Some(N::I(v)) => Some(v),
        Some(N::F(f)) => Some(f as i64),
        Some(N::S(s)) => s.trim().parse().ok(),
        None => None,
    })
}

/// `downloadState` 2: the game marked the file as downloaded.
pub const DOWNLOAD_SUCCESS: i64 = 2;

/// One entry of `assets`.
#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    #[serde(default, deserialize_with = "md5")]
    pub md5: Md5,
    /// Path on the CDN, relative to `packageUrl`.
    #[serde(default)]
    pub path: String,
    #[serde(default, deserialize_with = "number")]
    pub size: u64,
    #[serde(default, rename = "downloadState", deserialize_with = "state")]
    pub download_state: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub assets: HashMap<String, Asset>,
    #[serde(default, rename = "packageUrl")]
    pub package_url: String,
    #[serde(default, rename = "remoteManifestUrl")]
    pub remote_manifest_url: String,
    #[serde(default, rename = "remoteVersionUrl")]
    pub remote_version_url: String,
}

impl Manifest {
    /// key → md5, the form a diff needs.
    pub fn md5s(&self) -> HashMap<String, Md5> {
        self.assets
            .iter()
            .map(|(k, a)| (k.clone(), a.md5))
            .collect()
    }
}

/// The Steam install's list: key → md5 (the rest of each entry isn't needed, and this one has
/// 125 thousand of them).
pub fn load_bundled(path: &Path) -> Result<HashMap<String, Md5>, String> {
    #[derive(Deserialize)]
    struct Md5Only {
        #[serde(default, deserialize_with = "md5")]
        md5: Md5,
    }
    #[derive(Deserialize)]
    struct Bundled {
        #[serde(default)]
        assets: HashMap<String, Md5Only>,
    }
    let bytes = read_shared(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let b: Bundled = serde_json::from_slice(strip_bom(&bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(b.assets.into_iter().map(|(k, a)| (k, a.md5)).collect())
}

/// Reads a manifest the game may be rewriting at this very moment: opened with full sharing
/// (never blocking the game), and read again a few times while the JSON comes out truncated.
pub fn load_manifest(path: &Path) -> Result<Manifest, String> {
    let mut last = String::new();
    for attempt in 0..6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250));
        }
        match read_shared(path) {
            Ok(bytes) => match serde_json::from_slice::<Manifest>(strip_bom(&bytes)) {
                Ok(m) => return Ok(m),
                Err(e) => last = format!("{}: {e}", path.display()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", path.display()));
            }
            Err(e) => last = format!("{}: {e}", path.display()),
        }
    }
    Err(last)
}

fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b)
}

/// Reads a whole file without locking it: other programs (the game) can keep reading,
/// writing, renaming and deleting it meanwhile.
pub fn read_shared(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_SHARE_DELETE: u32 = 0x4;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let mut f = options.open(path)?;
    let mut buf = Vec::with_capacity(f.metadata().map(|m| m.len() as usize).unwrap_or(0));
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "assets": {
        "files/spine/characterSpine/104000011.atlas": {
          "md5": "e9473caa77b9474649f9aee49ef01fe0",
          "path": "36757737da7b1c7644f3c3d8405d5876747d6a66/contents/files/spine/characterSpine/104000011.atlas",
          "size": 15813
        },
        "files/i18n/lua_translation/a.tenc": {
          "md5": "00000000000000000000000000000001",
          "path": "36757737da7b1c7644f3c3d8405d5876747d6a66/contents/files/i18n/lua_translation/a.tenc",
          "size": "3120",
          "downloadState": 2
        }
      },
      "packageUrl": "https://cdn.example.net/us",
      "remoteVersionUrl": "https://api.example.net/x/version.manifest.1",
      "engineVersion": "Cocos2d-x v3.13",
      "version": "abc phased",
      "searchPaths": []
    }"#;

    #[test]
    fn parses_entries() {
        let m: Manifest = serde_json::from_str(SAMPLE).unwrap();
        assert_eq!(m.assets.len(), 2);
        let a = &m.assets["files/spine/characterSpine/104000011.atlas"];
        assert_eq!(a.size, 15813);
        assert_eq!(a.md5, 0xe9473caa77b9474649f9aee49ef01fe0);
        assert_eq!(a.download_state, None);
        let b = &m.assets["files/i18n/lua_translation/a.tenc"];
        assert_eq!(b.size, 3120);
        assert_eq!(b.download_state, Some(DOWNLOAD_SUCCESS));
        assert_eq!(m.package_url, "https://cdn.example.net/us");
    }

    #[test]
    fn md5_fallback_is_stable() {
        assert_eq!(parse_md5("not-an-md5"), parse_md5("not-an-md5"));
        assert_ne!(parse_md5("not-an-md5"), parse_md5("not-an-md6"));
        assert_eq!(parse_md5("E9473CAA77B9474649F9AEE49EF01FE0"), 0xe9473caa77b9474649f9aee49ef01fe0);
    }

    #[test]
    fn retries_truncated_json_then_gives_up() {
        let dir = std::env::temp_dir().join(format!("aeb-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.manifest.temp");
        std::fs::write(&path, &SAMPLE[..SAMPLE.len() / 2]).unwrap();
        assert!(load_manifest(&path).is_err());
        std::fs::write(&path, SAMPLE).unwrap();
        assert!(load_manifest(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
