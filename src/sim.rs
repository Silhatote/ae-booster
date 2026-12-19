//! Demo mode (`--simulate`), and the playground of the end-to-end tests: a pretend game
//! downloading from a pretend CDN on this computer, with the real ones' behaviour.
//!
//! - The CDN has two server groups (127.0.0.1/.2 and 127.0.1.1/.2) with separate caches. An
//!   answer a group hasn't cached takes about half a second; a cached one, a few milliseconds.
//!   A file's HEAD and its GET are cached apart.
//! - DNS points to one group and moves to the other every so often.
//! - The game downloads six files at a time (for each, a HEAD and then the GET) over keep-alive
//!   connections that it replaces every six files (picking the IP DNS gives at that moment),
//!   writes `<file>.tmp`, renames it, and rewrites `project.manifest.temp` with `downloadState`
//!   2 as it goes.
//!
//! Everything lives in a temporary folder that is deleted afterwards.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::engine::{sys::ProcessInfo, Env};
use crate::relay;

pub const HOST: &str = "cdn.example.test";
const PID: u32 = 4_000_001;
const VERSION: &str = "5e1f0c0ffee00000000000000000000000d3m0aa";

#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Files the game downloads in phase 1, and entries that "come with the Steam install".
    pub phase1_files: usize,
    pub phase1_unchanged: usize,
    /// Phases after the first (at most 15), with this many files each, of these sizes.
    pub later_phases: u32,
    pub later_files: usize,
    pub later_size: (u64, u64),
    /// Milliseconds the CDN takes for an answer it hasn't cached, and for a cached one.
    pub cold_ms: (u64, u64),
    pub warm_ms: (u64, u64),
    /// The game's own time per file.
    pub game_ms: u64,
    /// DNS moves to the other server group this often (0: never).
    pub dns_switch_secs: u64,
    /// Before the game starts downloading.
    pub start_delay_ms: u64,
    /// A phase lasts at least this long (the real game also fetches its manifests, and the
    /// big phases take minutes).
    pub phase_min_ms: u64,
}

impl SimConfig {
    /// For the demo: a few minutes, with numbers like the real ones (the game reached over 70 files
    /// per second with everything ready for it).
    pub fn demo() -> Self {
        Self {
            phase1_files: 4000,
            phase1_unchanged: 1800,
            later_phases: 15,
            later_files: 4,
            later_size: (120_000, 700_000),
            cold_ms: (210, 260),
            warm_ms: (12, 40),
            game_ms: 40,
            dns_switch_secs: 100,
            start_delay_ms: 2500,
            phase_min_ms: 4000,
        }
    }

    /// For the tests: seconds, not minutes.
    #[cfg(test)]
    pub fn fast() -> Self {
        Self {
            phase1_files: 300,
            phase1_unchanged: 100,
            later_phases: 2,
            later_files: 3,
            later_size: (2_000, 6_000),
            cold_ms: (300, 350),
            warm_ms: (2, 5),
            game_ms: 20,
            dns_switch_secs: 0,
            start_delay_ms: 0,
            phase_min_ms: 3000,
        }
    }
}

struct Entry {
    key: String,
    path: String,
    md5: String,
    size: u64,
    /// Differs from the Steam install: the game downloads it.
    changed: bool,
}

struct State {
    cfg: SimConfig,
    port: u16,
    quit: AtomicBool,
    game_running: AtomicBool,
    dns_group: AtomicUsize,
    groups: [[IpAddr; 2]; 2],
    /// The answers each group has cached: (is it the HEAD, path).
    caches: [Mutex<HashSet<(bool, String)>>; 2],
    sizes: RwLock<HashMap<String, u64>>,
    forbidden: Mutex<HashSet<String>>,
    /// The game's open connections: connection id → server.
    conns: Mutex<HashMap<u64, SocketAddr>>,
    next_conn: AtomicU64,
    /// Every request the CDN got (kept for the tests).
    #[cfg(test)]
    requests: Mutex<Vec<Request>>,
    /// Files the game finished, all phases together.
    game_files: AtomicU64,
    phases_done: AtomicU32,
}

/// A request the pretend CDN got.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct Request {
    pub at: Instant,
    pub group: usize,
    pub head: bool,
    pub path: String,
    pub from_booster: bool,
}

pub struct Sim {
    pub dir: PathBuf,
    state: Arc<State>,
}

impl Sim {
    pub fn start(cfg: SimConfig) -> Result<Self, String> {
        cleanup_stale();
        let dir = std::env::temp_dir().join(format!(
            "ae-booster-sim-{}-{}",
            std::process::id(),
            NEXT_SIM.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

        let ip = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        let groups = [
            [ip(127, 0, 0, 1), ip(127, 0, 0, 2)],
            [ip(127, 0, 1, 1), ip(127, 0, 1, 2)],
        ];
        // The same port on the four addresses (the URL carries one port).
        let (port, listeners) = bind_all(&groups)?;

        let state = Arc::new(State {
            cfg: cfg.clone(),
            port,
            quit: AtomicBool::new(false),
            game_running: AtomicBool::new(false),
            dns_group: AtomicUsize::new(0),
            groups,
            caches: [Mutex::new(HashSet::new()), Mutex::new(HashSet::new())],
            sizes: RwLock::new(HashMap::new()),
            forbidden: Mutex::new(HashSet::new()),
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            #[cfg(test)]
            requests: Mutex::new(Vec::new()),
            game_files: AtomicU64::new(0),
            phases_done: AtomicU32::new(0),
        });

        let phases = make_install(&dir, &state)?;
        for (group, l) in listeners {
            let s = state.clone();
            std::thread::spawn(move || accept(l, group, s));
        }
        if cfg.dns_switch_secs > 0 {
            let s = state.clone();
            std::thread::spawn(move || {
                let mut waited = 0;
                while !s.quit.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(250));
                    waited += 250;
                    if waited >= s.cfg.dns_switch_secs * 1000 {
                        waited = 0;
                        s.dns_group.fetch_xor(1, Ordering::Relaxed);
                    }
                }
            });
        }
        {
            let s = state.clone();
            let d = dir.clone();
            std::thread::spawn(move || game(s, d, phases));
        }
        Ok(Self { dir, state })
    }

    /// The engine's view of this pretend computer.
    pub fn env(&self) -> Env {
        let (s1, s2, s3) = (self.state.clone(), self.state.clone(), self.state.clone());
        let (dir1, dir2) = (self.dir.clone(), self.dir.clone());
        Env {
            find_game: Box::new(move || {
                s1.game_running.load(Ordering::Relaxed).then(|| ProcessInfo {
                    pid: PID,
                    exe: Some(dir1.join("AnotherEden.exe")),
                })
            }),
            endpoints: Box::new(move |pid| {
                if pid != PID {
                    return Vec::new();
                }
                s2.conns.lock().unwrap().values().copied().collect()
            }),
            resolve: Box::new(move |host, _| {
                if host.eq_ignore_ascii_case(HOST) {
                    s3.groups[s3.dns_group.load(Ordering::Relaxed)].to_vec()
                } else {
                    Vec::new()
                }
            }),
            find_installed: Box::new(move || Some(dir2.clone())),
            connection: Box::new({
                let start = Instant::now();
                move || Some(connection_after(start.elapsed()))
            }),
            muted_file: None,
        }
    }

    /// Answers 403 for this file (tests).
    #[cfg(test)]
    pub fn forbid(&self, key: &str) {
        let path = format!("/us/{VERSION}/contents/{key}");
        self.state.forbidden.lock().unwrap().insert(path);
    }

    /// Requests the CDN got, in order.
    #[cfg(test)]
    pub fn requests(&self) -> Vec<Request> {
        self.state.requests.lock().unwrap().clone()
    }

    #[cfg(test)]
    pub fn game_files(&self) -> u64 {
        self.state.game_files.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn phases_done(&self) -> u32 {
        self.state.phases_done.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn switch_dns(&self) {
        self.state.dns_group.fetch_xor(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn phase1_key(i: usize) -> String {
        phase1_key(i)
    }

    /// The URL path of a phase-1 file on the pretend CDN.
    #[cfg(test)]
    pub fn phase1_path(i: usize) -> String {
        format!("/us/{VERSION}/contents/{}", phase1_key(i))
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        self.state.quit.store(true, Ordering::Relaxed);
        self.state.game_running.store(false, Ordering::Relaxed);
        // Let the pretend game's threads notice before the folder goes. (One may still be writing
        // a file there.)
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(400));
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                break;
            }
        }
    }
}

/// The pretend game's connection booster: a request every few seconds, with the real server's
/// times.
fn connection_after(playing: Duration) -> relay::Status {
    let requests = 40 + playing.as_secs() / 3;
    let trip = 208.0;
    // (The first two find nothing ready.)
    let cold = 2;
    let mut rng = Rng(0x5EED);
    let all: Vec<relay::Request> = (0..requests)
        .map(|k| {
            let ready = k >= cold;
            let connect = if ready { 0.0 } else { trip };
            relay::Request {
                ms: rng.range((790, 1090)) as f32 + connect,
                ready,
                trip_ms: trip,
                ..relay::Request::default()
            }
        })
        .collect();
    relay::Status {
        requests,
        ready: requests - cold,
        saved_ms: (requests - cold) as f64 * trip as f64,
        trip_ms: Some(trip),
        lost: 0.0,
        last: all[all.len().saturating_sub(60)..].to_vec(),
    }
}

static NEXT_SIM: AtomicUsize = AtomicUsize::new(0);

type Listeners = Vec<(usize, TcpListener)>;

/// Listens on one port on all four addresses (a port free on the first may be taken on
/// another: try a few).
fn bind_all(groups: &[[IpAddr; 2]; 2]) -> Result<(u16, Listeners), String> {
    let mut last = String::new();
    for _ in 0..20 {
        let first = TcpListener::bind(SocketAddr::new(groups[0][0], 0)).map_err(|e| e.to_string())?;
        let port = first.local_addr().map_err(|e| e.to_string())?.port();
        let mut listeners = vec![(0usize, first)];
        let mut ok = true;
        for (g, ips) in groups.iter().enumerate() {
            for (k, ip) in ips.iter().enumerate() {
                if g == 0 && k == 0 {
                    continue;
                }
                match TcpListener::bind(SocketAddr::new(*ip, port)) {
                    Ok(l) => listeners.push((g, l)),
                    Err(e) => {
                        last = format!("{ip}:{port}: {e}");
                        ok = false;
                    }
                }
            }
        }
        if ok {
            return Ok((port, listeners));
        }
    }
    Err(last)
}

/// Is this the demo's pretend install?
pub fn is_sim_dir(p: &Path) -> bool {
    p.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("ae-booster-sim-"))
        && p.parent() == Some(std::env::temp_dir().as_path())
}

/// Deletes the folders of earlier demos that didn't get to clean up (killed, crashed).
fn cleanup_stale() {
    let me = format!("ae-booster-sim-{}-", std::process::id());
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("ae-booster-sim-") && !name.starts_with(&me) {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// A small deterministic random number generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, (lo, hi): (u64, u64)) -> u64 {
        lo + self.next() % (hi.saturating_sub(lo) + 1)
    }
}

fn md5_of(text: &str) -> String {
    let h = crate::engine::manifest::hash64(text);
    let g = crate::engine::manifest::hash64(&format!("{text}#"));
    format!("{h:016x}{g:016x}")
}

fn phase1_key(i: usize) -> String {
    match i % 10 {
        0 => format!("files/spine/characterSpine/{:09}.atlas", 104_000_000 + i),
        _ => format!("files/i18n/lua_translation/area_{:09}_event_{i:05}.tenc", 510_000_000 + i / 7),
    }
}

/// Writes the pretend install (manifests) and returns each phase's entries.
fn make_install(dir: &Path, state: &State) -> Result<Vec<Vec<Entry>>, String> {
    let cfg = &state.cfg;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut phases: Vec<Vec<Entry>> = Vec::new();
    let mut phase1 = Vec::new();
    for i in 0..cfg.phase1_files + cfg.phase1_unchanged {
        let key = phase1_key(i);
        let size = if key.ends_with(".atlas") {
            rng.range((8_000, 40_000))
        } else {
            rng.range((2_400, 4_600))
        };
        phase1.push(Entry {
            path: format!("{VERSION}/contents/{key}"),
            md5: md5_of(&format!("{key}@{VERSION}")),
            key,
            size,
            changed: i < cfg.phase1_files,
        });
    }
    phases.push(phase1);
    for p in 0..cfg.later_phases.min(15) {
        let mut v = Vec::new();
        for i in 0..cfg.later_files + 2 {
            let key = format!("files/movie_pc/phase{:02}_{i:03}.usm", p + 2);
            v.push(Entry {
                path: format!("{VERSION}/contents/{key}"),
                md5: md5_of(&format!("{key}@{VERSION}")),
                key,
                size: rng.range(cfg.later_size),
                changed: i < cfg.later_files,
            });
        }
        phases.push(v);
    }

    // The Steam list: the unchanged entries with the same md5, the changed ones with another,
    // plus files no phase lists.
    let mut bundled = String::from("{\n  \"assets\": {\n");
    let mut first = true;
    let mut add = |key: &str, md5: &str, size: u64| {
        if !first {
            bundled.push_str(",\n");
        }
        first = false;
        bundled.push_str(&format!(
            "    \"{key}\": {{\"md5\": \"{md5}\", \"path\": \"files/{key}\", \"size\": {size}}}"
        ));
    };
    for e in phases.iter().flatten() {
        let md5 = if e.changed {
            md5_of(&format!("{}@steam", e.key))
        } else {
            e.md5.clone()
        };
        add(&e.key, &md5, e.size);
    }
    for i in 0..3000 {
        let key = format!("files/ui/common/steam_only_{i:05}.png");
        add(&key, &md5_of(&key), 20_000);
    }
    bundled.push_str("\n  },\n  \"engineVersion\": \"Cocos2d-x v3.13\"\n}\n");

    let package = format!("http://{HOST}:{}/us", state.port);
    for variant in ["windows", "windows-us"] {
        let vdir = dir.join("manifests").join("bundled").join(variant);
        std::fs::create_dir_all(&vdir).map_err(|e| e.to_string())?;
        std::fs::write(vdir.join("bundled.manifest"), &bundled).map_err(|e| e.to_string())?;
        for (i, entries) in phases.iter().enumerate() {
            let n = i + 1;
            let size: u64 = entries.iter().map(|e| e.size).sum();
            let text = format!(
                "{{\"assets\": {{}}, \"packageUrl\": \"{package}\", \"remoteManifestUrl\": \"{package}/{VERSION}/project.manifest.{n}\", \"remoteVersionUrl\": \"http://api.{HOST}:{}/{VERSION}/version.manifest.{n}\", \"size\": {size}, \"version\": \"{VERSION} phased\"}}",
                state.port
            );
            std::fs::write(vdir.join(format!("phase.manifest.{n}")), text)
                .map_err(|e| e.to_string())?;
        }
    }
    let _ = std::fs::write(dir.join("AnotherEden.exe"), b"pretend");

    let mut sizes = state.sizes.write().unwrap();
    for e in phases.iter().flatten() {
        sizes.insert(format!("/us/{}", e.path), e.size);
    }
    Ok(phases)
}

/// The remote manifest of a phase, with `downloadState` 2 on what is done.
fn remote_manifest(state: &State, phase: usize, entries: &[Entry], done: &[AtomicBool]) -> String {
    let package = format!("http://{HOST}:{}/us", state.port);
    let mut s = String::with_capacity(entries.len() * 200);
    s.push_str("{\n  \"assets\": {\n");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        s.push_str(&format!(
            "    \"{}\": {{\"md5\": \"{}\", \"path\": \"{}\", \"size\": {}",
            e.key, e.md5, e.path, e.size
        ));
        if done[i].load(Ordering::Relaxed) {
            s.push_str(", \"downloadState\": 2");
        }
        s.push('}');
    }
    s.push_str(&format!(
        "\n  }},\n  \"packageUrl\": \"{package}\",\n  \"remoteManifestUrl\": \"{package}/{VERSION}/project.manifest.{phase}\",\n  \"remoteVersionUrl\": \"http://api.{HOST}:{}/{VERSION}/version.manifest.{phase}\",\n  \"version\": \"{VERSION} phased\"\n}}\n",
        state.port
    ));
    s
}

/// The pretend game: downloads the phases one after another.
fn game(state: Arc<State>, dir: PathBuf, phases: Vec<Vec<Entry>>) {
    std::thread::sleep(Duration::from_millis(state.cfg.start_delay_ms));
    state.game_running.store(true, Ordering::Relaxed);
    let phases: Vec<Arc<Vec<Entry>>> = phases.into_iter().map(Arc::new).collect();
    for (i, entries) in phases.iter().enumerate() {
        if state.quit.load(Ordering::Relaxed) {
            return;
        }
        let n = i + 1;
        let contents = dir.join("contents").join(n.to_string());
        if std::fs::create_dir_all(&contents).is_err() {
            return;
        }
        let _ = std::fs::write(contents.join("version.manifest"), "{}");
        // Like the game, only what it downloads gets `downloadState` 2 (not the entries that
        // came with the install).
        let done: Arc<Vec<AtomicBool>> =
            Arc::new(entries.iter().map(|_| AtomicBool::new(false)).collect());
        let temp = contents.join("project.manifest.temp");
        let _ = std::fs::write(&temp, remote_manifest(&state, n, entries, &done));

        // The order the game downloads in isn't the manifest's.
        let mut order: Vec<usize> = (0..entries.len()).filter(|k| entries[*k].changed).collect();
        let mut rng = Rng(0xC0FFEE ^ n as u64);
        for k in (1..order.len()).rev() {
            let j = (rng.next() % (k as u64 + 1)) as usize;
            order.swap(k, j);
        }
        let order = Arc::new(order);
        let next = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for w in 0..6 {
            let (state, entries, done, order, next, contents) = (
                state.clone(),
                entries.clone(),
                done.clone(),
                order.clone(),
                next.clone(),
                contents.clone(),
            );
            workers.push(std::thread::spawn(move || {
                download(w, &state, &entries, &done, &order, &next, &contents)
            }));
        }
        // Rewrite the manifest now and then, as the game does.
        let phase_start = Instant::now();
        let min = Duration::from_millis(state.cfg.phase_min_ms);
        loop {
            let finished = workers.iter().all(|w| w.is_finished());
            if state.quit.load(Ordering::Relaxed) {
                return;
            }
            let _ = std::fs::write(&temp, remote_manifest(&state, n, entries, &done));
            if finished && phase_start.elapsed() >= min {
                break;
            }
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(250));
                if workers.iter().all(|w| w.is_finished()) {
                    break;
                }
            }
        }
        let _ = std::fs::rename(&temp, contents.join("project.manifest"));
        state.phases_done.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(500));
    }
}

struct Conn {
    id: u64,
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    used: u32,
}

/// One of the game's six download slots.
fn download(
    worker: usize,
    state: &State,
    entries: &[Entry],
    done: &[AtomicBool],
    order: &[usize],
    next: &AtomicUsize,
    contents: &Path,
) {
    let mut conn: Option<Conn> = None;
    let close = |c: Option<Conn>| {
        if let Some(c) = c {
            state.conns.lock().unwrap().remove(&c.id);
        }
    };
    loop {
        if state.quit.load(Ordering::Relaxed) {
            close(conn.take());
            return;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(&k) = order.get(i) else {
            break;
        };
        let e = &entries[k];
        let mut tries = 0;
        loop {
            if state.quit.load(Ordering::Relaxed) {
                close(conn.take());
                return;
            }
            // A new connection every six files, to where DNS points now.
            if conn.as_ref().is_none_or(|c| c.used >= 6) {
                close(conn.take());
                let g = state.dns_group.load(Ordering::Relaxed);
                let ip = state.groups[g][worker % 2];
                let addr = SocketAddr::new(ip, state.port);
                if let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                    if let Ok(r) = stream.try_clone() {
                        let id = state.next_conn.fetch_add(1, Ordering::Relaxed);
                        state.conns.lock().unwrap().insert(id, addr);
                        conn = Some(Conn {
                            id,
                            stream,
                            reader: BufReader::new(r),
                            used: 0,
                        });
                    }
                }
            }
            let result = match conn.as_mut() {
                Some(c) => fetch(c, &format!("/us/{}", e.path)),
                None => Err(std::io::Error::other("no connection")),
            };
            match result {
                Ok(body) => {
                    // (Nothing more goes into the folder: it may be gone by now.)
                    if state.quit.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(c) = conn.as_mut() {
                        c.used += 1;
                    }
                    let path = contents.join(e.key.replace('/', "\\"));
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
                    if std::fs::write(&tmp, &body).is_ok() {
                        let _ = std::fs::rename(&tmp, &path);
                    }
                    done[k].store(true, Ordering::Relaxed);
                    state.game_files.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                Err(_) => {
                    close(conn.take());
                    tries += 1;
                    if tries > 20 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(state.cfg.game_ms));
    }
    close(conn.take());
}

/// A file the way the game asks for it: its HEAD, then its GET.
fn fetch(c: &mut Conn, path: &str) -> std::io::Result<Vec<u8>> {
    ask(c, "HEAD", path)?;
    ask(c, "GET", path)
}

/// A keep-alive HTTP/1.1 request; returns the body.
fn ask(c: &mut Conn, method: &str, path: &str) -> std::io::Result<Vec<u8>> {
    write!(
        c.stream,
        "{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: PretendGame/1.0\r\nAccept: */*\r\n\r\n"
    )?;
    let mut line = String::new();
    if c.reader.read_line(&mut line)? == 0 {
        return Err(std::io::Error::other("closed"));
    }
    let code: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if c.reader.read_line(&mut h)? == 0 {
            return Err(std::io::Error::other("closed"));
        }
        if h == "\r\n" || h == "\n" {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    // (A HEAD tells the size of the body it doesn't send.)
    let mut body = vec![0u8; if method == "HEAD" { 0 } else { len }];
    c.reader.read_exact(&mut body)?;
    if code != 200 {
        return Err(std::io::Error::other(format!("HTTP {code}")));
    }
    Ok(body)
}

fn accept(listener: TcpListener, group: usize, state: Arc<State>) {
    for stream in listener.incoming() {
        if state.quit.load(Ordering::Relaxed) {
            return;
        }
        let Ok(stream) = stream else {
            continue;
        };
        let s = state.clone();
        std::thread::spawn(move || {
            let _ = serve(stream, group, &s);
        });
    }
}

/// One connection to the pretend CDN.
fn serve(stream: TcpStream, group: usize, state: &State) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    let mut rng = Rng(0x1234_5678 ^ state.next_conn.fetch_add(1, Ordering::Relaxed) * 7919);
    let zeros = vec![0u8; 64 * 1024];
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || state.quit.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut words = line.split_whitespace();
        let head = words.next() == Some("HEAD");
        let path = words.next().unwrap_or("/").to_string();
        let mut from_booster = false;
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 {
                return Ok(());
            }
            if h == "\r\n" || h == "\n" {
                break;
            }
            if h.to_ascii_lowercase().starts_with("user-agent:") && h.contains("AE-Booster") {
                from_booster = true;
            }
        }
        #[cfg(test)]
        state.requests.lock().unwrap().push(Request {
            at: Instant::now(),
            group,
            head,
            path: path.clone(),
            from_booster,
        });
        let _ = from_booster;
        if state.forbidden.lock().unwrap().contains(&path) {
            out.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")?;
            continue;
        }
        let size = state.sizes.read().unwrap().get(&path).copied();
        let Some(size) = size else {
            out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")?;
            continue;
        };
        // A miss waits for the "origin"; a hit is quick.
        let cached = !state.caches[group].lock().unwrap().insert((head, path));
        let ms = rng.range(if cached {
            state.cfg.warm_ms
        } else {
            state.cfg.cold_ms
        });
        std::thread::sleep(Duration::from_millis(ms));
        out.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\n\r\n"
            )
            .as_bytes(),
        )?;
        let mut left = if head { 0 } else { size as usize };
        while left > 0 {
            let n = left.min(zeros.len());
            out.write_all(&zeros[..n])?;
            left -= n;
        }
        out.flush()?;
    }
}
