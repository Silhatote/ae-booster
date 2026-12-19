//! The engine: a thread that watches the game folder and the game's connections, works out what
//! the game is about to download, keeps the warmer fed and publishes a [`Snapshot`] for the
//! window.
//!
//! What it does each round:
//!
//! 1. finds the game's process and folder (the running game's folder, a folder chosen by hand,
//!    or the Steam libraries);
//! 2. reads which phases are done (`project.manifest`) or downloading (`project.manifest.temp`);
//! 3. for a phase downloading, diffs its remote manifest against the Steam install's list
//!    (only the entries whose md5 differs are downloaded) and checks which of those files are
//!    on disk already: the real progress;
//! 4. hands the files still to come, in order, to the warmer, together with the CDN servers
//!    the game is connected to (from the TCP table) and the ones DNS points to now.

pub mod game;
pub mod log;
pub mod manifest;
pub mod mute;
pub mod net;
pub mod plan;
pub mod sys;
pub mod warmer;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use game::{GameDir, PhaseState};
use manifest::Md5;
use mute::Mute;
use plan::{PhasePlan, Progress};
use warmer::{Event, Mode, Source, StopReason, Target, Warmer, WarmerView};

use crate::{play, relay, test_mode};

/// What the window wants.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Warm the CDN (off: only show the real progress).
    pub boost: bool,
    /// Requests at once.
    pub concurrency: usize,
    /// Files bigger than this aren't warmed (0: no limit). Big files are limited by bandwidth,
    /// not by the CDN's first-byte delay.
    pub max_size: u64,
    /// Connect to the servers the game uses (off: the system's DNS, for comparison).
    pub pin: bool,
    /// Also warm the group DNS points to now (where the game's next connections may go).
    pub warm_next: bool,
    /// HTTP/1.1 only (default: HTTP/2 when the CDN offers it).
    pub http1: bool,
    /// The game folder, chosen by hand.
    pub game_dir: Option<PathBuf>,
    /// Mute the game while another window is in front.
    pub mute: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            boost: true,
            concurrency: 32,
            max_size: 2 << 20,
            pin: true,
            warm_next: true,
            http1: false,
            game_dir: None,
            mute: false,
        }
    }
}

/// Where the engine looks. [`Env::system`] is the real computer; the simulator and the tests
/// replace it.
pub struct Env {
    pub find_game: Box<dyn FnMut() -> Option<sys::ProcessInfo> + Send>,
    pub endpoints: Box<dyn FnMut(u32) -> Vec<SocketAddr> + Send>,
    pub resolve: Box<dyn FnMut(&str, u16) -> Vec<IpAddr> + Send>,
    pub find_installed: Box<dyn FnMut() -> Option<PathBuf> + Send>,
    /// The connection booster's numbers, while the game runs through it.
    pub connection: Box<dyn FnMut() -> Option<relay::Status> + Send>,
    /// Where to note what was muted (`None`: the pretend game makes no sound).
    pub muted_file: Option<PathBuf>,
}

impl Env {
    pub fn system() -> Self {
        let testing = test_mode::folder().is_some();
        Self {
            find_game: Box::new(move || (!testing).then(|| sys::find_process(game::EXE)).flatten()),
            endpoints: Box::new(sys::tcp_endpoints),
            resolve: Box::new(resolve),
            find_installed: Box::new(game::find_installed),
            connection: Box::new(|| relay::read_status(&play::status_file())),
            muted_file: Some(play::muted_file()),
        }
    }
}

/// The system's DNS (the same answers the game gets, from the same cache).
pub fn resolve(host: &str, port: u16) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    if let Ok(addrs) = (host, port).to_socket_addrs() {
        for a in addrs {
            if !out.contains(&a.ip()) {
                out.push(a.ip());
            }
        }
    }
    out
}

/// The server group of an IP: its /24 (IPv4) or /64 (IPv6). The two IPs of an Akamai answer
/// sit in the same /24 and share a cache.
pub fn group_of(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            format!("{}.{}.{}", o[0], o[1], o[2])
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            format!("{:x}:{:x}:{:x}:{:x}", s[0], s[1], s[2], s[3])
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LogKind {
    Started,
    GameFolder(PathBuf),
    NoGameFolder,
    GameOpened(u32),
    GameClosed,
    SteamList { files: usize },
    PhasePlan {
        phase: u32,
        files: usize,
        bytes: u64,
        from_steam: usize,
        update: bool,
    },
    PhaseDone(u32),
    AllDone,
    Error(String),
    Server(Event),
    BoostOn,
    BoostOff,
    Resumed,
    /// The game opened (or closed) through the connection booster.
    Connection(bool),
}

impl LogKind {
    /// The line for the log file (always English).
    pub fn english(&self) -> String {
        match self {
            LogKind::Started => format!("AE Booster {} started", env!("CARGO_PKG_VERSION")),
            LogKind::GameFolder(p) => format!("Game folder: {}", p.display()),
            LogKind::NoGameFolder => "Game folder not found".into(),
            LogKind::GameOpened(pid) => format!("Game running (PID {pid})"),
            LogKind::GameClosed => "Game closed".into(),
            LogKind::SteamList { files } => format!("Steam install list: {files} files"),
            LogKind::PhasePlan {
                phase,
                files,
                bytes,
                from_steam,
                update,
            } => format!(
                "Phase {phase}: the game downloads {files} files ({:.1} MB); {from_steam} come with the {}",
                *bytes as f64 / 1048576.0,
                if *update { "previous version" } else { "Steam install" }
            ),
            LogKind::PhaseDone(n) => format!("Phase {n} done"),
            LogKind::AllDone => "All phases downloaded".into(),
            LogKind::Error(e) => format!("Error: {e}"),
            LogKind::Server(e) => match e {
                Event::Found { key, ip, source } => format!(
                    "CDN group {key} ({}) via {}",
                    ip.map_or("system DNS".to_string(), |i| i.to_string()),
                    match source {
                        Source::Game => "the game's connections",
                        Source::Dns => "DNS",
                        Source::System => "system DNS",
                    }
                ),
                Event::Invalid { key, ip, error } => format!(
                    "Not usable: {key} ({}): {error}",
                    ip.map_or(String::new(), |i| i.to_string())
                ),
                Event::AlreadyWarm { key } => format!("Group {key}: cache already warm, pausing"),
                Event::Warming { key } => format!("Group {key}: cache cold, warming"),
                Event::CaughtUp { key } => format!("Group {key}: everything queued is warm"),
                Event::Backoff { key, secs } => format!("Group {key}: errors, waiting {secs} s"),
                Event::Stopped(r) => format!(
                    "Stopped: {}",
                    match r {
                        StopReason::Forbidden => "the CDN answered 403 (forbidden)",
                        StopReason::TooManyRequests => "the CDN answered 429 (too many requests)",
                        StopReason::Errors => "more than 1% of the answers were errors",
                    }
                ),
            },
            LogKind::BoostOn => "Boost on".into(),
            LogKind::BoostOff => "Boost off".into(),
            LogKind::Resumed => "Trying again".into(),
            LogKind::Connection(true) => "Connection booster running".into(),
            LogKind::Connection(false) => "Connection booster ended".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub clock: String,
    pub kind: LogKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GameState {
    /// No game folder.
    #[default]
    NotFound,
    /// The folder is known; the game isn't running.
    Installed,
    Running,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoostState {
    /// Turned off by the user.
    #[default]
    Off,
    /// On, but nothing is downloading.
    Standby,
    /// Downloading; looking for the CDN servers.
    Searching,
    /// Sampling the cache.
    Checking,
    Warming,
    /// The CDN already has the files: the game itself is the limit.
    AlreadyWarm,
    /// Everything still to come is warm.
    CaughtUp,
    Stopped(StopReason),
    /// Everything downloaded.
    Done,
}

#[derive(Clone, Debug)]
pub struct PhaseView {
    pub n: u32,
    pub state: PhaseState,
    /// The download is known (the phase is downloading, or was while the booster watched).
    pub known: bool,
    pub files: usize,
    pub files_done: usize,
    pub bytes: u64,
    pub bytes_done: u64,
    /// Entries of the remote manifest (most of them come with the Steam install).
    pub remote_files: usize,
    /// A game update (diffed against the phase's previous manifest, not the Steam list).
    pub update: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub game: GameState,
    pub dir: Option<PathBuf>,
    pub region: Option<String>,
    pub phases: Vec<PhaseView>,
    /// The phase downloading (the lowest, if more than one).
    pub active: Option<u32>,
    pub all_done: bool,
    /// The game's speed, measured on disk (files and bytes per second).
    pub files_rate: f32,
    pub bytes_rate: f32,
    pub eta_secs: Option<f32>,
    /// Files per second, one sample every 2 s (oldest first).
    pub history: Vec<f32>,
    /// History samples taken while the boost was warming.
    pub history_boosted: Vec<bool>,
    pub cdn_host: Option<String>,
    /// The game's connections to the CDN: (IP, how many).
    pub game_servers: Vec<(IpAddr, u32)>,
    pub boost: BoostState,
    pub warmer: WarmerView,
    /// The connection booster, while the game runs through it.
    pub connection: Option<relay::Status>,
    /// Newest first.
    pub log: Vec<LogEntry>,
    pub log_path: Option<PathBuf>,
}

impl Snapshot {
    /// Does it tell what there is? (Until the engine's first look it is empty.)
    pub fn looked(&self) -> bool {
        self.log_path.is_some()
    }
}

struct Shared {
    config: Config,
    snapshot: Arc<Snapshot>,
    quit: bool,
    resume: bool,
}

pub struct Engine {
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(config: Config, env: Env, log_file: Option<PathBuf>) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            config,
            snapshot: Arc::new(Snapshot::default()),
            quit: false,
            resume: false,
        }));
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || Worker::new(env, s, log_file).run())
            .ok();
        Self { shared, thread }
    }

    pub fn set_config(&self, config: Config) {
        if let Ok(mut s) = self.shared.lock() {
            s.config = config;
        }
    }

    /// Clears a stop (403/429/errors): the user asks to try again.
    pub fn resume(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.resume = true;
        }
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.shared
            .lock()
            .map(|s| s.snapshot.clone())
            .unwrap_or_default()
    }

    pub fn shutdown(&mut self) {
        if let Ok(mut s) = self.shared.lock() {
            s.quit = true;
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

const TICK: Duration = Duration::from_millis(250);
const SCAN_EVERY: Duration = Duration::from_secs(2);
const TARGETS_EVERY: Duration = Duration::from_secs(5);
const PLAN_EVERY: Duration = Duration::from_secs(30);
const CONNECTION_EVERY: Duration = Duration::from_secs(1);
/// A group the game used keeps priority this long after its last connection.
const GAME_GROUP_STICKY: Duration = Duration::from_secs(30);
const HISTORY: usize = 180;

struct Worker {
    env: Env,
    shared: Arc<Mutex<Shared>>,
    warmer: Option<Warmer>,
    warmer_http1: bool,
    log: VecDeque<LogEntry>,
    file_log: log::FileLog,
    error: Option<String>,

    pid: Option<u32>,
    next_process_look: Instant,
    exe_dir: Option<PathBuf>,
    installed: Option<PathBuf>,
    next_install_look: Instant,
    dir: Option<GameDir>,

    phase_count: u32,
    states: Vec<PhaseState>,
    bundled: Option<(String, Arc<HashMap<String, Md5>>)>,
    plans: HashMap<u32, Arc<PhasePlan>>,
    plan_stamp: HashMap<u32, (Option<(Option<SystemTime>, u64)>, Instant)>,
    progress: HashMap<u32, Progress>,
    /// Phases finished while watched: (files, bytes, remote entries).
    finished: HashMap<u32, (usize, u64, usize)>,
    all_done_logged: bool,

    prev_done: HashMap<u32, (usize, u64)>,
    /// Files and bytes the game downloaded since the booster started.
    cum: (u64, u64),
    samples: VecDeque<(Instant, u64, u64)>,
    history: VecDeque<(f32, bool)>,

    cdn: Option<net::Origin>,
    api_hosts: Vec<String>,
    api_ips: HashSet<IpAddr>,
    next_api_resolve: Instant,
    next_targets: Instant,
    game_groups: HashMap<String, (IpAddr, u32, Instant)>,
    game_servers: Vec<(IpAddr, u32)>,
    last_boost: Option<bool>,

    mute: Option<Mute>,
    connection: Option<relay::Status>,
    next_connection: Instant,
}

impl Worker {
    fn new(env: Env, shared: Arc<Mutex<Shared>>, log_file: Option<PathBuf>) -> Self {
        let now = Instant::now();
        let mut w = Self {
            env,
            shared,
            warmer: None,
            warmer_http1: false,
            log: VecDeque::new(),
            file_log: log::FileLog::open(log_file),
            error: None,
            pid: None,
            next_process_look: now,
            exe_dir: None,
            installed: None,
            next_install_look: now,
            dir: None,
            phase_count: 0,
            states: Vec::new(),
            bundled: None,
            plans: HashMap::new(),
            plan_stamp: HashMap::new(),
            progress: HashMap::new(),
            finished: HashMap::new(),
            all_done_logged: false,
            prev_done: HashMap::new(),
            cum: (0, 0),
            samples: VecDeque::new(),
            history: VecDeque::new(),
            cdn: None,
            api_hosts: Vec::new(),
            api_ips: HashSet::new(),
            next_api_resolve: now,
            next_targets: now,
            game_groups: HashMap::new(),
            game_servers: Vec::new(),
            last_boost: None,
            mute: None,
            connection: None,
            next_connection: now,
        };
        w.push(LogKind::Started);
        w
    }

    fn push(&mut self, kind: LogKind) {
        self.file_log.line(&kind.english());
        self.log.push_front(LogEntry {
            clock: sys::clock(),
            kind,
        });
        self.log.truncate(300);
    }

    fn run(mut self) {
        let mut next_scan = Instant::now();
        loop {
            let (config, quit, resume) = match self.shared.lock() {
                Ok(mut s) => (s.config.clone(), s.quit, std::mem::take(&mut s.resume)),
                Err(_) => return,
            };
            if quit {
                break;
            }
            let now = Instant::now();
            self.ensure_warmer(&config);
            if resume {
                if let Some(w) = &self.warmer {
                    w.with(|c| c.resume());
                }
                self.push(LogKind::Resumed);
            }
            if self.last_boost != Some(config.boost) {
                if self.last_boost.is_some() {
                    self.push(if config.boost {
                        LogKind::BoostOn
                    } else {
                        LogKind::BoostOff
                    });
                }
                self.last_boost = Some(config.boost);
            }
            self.watch_game(&config, now);
            self.watch_connection(&config, now);
            if now >= next_scan {
                next_scan = now + SCAN_EVERY;
                self.scan(&config, now);
            }
            self.update_targets(&config, now);
            self.drive_warmer(&config);
            self.publish(&config, now);
            std::thread::sleep(TICK);
        }
        if let Some(mut w) = self.warmer.take() {
            w.shutdown();
        }
    }

    fn ensure_warmer(&mut self, config: &Config) {
        if self.warmer.is_some() && self.warmer_http1 == config.http1 {
            return;
        }
        if let Some(mut w) = self.warmer.take() {
            w.shutdown();
        }
        match Warmer::start() {
            Ok(w) => self.warmer = Some(w),
            Err(e) => self.push(LogKind::Error(format!("network runtime: {e}"))),
        }
        self.warmer_http1 = config.http1;
        // New clients for every group.
        self.next_targets = Instant::now();
    }

    fn watch_game(&mut self, config: &Config, now: Instant) {
        if now >= self.next_process_look {
            self.next_process_look = now + Duration::from_secs(1);
            let found = (self.env.find_game)();
            let pid = found.as_ref().map(|p| p.pid);
            if pid != self.pid {
                match pid {
                    Some(p) => self.push(LogKind::GameOpened(p)),
                    None => self.push(LogKind::GameClosed),
                }
                self.pid = pid;
                self.game_groups.clear();
            }
            self.exe_dir = found
                .and_then(|p| p.exe)
                .and_then(|e| e.parent().map(|p| p.to_path_buf()));
        }
        // The folder: chosen by hand, the running game's, or found in Steam's libraries.
        let mut root = config
            .game_dir
            .clone()
            .filter(|d| game::is_game_dir(d));
        if root.is_none() {
            root = self.exe_dir.clone().filter(|d| game::is_game_dir(d));
        }
        if root.is_none() {
            if self.installed.is_none() && now >= self.next_install_look {
                self.next_install_look = now + Duration::from_secs(15);
                self.installed = (self.env.find_installed)();
            }
            root = self.installed.clone();
        }
        let dir = root.and_then(|r| GameDir::open(&r));
        if dir != self.dir {
            match &dir {
                Some(d) => self.push(LogKind::GameFolder(d.root.clone())),
                None => self.push(LogKind::NoGameFolder),
            }
            self.dir = dir;
            self.states.clear();
            self.bundled = None;
            self.plans.clear();
            self.plan_stamp.clear();
            self.progress.clear();
            self.prev_done.clear();
            self.finished.clear();
            self.all_done_logged = false;
        }
    }

    /// The connection booster's numbers, and the mute in the background. (When the game runs
    /// through the booster, the mute is done there.)
    fn watch_connection(&mut self, config: &Config, now: Instant) {
        if now >= self.next_connection {
            self.next_connection = now + CONNECTION_EVERY;
            let status = (self.env.connection)();
            if status.is_some() != self.connection.is_some() {
                self.push(LogKind::Connection(status.is_some()));
            }
            self.connection = status;
        }
        if self.connection.is_some() {
            self.mute = None;
        } else if let Some(file) = &self.env.muted_file {
            self.mute
                .get_or_insert_with(|| Mute::start(file.clone()))
                .set(config.mute, self.pid);
        }
    }

    fn active_phases(&self) -> Vec<u32> {
        self.states
            .iter()
            .enumerate()
            .filter(|(_, s)| **s == PhaseState::Active)
            .map(|(i, _)| i as u32 + 1)
            .collect()
    }

    fn scan(&mut self, config: &Config, now: Instant) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        self.phase_count = dir.phase_count();
        let states: Vec<PhaseState> = (1..=self.phase_count).map(|n| dir.phase_state(n)).collect();
        for (i, s) in states.iter().enumerate() {
            let n = i as u32 + 1;
            if *s != PhaseState::Active && self.states.get(i) == Some(&PhaseState::Active) {
                // Count what finished since the last scan, and keep the totals for the view.
                if let Some(plan) = self.plans.remove(&n) {
                    if *s == PhaseState::Done {
                        let (pf, pb) = self.prev_done.get(&n).copied().unwrap_or((0, 0));
                        self.cum.0 += plan.assets.len().saturating_sub(pf) as u64;
                        self.cum.1 += plan.total_bytes.saturating_sub(pb);
                        self.finished
                            .insert(n, (plan.assets.len(), plan.total_bytes, plan.remote_total));
                    }
                }
                self.progress.remove(&n);
                self.prev_done.remove(&n);
                self.plan_stamp.remove(&n);
                if *s == PhaseState::Done {
                    self.push(LogKind::PhaseDone(n));
                }
            }
        }
        self.states = states;

        let active = self.active_phases();
        for &n in &active {
            let meta = std::fs::metadata(dir.temp_manifest(n)).ok();
            let stamp = meta.as_ref().map(|m| (m.modified().ok(), m.len()));
            let rebuild = match self.plan_stamp.get(&n) {
                None => true,
                Some((s, built)) => *s != stamp && now.duration_since(*built) >= PLAN_EVERY,
            };
            if rebuild {
                self.plan_stamp.insert(n, (stamp, now));
                self.build_plan(&dir, n, meta);
            }
        }

        for &n in &active {
            let Some(plan) = self.plans.get(&n).cloned() else {
                continue;
            };
            let p = plan::scan(&dir.contents(n), &plan);
            let (pf, pb) = self.prev_done.get(&n).copied().unwrap_or((p.files, p.bytes));
            self.cum.0 += p.files.saturating_sub(pf) as u64;
            self.cum.1 += p.bytes.saturating_sub(pb);
            self.prev_done.insert(n, (p.files, p.bytes));
            self.progress.insert(n, p);
        }

        self.samples.push_back((now, self.cum.0, self.cum.1));
        while self
            .samples
            .front()
            .is_some_and(|s| now.duration_since(s.0) > Duration::from_secs(20))
        {
            self.samples.pop_front();
        }
        if !active.is_empty() {
            let rate = self.rate(Duration::from_secs(10)).0;
            let boosted = self
                .warmer
                .as_ref()
                .map(|w| w.with(|c| c.enabled && c.stopped.is_none()))
                .unwrap_or(false);
            self.history.push_back((rate, boosted));
            if self.history.len() > HISTORY {
                self.history.pop_front();
            }
        }

        // The warmer's queue.
        if let Some(w) = &self.warmer {
            let mut jobs = Vec::new();
            for &n in &active {
                if let (Some(plan), Some(p)) = (self.plans.get(&n), self.progress.get(&n)) {
                    jobs.extend(plan::queue(plan, p, config.max_size));
                }
            }
            w.with(|c| c.set_jobs(jobs));
        }

        let all_done = self.phase_count > 0 && self.states.iter().all(|s| *s == PhaseState::Done);
        if all_done && !self.all_done_logged {
            self.all_done_logged = true;
            self.push(LogKind::AllDone);
        }
        if !all_done {
            self.all_done_logged = false;
        }
    }

    fn build_plan(&mut self, dir: &GameDir, n: u32, meta: Option<std::fs::Metadata>) {
        let remote = match manifest::load_manifest(&dir.temp_manifest(n)) {
            Ok(m) => m,
            Err(e) => {
                self.report_error(e);
                return;
            }
        };
        let Some(variant) = dir.variant_for(&remote.package_url) else {
            self.report_error(format!(
                "no bundled.manifest in {}",
                dir.root.join("manifests").join("bundled").display()
            ));
            return;
        };
        // The phase's previous manifest (a game update) or the Steam install's list.
        let previous = dir.done_manifest(n);
        let (base, update) = match previous
            .is_file()
            .then(|| manifest::load_manifest(&previous).ok())
            .flatten()
        {
            Some(m) => (Arc::new(m.md5s()), true),
            None => match self.bundled(dir, &variant) {
                Some(b) => (b, false),
                None => return,
            },
        };
        let started = meta.and_then(|m| m.created().ok());
        let plan = plan::build(&remote, &base, update, started);
        if !self.plans.contains_key(&n) {
            self.push(LogKind::PhasePlan {
                phase: n,
                files: plan.assets.len(),
                bytes: plan.total_bytes,
                from_steam: plan.remote_total - plan.assets.len(),
                update,
            });
        }
        let cdn = net::origin(&plan.package_url);
        let mut hosts = Vec::new();
        for url in [&remote.remote_version_url, &remote.remote_manifest_url] {
            if let Some(o) = net::origin(url) {
                if Some(&o.host) != cdn.as_ref().map(|c| &c.host) && !hosts.contains(&o.host) {
                    hosts.push(o.host);
                }
            }
        }
        self.api_hosts = hosts;
        self.cdn = cdn;
        self.plans.insert(n, Arc::new(plan));
        self.error = None;
    }

    fn report_error(&mut self, e: String) {
        if self.error.as_ref() != Some(&e) {
            self.error = Some(e.clone());
            self.push(LogKind::Error(e));
        }
    }

    fn bundled(&mut self, dir: &GameDir, variant: &str) -> Option<Arc<HashMap<String, Md5>>> {
        if let Some((v, b)) = &self.bundled {
            if v == variant {
                return Some(b.clone());
            }
        }
        match manifest::load_bundled(&dir.bundled_manifest(variant)) {
            Ok(b) => {
                self.push(LogKind::SteamList { files: b.len() });
                let b = Arc::new(b);
                self.bundled = Some((variant.to_string(), b.clone()));
                Some(b)
            }
            Err(e) => {
                self.report_error(e);
                None
            }
        }
    }

    /// Files and bytes per second the game downloaded over the last `window`.
    fn rate(&self, window: Duration) -> (f32, f32) {
        let Some(last) = self.samples.back() else {
            return (0.0, 0.0);
        };
        let Some(first) = self
            .samples
            .iter()
            .find(|s| last.0.duration_since(s.0) <= window)
        else {
            return (0.0, 0.0);
        };
        let dt = last.0.duration_since(first.0).as_secs_f32();
        if dt < 3.0 {
            return (0.0, 0.0);
        }
        (
            (last.1 - first.1) as f32 / dt,
            (last.2 - first.2) as f32 / dt,
        )
    }

    fn update_targets(&mut self, config: &Config, now: Instant) {
        // (Until a phase's manifest names the CDN there is nothing to look for; then at once.)
        let Some(cdn) = self.cdn.clone() else {
            return;
        };
        if now < self.next_targets {
            return;
        }
        self.next_targets = now + TARGETS_EVERY;
        // Other hosts the game talks to (its API): their IPs are never CDN targets.
        if now >= self.next_api_resolve {
            self.next_api_resolve = now + Duration::from_secs(60);
            for h in self.api_hosts.clone() {
                for ip in (self.env.resolve)(&h, cdn.port) {
                    self.api_ips.insert(ip);
                }
            }
        }
        // The game's connections to the CDN's port.
        let mut conns: HashMap<IpAddr, u32> = HashMap::new();
        if let Some(pid) = self.pid {
            for ep in (self.env.endpoints)(pid) {
                if ep.port() == cdn.port && !self.api_ips.contains(&ep.ip()) {
                    *conns.entry(ep.ip()).or_default() += 1;
                }
            }
        }
        let mut servers: Vec<(IpAddr, u32)> = conns.into_iter().collect();
        servers.sort_by_key(|(ip, n)| (std::cmp::Reverse(*n), *ip));
        for (ip, n) in &servers {
            let key = group_of(*ip);
            let e = self.game_groups.entry(key).or_insert((*ip, 0, now));
            if e.2 != now {
                e.1 = 0;
            }
            if e.1 == 0 {
                e.0 = *ip;
            }
            e.1 += n;
            e.2 = now;
        }
        self.game_groups
            .retain(|_, (_, _, seen)| now.duration_since(*seen) <= GAME_GROUP_STICKY);
        self.game_servers = servers;

        let mut targets: Vec<Target> = Vec::new();
        if !config.pin {
            targets.push(Target {
                key: "system".into(),
                ip: None,
                source: Source::System,
                game_conns: 0,
            });
        } else {
            for (key, (ip, n, seen)) in &self.game_groups {
                targets.push(Target {
                    key: key.clone(),
                    ip: Some(*ip),
                    source: Source::Game,
                    game_conns: if *seen == now { *n } else { 0 },
                });
            }
            if config.warm_next || targets.is_empty() {
                for ip in (self.env.resolve)(&cdn.host, cdn.port) {
                    let key = group_of(ip);
                    if !targets.iter().any(|t| t.key == key) {
                        targets.push(Target {
                            key,
                            ip: Some(ip),
                            source: Source::Dns,
                            game_conns: 0,
                        });
                    }
                }
            }
        }
        targets.sort_by(|a, b| a.key.cmp(&b.key));
        if let Some(w) = &self.warmer {
            let (host, port, http1) = (cdn.host.clone(), cdn.port, config.http1);
            w.with(|c| {
                c.set_targets(&targets, |t| net::client(&host, t.ip, port, http1).map(Some))
            });
        }
    }

    fn drive_warmer(&mut self, config: &Config) {
        let downloading = self.pid.is_some() && !self.active_phases().is_empty();
        let Some(w) = &self.warmer else {
            return;
        };
        let events = w.with(|c| {
            c.enabled = config.boost && downloading;
            c.concurrency = config.concurrency.clamp(1, 64);
            c.take_events()
        });
        for e in events {
            self.push(LogKind::Server(e));
        }
    }

    fn publish(&mut self, config: &Config, now: Instant) {
        let view = self
            .warmer
            .as_ref()
            .map(|w| w.with(|c| c.view(now)))
            .unwrap_or_default();
        let active = self.active_phases();
        let all_done = self.phase_count > 0 && self.states.iter().all(|s| *s == PhaseState::Done);
        let phases: Vec<PhaseView> = self
            .states
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let n = i as u32 + 1;
                let mut v = PhaseView {
                    n,
                    state: *s,
                    known: false,
                    files: 0,
                    files_done: 0,
                    bytes: 0,
                    bytes_done: 0,
                    remote_files: 0,
                    update: false,
                };
                if let (Some(plan), Some(p)) = (self.plans.get(&n), self.progress.get(&n)) {
                    v.known = true;
                    v.files = plan.assets.len();
                    v.files_done = p.files;
                    v.bytes = plan.total_bytes;
                    v.bytes_done = p.bytes;
                    v.remote_files = plan.remote_total;
                    v.update = plan.update;
                } else if let Some((f, b, r)) = self.finished.get(&n) {
                    v.known = true;
                    (v.files, v.files_done, v.bytes, v.bytes_done, v.remote_files) =
                        (*f, *f, *b, *b, *r);
                }
                v
            })
            .collect();
        let (files_rate, bytes_rate) = if active.is_empty() {
            (0.0, 0.0)
        } else {
            self.rate(Duration::from_secs(20))
        };
        let eta_secs = active.first().and_then(|n| {
            let plan = self.plans.get(n)?;
            let p = self.progress.get(n)?;
            let by_files = (files_rate > 0.05).then(|| p.remaining_files(plan) as f32 / files_rate);
            let by_bytes =
                (bytes_rate > 1.0).then(|| p.remaining_bytes(plan) as f32 / bytes_rate);
            match (by_files, by_bytes) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            }
        });
        let game = match (&self.dir, self.pid) {
            (None, _) => GameState::NotFound,
            (Some(_), None) => GameState::Installed,
            (Some(_), Some(_)) => GameState::Running,
        };
        let boost = if !config.boost {
            BoostState::Off
        } else if all_done {
            BoostState::Done
        } else if self.pid.is_none() || active.is_empty() {
            BoostState::Standby
        } else if let Some(r) = view.stopped {
            BoostState::Stopped(r)
        } else {
            // The state of the group serving the game (or the first one working).
            let mut groups: Vec<_> = view.groups.iter().filter(|g| g.active).collect();
            groups.sort_by_key(|g| (g.source, std::cmp::Reverse(g.game_conns)));
            let modes: Vec<Mode> = groups.iter().filter_map(|g| g.mode).collect();
            let main = modes
                .iter()
                .find(|m| !matches!(m, Mode::Invalid))
                .copied();
            match main {
                None => BoostState::Searching,
                Some(Mode::Probing) => BoostState::Searching,
                Some(Mode::Checking) => BoostState::Checking,
                Some(Mode::Warming) | Some(Mode::Backoff) => BoostState::Warming,
                Some(Mode::AlreadyWarm) => BoostState::AlreadyWarm,
                Some(Mode::CaughtUp) => {
                    if modes.iter().any(|m| matches!(m, Mode::Warming)) {
                        BoostState::Warming
                    } else {
                        BoostState::CaughtUp
                    }
                }
                Some(Mode::Invalid) => BoostState::Searching,
            }
        };
        let region = self
            .plans
            .values()
            .next()
            .and_then(|p| game::region_of(&p.package_url));
        let snapshot = Snapshot {
            game,
            dir: self.dir.as_ref().map(|d| d.root.clone()),
            region,
            phases,
            active: active.first().copied(),
            all_done,
            files_rate,
            bytes_rate,
            eta_secs,
            history: self.history.iter().map(|h| h.0).collect(),
            history_boosted: self.history.iter().map(|h| h.1).collect(),
            cdn_host: self.cdn.as_ref().map(|c| c.host.clone()),
            game_servers: self.game_servers.clone(),
            boost,
            warmer: view,
            connection: self.connection.clone(),
            log: self.log.iter().take(120).cloned().collect(),
            log_path: Some(self.file_log.path.clone()),
        };
        if let Ok(mut s) = self.shared.lock() {
            s.snapshot = Arc::new(snapshot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups() {
        // (Addresses set aside for examples, which belong to nobody.)
        assert_eq!(group_of("203.0.113.17".parse().unwrap()), "203.0.113");
        assert_eq!(
            group_of("203.0.113.8".parse().unwrap()),
            group_of("203.0.113.17".parse().unwrap())
        );
        assert_ne!(
            group_of("192.0.2.236".parse().unwrap()),
            group_of("198.51.100.33".parse().unwrap())
        );
        assert_eq!(group_of("2001:db8:3a00:21::173e:2e4b".parse().unwrap()), "2001:db8:3a00:21");
    }
}
