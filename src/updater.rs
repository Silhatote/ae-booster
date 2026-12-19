//! Updates. Once a day, if the user didn't turn it off, the booster asks GitHub which versions are
//! published; a newer one is offered in the window and, on a click, downloaded, checked against the
//! size and the SHA-256 that GitHub tells, and put in this one's place.
//!
//! The download's address is made here, from the version's number, and never taken from the answer.
//! What is published is the installer, which is the booster itself: an installed one hands over to
//! it (see [`install::apply_update`]), and one that runs without being installed is simply replaced
//! by it. Either way the window closes and opens again.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, ViewportCommand};
use reqwest::{header, StatusCode};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::engine::net::USER_AGENT;
use crate::{install, test_mode};

/// The booster's releases on GitHub: where they are listed, and where their files are.
const RELEASES: &str = "https://api.github.com/repos/Silhatote/ae-booster/releases";
const FILES: &str = "https://github.com/Silhatote/ae-booster/releases/download";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const DAY: u64 = 24 * 60 * 60;
/// More than this isn't the booster.
const LARGEST: u64 = 200 << 20;

/// A published version.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// "0.2.0", or "0.2.0-test.1".
    pub version: String,
    /// What changed, in a line or two. May be empty.
    pub notes: String,
    url: String,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// There is no version to change to.
    Unpublished,
    Available(Release),
    /// With how much arrived (0 to 1).
    Downloading(Release, f32),
    /// GitHub didn't say.
    Failed(String),
    /// The update on offer didn't work. It can be tried again.
    NotUpdated(Release, String),
}

/// Asks and downloads on threads of its own; the window reads the state.
#[derive(Clone, Default)]
pub struct Updater(Arc<Mutex<State>>);

impl Updater {
    pub fn state(&self) -> State {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set(&self, state: State, ctx: &egui::Context) {
        if let Ok(mut s) = self.0.lock() {
            *s = state;
        }
        ctx.request_repaint();
    }

    /// Asks GitHub which version is the newest.
    pub fn check(&self, ctx: &egui::Context) {
        if matches!(self.state(), State::Checking | State::Downloading(..)) {
            return;
        }
        let Some(site) = site() else {
            return self.set(State::Unpublished, ctx);
        };
        self.set(State::Checking, ctx);
        self.work(ctx, State::Failed, |_, http| async move {
            Ok(match published(&http, &site).await? {
                None => State::Unpublished,
                Some(r) if is_newer(&r.version, VERSION) => State::Available(r),
                Some(_) => State::UpToDate,
            })
        });
    }

    /// Downloads the version on offer, puts it in this one's place and closes the window.
    pub fn update(&self, ctx: &egui::Context) {
        let (State::Available(release) | State::NotUpdated(release, _)) = self.state() else {
            return;
        };
        self.set(State::Downloading(release.clone(), 0.0), ctx);
        let (window, offer) = (ctx.clone(), release.clone());
        self.work(ctx, |e| State::NotUpdated(offer, e), |updater, http| async move {
            let program = download(&http, &release, |part| {
                updater.set(State::Downloading(release.clone(), part), &window);
            })
            .await?;
            put_in_place(&program).map_err(|e| {
                trf!("Não deu para trocar o programa: {}", "Couldn't replace the program: {}", e)
            })?;
            window.send_viewport_cmd(ViewportCommand::Close);
            Ok(State::Downloading(release, 1.0))
        });
    }

    /// Runs `what` on a thread. The state it returns is the next one, or `failed` with its error.
    fn work<F>(
        &self,
        ctx: &egui::Context,
        failed: impl FnOnce(String) -> State + Send + 'static,
        what: impl FnOnce(Updater, reqwest::Client) -> F + Send + 'static,
    ) where
        F: std::future::Future<Output = Result<State, String>>,
    {
        let (updater, ctx) = (self.clone(), ctx.clone());
        let _ = std::thread::Builder::new()
            .name("updater".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
                let result = runtime.map_err(|e| e.to_string()).and_then(|runtime| {
                    let http = client().map_err(|e| e.to_string())?;
                    runtime.block_on(what(updater.clone(), http))
                });
                updater.set(result.unwrap_or_else(failed), &ctx);
            });
    }
}

/// Is it time to ask again? (`last`: when it last did, in Unix seconds. A clock that was set back
/// doesn't put it off.)
pub fn is_due(last: u64, now: u64) -> bool {
    now < last || now - last >= DAY
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where the releases are listed, and where their files are.
struct Site {
    list: String,
    files: String,
}

/// GitHub. (Nothing goes to the internet from a test.)
fn site() -> Option<Site> {
    Some(match test_mode::folder() {
        Some(_) => {
            let test = test_mode::site()?;
            Site {
                list: format!("{test}/releases"),
                files: format!("{test}/download"),
            }
        }
        None => Site {
            list: RELEASES.into(),
            files: FILES.into(),
        },
    })
}

fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .https_only(test_mode::folder().is_none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
}

/// The newest version that this one can change to, if there is one.
async fn published(http: &reqwest::Client, site: &Site) -> Result<Option<Release>, String> {
    let no_answer = |e| trf!("Não deu para procurar: {}.", "Couldn't check: {}.", reason(e));
    let answer = http
        .get(&site.list)
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(no_answer)?;
    // (That is what GitHub says too of a project that isn't open to everyone.)
    if answer.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let text = answer.error_for_status().map_err(no_answer)?.text().await.map_err(no_answer)?;
    let list: Vec<Value> = serde_json::from_str(&text).map_err(|_| {
        tr!(
            "O GitHub respondeu algo que não dá para entender.",
            "GitHub answered something that makes no sense."
        )
    })?;
    Ok(newest(&list, &site.files, VERSION))
}

/// The newest of these releases for whoever has the version `mine`. The test versions are only for
/// those who have one.
fn newest(list: &[Value], files: &str, mine: &str) -> Option<Release> {
    list.iter()
        .filter_map(|release| read_release(release, files))
        .filter(|release| is_test(mine) || !is_test(&release.version))
        .max_by_key(|release| numbers(&release.version))
}

/// A release on GitHub, if it has the installer.
fn read_release(json: &Value, files: &str) -> Option<Release> {
    let version = json["tag_name"].as_str()?.strip_prefix('v')?;
    numbers(version)?;
    let name = format!("AE-Booster-{version}-Setup.exe");
    let setup = json["assets"].as_array()?.iter().find(|file| file["name"] == name)?;
    let sha256 = setup["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    let bytes = setup["size"].as_u64()?;
    let valid = sha256.len() == 64
        && sha256.bytes().all(|b| b.is_ascii_hexdigit())
        && (1..=LARGEST).contains(&bytes);
    valid.then(|| Release {
        url: format!("{files}/v{version}/{name}"),
        version: version.into(),
        notes: first_sentence(json["body"].as_str().unwrap_or_default()),
        bytes,
        sha256,
    })
}

/// The notes of a release open with what changed, in a sentence or two; the rest is for its page on
/// GitHub. (A title, a picture or a list isn't that.)
fn first_sentence(notes: &str) -> String {
    let line = notes.lines().map(str::trim).find(|line| !line.is_empty());
    line.filter(|line| !line.starts_with(['#', '!', '[', '<', '|', '>', '-', '*']))
        .map(|line| line.replace(['*', '`'], ""))
        .unwrap_or_default()
}

/// "0.2.0" → [0, 2, 0, MAX]; a test version, "0.2.0-test.1" → [0, 2, 0, 1]: they compare in the order
/// they come out. Nothing else is a version: it goes into an address.
fn numbers(version: &str) -> Option<[u32; 4]> {
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok())?;
    let (version, test) = match version.split_once("-test.") {
        Some((version, test)) => (version, number(test)?),
        None => (version, u32::MAX),
    };
    let parts: Vec<&str> = version.split('.').collect();
    match parts[..] {
        [a, b, c] => Some([number(a)?, number(b)?, number(c)?, test]),
        _ => None,
    }
}

/// Is the published version newer than `mine`?
fn is_newer(published: &str, mine: &str) -> bool {
    matches!((numbers(published), numbers(mine)), (Some(p), Some(m)) if p > m)
}

fn is_test(version: &str) -> bool {
    numbers(version).is_some_and(|[.., test]| test != u32::MAX)
}

/// What went wrong, without the address and the library's own words.
fn reason(e: reqwest::Error) -> String {
    match e.status() {
        Some(status) => trf!("o GitHub respondeu com o erro {}", "GitHub answered with error {}", status.as_u16()),
        None => tr!("o GitHub não respondeu", "GitHub didn't answer").into(),
    }
}

/// Downloads a version to the temporary folder, and checks that it is the one that was published.
async fn download(http: &reqwest::Client, r: &Release, progress: impl Fn(f32)) -> Result<PathBuf, String> {
    let failed = |e: String| trf!("O download falhou: {}.", "The download failed: {}.", e);
    let answer = http.get(&r.url).send().await.and_then(|a| a.error_for_status());
    let mut answer = answer.map_err(|e| failed(reason(e)))?;
    let mut program = Vec::with_capacity(r.bytes as usize);
    while let Some(part) = answer.chunk().await.map_err(|e| failed(reason(e)))? {
        program.extend_from_slice(&part);
        if program.len() as u64 > r.bytes {
            break;
        }
        progress(program.len() as f32 / r.bytes as f32);
    }
    if program.len() as u64 != r.bytes || format!("{:x}", Sha256::digest(&program)) != r.sha256 {
        return Err(failed(
            tr!("o arquivo não é o que foi publicado", "the file isn't the one that was published").into(),
        ));
    }
    let file = std::env::temp_dir().join(format!("ae-booster-update-{}.exe", r.version));
    std::fs::write(&file, &program).map_err(|e| failed(e.to_string()))?;
    Ok(file)
}

/// Replaces this program with the one downloaded, and opens it (it waits for this window to close).
fn put_in_place(program: &Path) -> std::io::Result<()> {
    if install::runs_installed() {
        return install::hand_over(program);
    }
    let me = std::env::current_exe()?;
    install::put_copy(program, &me)?;
    let _ = std::fs::remove_file(program);
    std::process::Command::new(&me).arg("--replace").spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use serde_json::json;

    use super::*;

    #[test]
    fn newer_versions() {
        for (published, mine) in [
            ("0.2.0", "0.1.0"),
            ("1.0.0", "0.9.9"),
            ("0.10.0", "0.9.0"),
            ("0.1.0", "0.1.0-test.2"),
            ("0.2.0", "0.1.0-test.2"),
            ("0.1.0-test.3", "0.1.0-test.2"),
            ("0.1.0-test.10", "0.1.0-test.9"),
            ("0.2.0-test.1", "0.1.0"),
        ] {
            assert!(is_newer(published, mine), "{published} > {mine}");
        }
        for (published, mine) in [
            ("0.1.0", "0.1.0"),
            ("0.1.0", "0.2.0"),
            ("0.1.0", "0.2.0-test.1"),
            ("0.1.0-test.2", "0.1.0-test.2"),
            ("0.1.0-test.3", "0.1.0"),
            ("0.2", "0.1.0"),
        ] {
            assert!(!is_newer(published, mine), "{published} <= {mine}");
        }
        assert!(numbers(VERSION).is_some(), "{VERSION}: nobody could change to this one");
    }

    #[test]
    fn once_a_day() {
        assert!(is_due(0, unix_now()));
        assert!(!is_due(1000, 1000 + DAY - 1));
        assert!(is_due(1000, 1000 + DAY));
        assert!(is_due(1000, 900), "the clock was set back");
    }

    /// A release, as GitHub tells of it.
    fn on_github(version: &str) -> Value {
        json!({
            "tag_name": format!("v{version}"),
            "body": "\r\n Faster on **bad** days. \r\n\r\n## What's new\r\n",
            "assets": [
                { "name": "ae-booster.exe", "size": 1, "digest": null },
                {
                    "name": format!("AE-Booster-{version}-Setup.exe"),
                    "size": 14_000_000,
                    "digest": format!("sha256:{}", "AB".repeat(32)),
                    "browser_download_url": "https://elsewhere.example/other.exe",
                },
            ],
        })
    }

    #[test]
    fn reads_a_release() {
        let good = on_github("0.3.1");
        let r = read_release(&good, "https://files.example").unwrap();
        assert_eq!(
            r.url,
            "https://files.example/v0.3.1/AE-Booster-0.3.1-Setup.exe",
            "made here, not taken from the answer"
        );
        assert_eq!((r.version.as_str(), r.notes.as_str()), ("0.3.1", "Faster on bad days."));
        assert_eq!((r.bytes, r.sha256), (14_000_000, "ab".repeat(32)));
        for version in ["../0.3.1", "0.3", "0.+3.1", "0..1", "0.3.1-beta.1", "0.3.1-test.", "0.3.1-test.1/.."] {
            assert_eq!(read_release(&on_github(version), ""), None, "{version}");
        }
        for (field, value) in [
            ("name", json!("ae-booster.exe")),
            ("digest", json!("sha256:xyz")),
            ("digest", json!(format!("sha512:{}", "ab".repeat(32)))),
            ("digest", json!(null)),
            ("size", json!(0)),
            ("size", json!(LARGEST + 1)),
            ("size", json!(null)),
        ] {
            let mut bad = good.clone();
            bad["assets"][1][field] = value;
            assert_eq!(read_release(&bad, ""), None, "{bad}");
        }
        assert_eq!(read_release(&json!({ "tag_name": "v0.3.1" }), ""), None, "without files");
    }

    #[test]
    fn test_versions_are_for_those_who_have_one() {
        let newest = |versions: &[&str], mine: &str| {
            let list: Vec<Value> = versions.iter().map(|v| on_github(v)).collect();
            newest(&list, "", mine).map(|r| r.version)
        };
        let all = ["0.2.0-test.2", "0.1.9", "nightly", "0.2.0-test.10", "0.1.10"];
        assert_eq!(newest(&all, "0.1.0").as_deref(), Some("0.1.10"));
        assert_eq!(newest(&all, "0.1.0-test.2").as_deref(), Some("0.2.0-test.10"));
        assert_eq!(newest(&["0.2.0-test.3", "0.2.0"], "0.2.0-test.1").as_deref(), Some("0.2.0"));
        assert_eq!(newest(&["0.2.0-test.1"], "0.1.0"), None);
    }

    #[test]
    fn shows_only_the_sentence_that_opens_the_notes() {
        for (notes, shown) in [
            ("Uses `less` memory.\nAnd more.", "Uses less memory."),
            ("", ""),
            ("## What's new\nFaster.", ""),
            ("![Window](window.png)\nFaster.", ""),
            ("- faster", ""),
        ] {
            assert_eq!(first_sentence(notes), shown, "{notes}");
        }
    }

    /// A site that gives each request the next answer.
    fn pretend_site(answers: Vec<(u16, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut client, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    client.read_exact(&mut byte).unwrap();
                    request.extend(byte);
                }
                let head = format!("HTTP/1.1 {status} x\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                client.write_all(&[head.as_bytes(), &body].concat()).unwrap();
            }
        });
        address
    }

    fn run<T>(what: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(what)
    }

    #[test]
    fn without_a_version_to_change_to() {
        let page = b"<!doctype html><title>A page</title>".to_vec();
        let old = serde_json::to_vec(&json!([{ "tag_name": "v0.0.1", "assets": [] }])).unwrap();
        let address = pretend_site(vec![
            (404, vec![]),
            (200, b"[]".to_vec()),
            (200, old),
            (200, page),
            (200, b"{}".to_vec()),
            (403, vec![]),
        ]);
        let http = reqwest::Client::new();
        let ask = |address: &str| {
            let site = Site {
                list: address.into(),
                files: address.into(),
            };
            run(published(&http, &site))
        };
        for what in ["not open to everyone", "no release", "none with the installer"] {
            assert_eq!(ask(&address), Ok(None), "{what}");
        }
        for what in ["a page", "not a list"] {
            assert!(ask(&address).is_err(), "{what}");
        }
        let error = ask(&address).unwrap_err();
        assert!(error.contains("403") && !error.contains("http"), "{error}");
        let error = ask("http://127.0.0.1:1").unwrap_err();
        assert!(!error.contains("127.0.0.1"), "{error}");
    }

    #[test]
    fn only_what_was_announced_is_kept() {
        let program = vec![7u8; 100_000];
        let release = |version: &str, bytes: u64, url: &str| Release {
            version: version.into(),
            notes: String::new(),
            url: url.into(),
            bytes,
            sha256: format!("{:x}", Sha256::digest(&program)),
        };
        let mut changed = program.clone();
        changed[500] = 8;
        let longer = [program.clone(), vec![7]].concat();
        let site = pretend_site(vec![
            (200, program.clone()),
            (200, changed),
            (200, longer),
            (200, program[..99_999].to_vec()),
            (404, vec![]),
        ]);
        let http = reqwest::Client::new();
        let last = std::cell::Cell::new(0.0);
        let version = format!("0.0.{}", std::process::id());
        let r = release(&version, 100_000, &site);
        let file = run(download(&http, &r, |part| last.set(part))).unwrap();
        assert_eq!(last.get(), 1.0);
        assert_eq!(std::fs::read(&file).unwrap(), program);
        std::fs::remove_file(&file).unwrap();
        for what in ["changed", "longer", "cut short", "not there"] {
            assert!(run(download(&http, &r, |_| {})).is_err(), "{what}");
            assert!(!file.exists(), "{what}");
        }
    }
}
