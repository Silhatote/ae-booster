//! The warmer: asks the CDN for the files the game is about to download, so they are already in
//! the CDN's cache when the game asks for them. The answers are thrown away.
//!
//! For each file the game's engine sends a HEAD (the size) and then the GET. The CDN caches the
//! two answers apart: measured on files whose GET was warm (35 ms), the HEAD still took 0.9 s,
//! which kept the game at 6 files per second. So the warmer sends both too, in that order. The
//! other way round is quicker (the CDN answers the HEAD from the cached file) but only helps on
//! the machine that answered: the game's HEAD was slow again on the group's other machines,
//! while a HEAD that went first was fast on all of them.
//!
//! Akamai serves this CDN from groups of servers. The two IPs of one DNS answer share a cache;
//! different groups mostly don't. So the warmer keeps one pass per group (identified by the
//! IP's /24), sends each file's two requests at most once per group, and serves the group the
//! game is connected to before the one DNS would send it to next.
//!
//! [`Core`] is the bookkeeping (which file goes to which group next, what the answers mean,
//! when to stop) and has no I/O, so it is tested directly; [`Warmer`] runs it on a small tokio
//! runtime.

use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::net::{self, Outcome};
use super::plan::Job;

/// An answer faster than this came from the CDN's cache (a miss takes about a second while the
/// CDN fetches the file from the origin).
pub const HIT_MS: f32 = 200.0;
/// Files sampled to tell whether a group's cache is already warm, the answers that makes (a HEAD
/// and a GET each), and how many at once.
const CHECK_FILES: usize = 20;
const CHECK_SAMPLES: u32 = 2 * CHECK_FILES as u32;
const CHECK_PARALLEL: usize = 8;
/// Already warm: at least this share of the samples were hits. Then it is left alone for a while
/// and sampled again, instead of spending the bandwidth.
const WARM_SHARE: f32 = 0.8;
const WARM_PAUSE: Duration = Duration::from_secs(60);
/// Stop when more than 1% of the last WINDOW answers were errors (judged from WINDOW_MIN on).
const WINDOW: usize = 500;
const WINDOW_MIN: usize = 200;
const MAX_BACKOFF_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// The game is connected to it.
    Game,
    /// Where DNS points now: the group the game may move to.
    Dns,
    /// Not pinned: whatever the system's DNS gives (the `--no-pin` comparison mode).
    System,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The group: the IP's /24 (or /64), shared by the two IPs of a DNS answer.
    pub key: String,
    /// The IP to connect to (`None`: the system's DNS).
    pub ip: Option<IpAddr>,
    pub source: Source,
    /// Connections the game has open to this group.
    pub game_conns: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The first request, alone: is it a server of this CDN at all?
    Probing,
    /// Sampling a few files: is its cache already warm?
    Checking,
    Warming,
    /// Its cache already had the files: left alone for a while.
    AlreadyWarm,
    /// Everything in the queue is warm here.
    CaughtUp,
    /// Errors: waiting before trying again.
    Backoff,
    /// Not usable (connection or certificate refused).
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// HTTP 403.
    Forbidden,
    /// HTTP 429.
    TooManyRequests,
    /// More than 1% errors.
    Errors,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Found { key: String, ip: Option<IpAddr>, source: Source },
    Invalid { key: String, ip: Option<IpAddr>, error: String },
    AlreadyWarm { key: String },
    Warming { key: String },
    CaughtUp { key: String },
    Backoff { key: String, secs: u64 },
    Stopped(StopReason),
}

/// A request to make.
pub struct Pick {
    pub key: String,
    pub job: Job,
    /// The file's HEAD; otherwise its GET.
    pub head: bool,
    pub client: Option<reqwest::Client>,
    pub probe: bool,
}

struct Group {
    target: Target,
    /// In the latest target list (groups that drop out are kept: the game comes back to them).
    active: bool,
    client: Option<reqwest::Client>,
    /// Files asked for here: never asked for again.
    asked: HashSet<u64>,
    /// Files whose HEAD came back: their GET is next.
    gets: VecDeque<Job>,
    in_flight: HashSet<u64>,
    cursor: usize,
    cursor_gen: u64,
    mode: Mode,
    until: Option<Instant>,
    validated: bool,
    probe_busy: bool,
    check_files: usize,
    check_hits: u32,
    check_total: u32,
    hits: u64,
    misses: u64,
    errors: u64,
    ttfb_ms_sum: f64,
    ttfb_n: u64,
    backoff_level: u32,
    /// Files sent since the last "caught up" (so it is reported once, not every queue update).
    sent_since_caught_up: u64,
}

impl Group {
    fn new(target: Target, client: Option<reqwest::Client>) -> Self {
        Self {
            target,
            active: true,
            client,
            asked: HashSet::new(),
            gets: VecDeque::new(),
            in_flight: HashSet::new(),
            cursor: 0,
            cursor_gen: u64::MAX,
            mode: Mode::Probing,
            until: None,
            validated: false,
            probe_busy: false,
            check_files: 0,
            check_hits: 0,
            check_total: 0,
            hits: 0,
            misses: 0,
            errors: 0,
            ttfb_ms_sum: 0.0,
            ttfb_n: 0,
            backoff_level: 0,
            sent_since_caught_up: 0,
        }
    }

    /// The next request, and whether it is a HEAD: the GET of a file whose HEAD came back, else
    /// the HEAD of the next file not asked for here yet.
    fn next(&mut self, jobs: &[Job], gen: u64) -> Option<(Job, bool)> {
        if let Some(j) = self.gets.pop_front() {
            return Some((j, false));
        }
        if self.cursor_gen != gen {
            self.cursor = 0;
            self.cursor_gen = gen;
        }
        // The check's files come from all over the queue: its start may be warm already (an
        // earlier run) and the rest not.
        if self.mode == Mode::Checking {
            let (before, from) =
                jobs.split_at(self.check_files % CHECK_FILES * jobs.len() / CHECK_FILES);
            let new = |j: &&Job| !self.asked.contains(&j.id) && !self.in_flight.contains(&j.id);
            let job = from.iter().chain(before).find(new).cloned();
            match &job {
                Some(_) => self.check_files += 1,
                None => self.cursor = jobs.len(),
            }
            return job.map(|j| (j, true));
        }
        while self.cursor < jobs.len() {
            let j = &jobs[self.cursor];
            self.cursor += 1;
            if !self.asked.contains(&j.id) && !self.in_flight.contains(&j.id) {
                return Some((j.clone(), true));
            }
        }
        None
    }

    fn exhausted(&self, jobs: &[Job], gen: u64) -> bool {
        self.gets.is_empty() && self.cursor_gen == gen && self.cursor >= jobs.len()
    }

    fn end_check(&mut self) {
        self.check_files = 0;
        self.check_hits = 0;
        self.check_total = 0;
    }

    /// Ends a backoff or an "already warm" pause.
    fn wake(&mut self, now: Instant) {
        if self.until.is_some_and(|u| u > now) {
            return;
        }
        match self.mode {
            Mode::Backoff => {
                self.mode = if self.validated {
                    Mode::Warming
                } else {
                    Mode::Probing
                };
                self.until = None;
            }
            Mode::AlreadyWarm => {
                self.mode = Mode::Checking;
                self.until = None;
            }
            _ => {}
        }
    }

    fn backoff(&mut self, now: Instant, events: &mut Vec<Event>) {
        self.end_check();
        self.backoff_level = (self.backoff_level + 1).min(6);
        let secs = (1u64 << self.backoff_level).min(MAX_BACKOFF_SECS);
        self.mode = Mode::Backoff;
        self.until = Some(now + Duration::from_secs(secs));
        events.push(Event::Backoff {
            key: self.target.key.clone(),
            secs,
        });
    }
}

#[derive(Clone, Debug, Default)]
pub struct GroupView {
    pub key: String,
    pub ip: Option<IpAddr>,
    pub source: Option<Source>,
    pub mode: Option<Mode>,
    pub active: bool,
    pub game_conns: u32,
    pub warmed: usize,
    /// Files of the queue not warmed here yet.
    pub pending: usize,
    pub hits: u64,
    pub misses: u64,
    pub errors: u64,
    pub ttfb_ms: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct WarmerView {
    pub enabled: bool,
    pub stopped: Option<StopReason>,
    pub queue: usize,
    pub in_flight: usize,
    pub requests: u64,
    /// Files warmed (HEAD and GET).
    pub ok: u64,
    pub errors: u64,
    pub bytes: u64,
    /// Answers per second over the last 10 s.
    pub rate: f32,
    /// Median time to the first byte of the recent answers.
    pub ttfb_ms: Option<f32>,
    pub groups: Vec<GroupView>,
}

/// The warmer's bookkeeping.
pub struct Core {
    pub enabled: bool,
    pub stopped: Option<StopReason>,
    pub concurrency: usize,
    jobs: Arc<Vec<Job>>,
    gen: u64,
    groups: Vec<Group>,
    /// The last answers: `true` = error.
    window: VecDeque<bool>,
    in_flight: usize,
    requests: u64,
    ok: u64,
    errors: u64,
    bytes: u64,
    finished: VecDeque<Instant>,
    recent_ttfb: VecDeque<f32>,
    events: Vec<Event>,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub fn new() -> Self {
        Self {
            enabled: false,
            stopped: None,
            concurrency: 32,
            jobs: Arc::new(Vec::new()),
            gen: 0,
            groups: Vec::new(),
            window: VecDeque::new(),
            in_flight: 0,
            requests: 0,
            ok: 0,
            errors: 0,
            bytes: 0,
            finished: VecDeque::new(),
            recent_ttfb: VecDeque::new(),
            events: Vec::new(),
        }
    }

    /// The files to warm, in order (replaces the previous list).
    pub fn set_jobs(&mut self, jobs: Vec<Job>) {
        // The game may have got a file between its HEAD and its GET (a pause, a stop).
        let wanted: HashSet<u64> = jobs.iter().map(|j| j.id).collect();
        for g in &mut self.groups {
            g.gets.retain(|j| wanted.contains(&j.id));
        }
        self.jobs = Arc::new(jobs);
        self.gen += 1;
    }

    /// The groups to serve now. `make_client` builds the HTTP client of a new group.
    pub fn set_targets(
        &mut self,
        targets: &[Target],
        make_client: impl Fn(&Target) -> Result<Option<reqwest::Client>, String>,
    ) {
        for g in &mut self.groups {
            g.active = false;
        }
        for t in targets {
            if let Some(g) = self.groups.iter_mut().find(|g| g.target.key == t.key) {
                g.active = true;
                g.target.source = t.source;
                g.target.game_conns = t.game_conns;
                // An unusable IP replaced by another of the same group: try that one.
                if g.mode == Mode::Invalid && g.target.ip != t.ip {
                    if let Ok(client) = make_client(t) {
                        g.client = client;
                        g.target.ip = t.ip;
                        g.mode = Mode::Probing;
                        g.validated = false;
                    }
                }
                continue;
            }
            self.events.push(Event::Found {
                key: t.key.clone(),
                ip: t.ip,
                source: t.source,
            });
            match make_client(t) {
                Ok(client) => self.groups.push(Group::new(t.clone(), client)),
                Err(error) => {
                    let mut g = Group::new(t.clone(), None);
                    g.mode = Mode::Invalid;
                    self.events.push(Event::Invalid {
                        key: t.key.clone(),
                        ip: t.ip,
                        error,
                    });
                    self.groups.push(g);
                }
            }
        }
    }

    /// Clears a stop (the user asked to try again).
    pub fn resume(&mut self) {
        self.stopped = None;
        self.window.clear();
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// The requests to start now, filling the free slots: the game's groups first.
    pub fn pick(&mut self, now: Instant) -> Vec<Pick> {
        let mut out = Vec::new();
        if !self.enabled || self.stopped.is_some() || self.jobs.is_empty() {
            return out;
        }
        let mut free = self.concurrency.saturating_sub(self.in_flight);
        let jobs = self.jobs.clone();
        let gen = self.gen;
        let Core {
            groups, events, ..
        } = self;
        let mut order: Vec<usize> = (0..groups.len()).filter(|&i| groups[i].active).collect();
        order.sort_by_key(|&i| (groups[i].target.source, Reverse(groups[i].target.game_conns)));
        for i in order {
            let g = &mut groups[i];
            g.wake(now);
            // New files since it caught up.
            if g.mode == Mode::CaughtUp && !g.exhausted(&jobs, gen) {
                g.mode = Mode::Warming;
            }
            if free == 0 {
                continue;
            }
            let cap = match g.mode {
                Mode::Invalid | Mode::Backoff | Mode::AlreadyWarm => 0,
                Mode::Probing => usize::from(!g.probe_busy),
                Mode::Checking => {
                    let asked = g.check_total as usize + g.in_flight.len();
                    CHECK_PARALLEL
                        .saturating_sub(g.in_flight.len())
                        .min((CHECK_SAMPLES as usize).saturating_sub(asked))
                }
                Mode::Warming | Mode::CaughtUp => free,
            };
            let mut n = 0;
            while n < cap && free > 0 {
                let Some((job, head)) = g.next(&jobs, gen) else {
                    break;
                };
                let probe = g.mode == Mode::Probing;
                if probe {
                    g.probe_busy = true;
                }
                g.in_flight.insert(job.id);
                g.sent_since_caught_up += 1;
                out.push(Pick {
                    key: g.target.key.clone(),
                    job,
                    head,
                    client: g.client.clone(),
                    probe,
                });
                n += 1;
                free -= 1;
            }
            // Nothing left here: everything in the queue is warm in this group.
            if matches!(g.mode, Mode::Warming | Mode::Checking)
                && g.exhausted(&jobs, gen)
                && g.in_flight.is_empty()
            {
                // (Maybe too few files for a full sample: they are warm now anyway.)
                g.end_check();
                g.mode = Mode::CaughtUp;
                if g.sent_since_caught_up > 0 {
                    g.sent_since_caught_up = 0;
                    events.push(Event::CaughtUp {
                        key: g.target.key.clone(),
                    });
                }
            }
        }
        self.in_flight += out.len();
        out
    }

    /// Records an answer.
    pub fn complete(&mut self, pick: &Pick, outcome: &Outcome, now: Instant) {
        let (id, probe) = (pick.job.id, pick.probe);
        self.in_flight = self.in_flight.saturating_sub(1);
        self.requests += 1;
        let Core {
            groups,
            events,
            window,
            finished,
            recent_ttfb,
            ..
        } = self;
        let Some(g) = groups.iter_mut().find(|g| g.target.key == pick.key) else {
            return;
        };
        g.in_flight.remove(&id);
        if probe {
            g.probe_busy = false;
        }
        let mut is_error = false;
        let mut stop = None;
        match outcome {
            Outcome::Ok { ttfb, bytes } => {
                g.asked.insert(id);
                if pick.head {
                    g.gets.push_back(pick.job.clone());
                } else {
                    self.ok += 1;
                    self.bytes += bytes;
                }
                g.backoff_level = 0;
                finished.push_back(now);
                let ms = ttfb.as_secs_f32() * 1000.0;
                if probe {
                    // The first request also opened the connection: its time says nothing
                    // about the cache.
                    g.validated = true;
                    g.mode = Mode::Checking;
                } else {
                    recent_ttfb.push_back(ms);
                    if recent_ttfb.len() > 100 {
                        recent_ttfb.pop_front();
                    }
                    let hit = ms < HIT_MS;
                    if hit {
                        g.hits += 1;
                    } else {
                        g.misses += 1;
                    }
                    g.ttfb_ms_sum += ms as f64;
                    g.ttfb_n += 1;
                    if g.mode == Mode::Checking {
                        g.check_total += 1;
                        g.check_hits += u32::from(hit);
                        if g.check_total >= CHECK_SAMPLES {
                            let share = g.check_hits as f32 / g.check_total as f32;
                            g.end_check();
                            if share >= WARM_SHARE {
                                g.mode = Mode::AlreadyWarm;
                                g.until = Some(now + WARM_PAUSE);
                                events.push(Event::AlreadyWarm {
                                    key: g.target.key.clone(),
                                });
                            } else {
                                g.mode = Mode::Warming;
                                events.push(Event::Warming {
                                    key: g.target.key.clone(),
                                });
                            }
                        }
                    }
                }
            }
            Outcome::Status { code: 403 } => stop = Some(StopReason::Forbidden),
            Outcome::Status { code: 429 } => stop = Some(StopReason::TooManyRequests),
            Outcome::Status { code } => {
                // The server answered: it is a CDN server; the file is just not available.
                g.asked.insert(id);
                g.validated = true;
                g.errors += 1;
                is_error = true;
                if *code >= 500 {
                    g.backoff(now, events);
                } else if probe {
                    g.mode = Mode::Checking;
                }
            }
            Outcome::Timeout | Outcome::Broken(_) => {
                g.asked.insert(id);
                g.errors += 1;
                is_error = g.validated;
                g.backoff(now, events);
            }
            Outcome::Connect(error) => {
                if g.validated {
                    g.errors += 1;
                    is_error = true;
                    // It never got there: asked again after the wait.
                    if !pick.head {
                        g.gets.push_front(pick.job.clone());
                    }
                    g.backoff(now, events);
                } else {
                    g.mode = Mode::Invalid;
                    events.push(Event::Invalid {
                        key: g.target.key.clone(),
                        ip: g.target.ip,
                        error: error.clone(),
                    });
                }
            }
        }
        if is_error {
            self.errors += 1;
        }
        // Only answers from known CDN servers count (not the discovery of an unusable IP).
        if stop.is_none() && g.validated {
            window.push_back(is_error);
            if window.len() > WINDOW {
                window.pop_front();
            }
            let errors = window.iter().filter(|e| **e).count();
            if window.len() >= WINDOW_MIN && errors * 100 > window.len() {
                stop = Some(StopReason::Errors);
            }
        }
        while finished
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(10))
        {
            finished.pop_front();
        }
        if let Some(reason) = stop {
            if self.stopped.is_none() {
                self.stopped = Some(reason);
                self.events.push(Event::Stopped(reason));
            }
        }
    }

    pub fn view(&self, now: Instant) -> WarmerView {
        let recent = self
            .finished
            .iter()
            .filter(|t| now.duration_since(**t) <= Duration::from_secs(10))
            .count();
        let ttfb_ms = (!self.recent_ttfb.is_empty()).then(|| {
            let mut v: Vec<f32> = self.recent_ttfb.iter().copied().collect();
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        });
        let groups = self
            .groups
            .iter()
            .map(|g| GroupView {
                key: g.target.key.clone(),
                ip: g.target.ip,
                source: Some(g.target.source),
                mode: Some(g.mode),
                active: g.active,
                game_conns: g.target.game_conns,
                warmed: g.asked.len(),
                pending: self.jobs.iter().filter(|j| !g.asked.contains(&j.id)).count(),
                hits: g.hits,
                misses: g.misses,
                errors: g.errors,
                ttfb_ms: (g.ttfb_n > 0).then(|| (g.ttfb_ms_sum / g.ttfb_n as f64) as f32),
            })
            .collect();
        WarmerView {
            enabled: self.enabled,
            stopped: self.stopped,
            queue: self.jobs.len(),
            in_flight: self.in_flight,
            requests: self.requests,
            ok: self.ok,
            errors: self.errors,
            bytes: self.bytes,
            rate: recent as f32 / 10.0,
            ttfb_ms,
            groups,
        }
    }
}

/// [`Core`] running on its own small tokio runtime.
pub struct Warmer {
    core: Arc<Mutex<Core>>,
    notify: Arc<Notify>,
    quit: Arc<AtomicBool>,
    rt: Option<tokio::runtime::Runtime>,
}

impl Warmer {
    pub fn start() -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("warmer")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let core = Arc::new(Mutex::new(Core::new()));
        let notify = Arc::new(Notify::new());
        let quit = Arc::new(AtomicBool::new(false));
        rt.spawn(drive(core.clone(), notify.clone(), quit.clone()));
        Ok(Self {
            core,
            notify,
            quit,
            rt: Some(rt),
        })
    }

    /// Works on the bookkeeping, then wakes the driver.
    pub fn with<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        let r = match self.core.lock() {
            Ok(mut c) => f(&mut c),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        };
        self.notify.notify_one();
        r
    }

    pub fn shutdown(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        self.notify.notify_one();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for Warmer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn drive(core: Arc<Mutex<Core>>, notify: Arc<Notify>, quit: Arc<AtomicBool>) {
    while !quit.load(Ordering::Relaxed) {
        let picks = match core.lock() {
            Ok(mut c) => c.pick(Instant::now()),
            Err(_) => return,
        };
        for p in picks {
            let core = core.clone();
            let notify = notify.clone();
            tokio::spawn(async move {
                let outcome = match &p.client {
                    Some(c) => net::fetch(c, &p.job.url, p.head).await,
                    None => Outcome::Connect("no HTTP client".into()),
                };
                if let Ok(mut c) = core.lock() {
                    c.complete(&p, &outcome, Instant::now());
                }
                notify.notify_one();
            });
        }
        tokio::select! {
            _ = notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jobs(n: u64) -> Vec<Job> {
        (0..n)
            .map(|i| Job {
                id: i,
                url: format!("https://cdn.test/us/f{i}").into(),
            })
            .collect()
    }

    fn target(key: &str, source: Source) -> Target {
        Target {
            key: key.into(),
            ip: Some("192.0.2.1".parse().unwrap()),
            source,
            game_conns: if source == Source::Game { 6 } else { 0 },
        }
    }

    fn core(n: u64, targets: &[Target]) -> Core {
        let mut c = Core::new();
        c.enabled = true;
        c.concurrency = 8;
        c.set_jobs(jobs(n));
        c.set_targets(targets, |_| Ok(None));
        c
    }

    fn ok(ms: u64) -> Outcome {
        Outcome::Ok {
            ttfb: Duration::from_millis(ms),
            bytes: 3000,
        }
    }

    /// Answers every pick with `outcome` until nothing is picked; returns the picks made
    /// (group, file, whether it was the HEAD).
    fn run(c: &mut Core, outcome: impl Fn(&Pick) -> Outcome) -> Vec<(String, u64, bool)> {
        let mut all = Vec::new();
        let now = Instant::now();
        loop {
            let picks = c.pick(now);
            if picks.is_empty() {
                break;
            }
            for p in picks {
                c.complete(&p, &outcome(&p), now);
                all.push((p.key, p.job.id, p.head));
            }
        }
        all
    }

    #[test]
    fn cold_group_gets_the_head_and_the_get_of_each_file_once() {
        let mut c = core(100, &[target("a", Source::Game)]);
        let picks = run(&mut c, |_| ok(1000));
        assert_eq!(picks.len(), 200);
        for id in 0..100 {
            let asked: Vec<bool> = picks.iter().filter(|p| p.1 == id).map(|p| p.2).collect();
            assert_eq!(asked, [true, false], "file {id}: its HEAD, then its GET");
        }
        let events = c.take_events();
        assert!(events.contains(&Event::Warming { key: "a".into() }));
        assert!(events.contains(&Event::CaughtUp { key: "a".into() }));
        let view = c.view(Instant::now());
        assert_eq!(view.ok, 100, "files warmed");
        assert_eq!(view.requests, 200);
        assert_eq!(view.groups[0].pending, 0);
    }

    #[test]
    fn a_file_the_game_already_has_gets_no_get() {
        let mut c = core(2, &[target("a", Source::Game)]);
        let now = Instant::now();
        let head = c.pick(now).remove(0);
        assert_eq!((head.job.id, head.head), (0, true));
        c.complete(&head, &ok(1000), now);
        // The game got file 0 between the two requests: only file 1 is still to come.
        c.set_jobs(jobs(2).split_off(1));
        let picks = run(&mut c, |_| ok(1000));
        assert_eq!(picks, [("a".into(), 1, true), ("a".into(), 1, false)]);
    }

    #[test]
    fn a_get_that_never_got_there_is_asked_again() {
        let mut c = core(1, &[target("a", Source::Game)]);
        let now = Instant::now();
        let head = c.pick(now).remove(0);
        c.complete(&head, &ok(1000), now);
        let get = c.pick(now).remove(0);
        assert!(!get.head);
        c.complete(&get, &Outcome::Connect("unreachable".into()), now);
        assert!(c.pick(now).is_empty(), "waiting");
        let again = c.pick(now + Duration::from_secs(3));
        assert_eq!(again.len(), 1);
        assert_eq!((again[0].job.id, again[0].head), (0, false));
    }

    #[test]
    fn first_request_is_a_lone_probe() {
        let mut c = core(100, &[target("a", Source::Game)]);
        let first = c.pick(Instant::now());
        assert_eq!(first.len(), 1);
        assert!(first[0].probe);
        assert!(c.pick(Instant::now()).is_empty(), "nothing else until it answers");
    }

    #[test]
    fn warm_group_is_left_alone() {
        let mut c = core(500, &[target("a", Source::Game)]);
        let picks = run(&mut c, |_| ok(30));
        // The probe plus the 40 samples, then it stops spending bandwidth.
        assert_eq!(picks.len(), 41);
        assert!(c.take_events().contains(&Event::AlreadyWarm { key: "a".into() }));
        assert_eq!(c.view(Instant::now()).groups[0].mode, Some(Mode::AlreadyWarm));
    }

    #[test]
    fn warms_past_the_files_an_earlier_run_warmed() {
        // The first 400 of 1000 are warm (the queue's order is the same after a restart).
        let mut c = core(1000, &[target("a", Source::Game)]);
        let picks = run(&mut c, |p| ok(if p.job.id < 400 { 30 } else { 900 }));
        assert_eq!(picks.len(), 2000, "no pause half way");
        assert!(!c.take_events().contains(&Event::AlreadyWarm { key: "a".into() }));
    }

    #[test]
    fn a_short_queue_is_warmed_without_a_full_check() {
        let mut c = core(5, &[target("a", Source::Game)]);
        let picks = run(&mut c, |_| ok(30));
        assert_eq!(picks.len(), 10);
        assert_eq!(c.view(Instant::now()).groups[0].mode, Some(Mode::CaughtUp));
    }

    #[test]
    fn group_with_only_the_gets_warm_is_warmed() {
        // What the real CDN looked like: the files cached, their HEADs not.
        let mut c = core(500, &[target("a", Source::Game)]);
        let picks = run(&mut c, |p| ok(if p.head { 900 } else { 35 }));
        assert_eq!(picks.len(), 1000);
        assert!(!c.take_events().contains(&Event::AlreadyWarm { key: "a".into() }));
    }

    #[test]
    fn game_group_comes_before_the_dns_group() {
        let mut c = core(50, &[target("dns", Source::Dns), target("game", Source::Game)]);
        let picks = run(&mut c, |_| ok(1000));
        let first_dns = picks.iter().position(|p| p.0 == "dns").unwrap();
        let game_in_first: usize = picks[..first_dns].iter().filter(|p| p.0 == "game").count();
        assert!(game_in_first >= 1);
        // Both groups get every file once (HEAD and GET).
        assert_eq!(picks.iter().filter(|p| p.0 == "game").count(), 100);
        assert_eq!(picks.iter().filter(|p| p.0 == "dns").count(), 100);
    }

    #[test]
    fn stops_on_403_and_429() {
        for (code, reason) in [(403, StopReason::Forbidden), (429, StopReason::TooManyRequests)] {
            let mut c = core(100, &[target("a", Source::Game)]);
            run(&mut c, |p| if p.job.id == 30 { Outcome::Status { code } } else { ok(1000) });
            assert_eq!(c.stopped, Some(reason));
            assert!(c.pick(Instant::now()).is_empty());
            c.resume();
            assert!(!c.pick(Instant::now()).is_empty());
        }
    }

    #[test]
    fn stops_above_one_percent_errors() {
        let mut c = core(1000, &[target("a", Source::Game)]);
        // Spread out: never more than 3 errors in the last 500 answers (0.6%). (The first check
        // samples the multiples of 50, so they aren't among these.)
        run(&mut c, |p| {
            if [401, 501, 601].contains(&p.job.id) {
                Outcome::Status { code: 404 }
            } else {
                ok(1000)
            }
        });
        assert_eq!(c.stopped, None);
        // Bunched: 3 errors in the first ~240 answers (1.2%).
        let mut c = core(1000, &[target("a", Source::Game)]);
        run(&mut c, |p| {
            if [101, 103, 105].contains(&p.job.id) {
                Outcome::Status { code: 404 }
            } else {
                ok(1000)
            }
        });
        assert_eq!(c.stopped, Some(StopReason::Errors));
    }

    #[test]
    fn refused_ip_is_invalid() {
        let mut c = core(100, &[target("a", Source::Game)]);
        let picks = run(&mut c, |_| Outcome::Connect("certificate".into()));
        assert_eq!(picks.len(), 1);
        assert_eq!(c.view(Instant::now()).groups[0].mode, Some(Mode::Invalid));
        assert_eq!(c.stopped, None, "discovery failures are not CDN errors");
    }

    #[test]
    fn server_errors_back_off() {
        let mut c = core(100, &[target("a", Source::Game)]);
        let picks = run(&mut c, |p| if p.probe { ok(1000) } else { Outcome::Status { code: 503 } });
        // The probe, then the first batch of samples fails and the group waits.
        assert!(picks.len() <= 1 + CHECK_PARALLEL);
        assert_eq!(c.view(Instant::now()).groups[0].mode, Some(Mode::Backoff));
    }

    #[test]
    fn new_files_after_catching_up() {
        let mut c = core(30, &[target("a", Source::Game)]);
        run(&mut c, |_| ok(1000));
        assert_eq!(c.view(Instant::now()).groups[0].mode, Some(Mode::CaughtUp));
        // The queue is rebuilt with 10 more files: only those are asked (HEAD and GET).
        c.set_jobs(jobs(40));
        let picks = run(&mut c, |_| ok(1000));
        assert_eq!(picks.len(), 20);
    }
}
