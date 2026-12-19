//! The connection booster: a relay on this computer that keeps connections to the game's server
//! open ahead of time. [`play`](crate::play) starts the game through it.
//!
//! Another Eden opens a new connection for every request to its server and closes it right
//! after. From far away a round trip takes about 0.2 s, and a request costs four of them (one to
//! connect, two for TLS, one for the request itself) plus the time the server and the game's own
//! TLS take. That makes 1.0 to 1.3 s, and some screens make two in a row. The relay saves:
//!
//! - The first round trip, by having connected already.
//! - Some of the other three. Many parallel ways lead to the server, and the addresses and ports at
//!   both ends settle which one a connection takes. Some are slower than others: of six opened at
//!   the same moment, the round trips went from 209 to 273 ms, and each kept its own to the end. So
//!   several are tried, and the quickest kept.
//! - The waits when packets get lost. On a bad day of the provider's, some ways lose nearly
//!   everything and others next to nothing, and it stays like that for a while (on one such day,
//!   connections that were clean for 8 s were 90% clean in the next 8, the others 27%). So the
//!   spares have to show signs of life all the time, and those that don't are dropped. A new
//!   connection from the same local port goes the same way: that is how a good one is used again.
//! - And if the server's first answer is late all the same, another connection asks for it too.
//!
//! What goes through stays encrypted between the game and its server: the relay sees the
//! server's name and bytes it can't read. The downloads from the CDN don't go through it.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, timeout_at};

use crate::engine::sys;

const TICK: Duration = Duration::from_millis(250);
const CONNECT_LIMIT: Duration = Duration::from_secs(15);
/// How many times attempts start for one connection.
const ROUNDS: usize = 4;
/// Windows sends a lost first packet again after this long, and it goes the same way.
const SENT_AGAIN: Duration = Duration::from_secs(1);
/// Connections that may join in when the server's first answer is late. (More over a bad route.)
const EXTRA: usize = 2;
/// The rest of that answer may stay away this long.
const SILENCE: Duration = Duration::from_secs(1);
/// How long the better one of two connections may take to answer after the other.
const A_LITTLE: Duration = Duration::from_millis(100);
/// How long the server has to hang up after the game did.
const GOODBYE: Duration = Duration::from_secs(2);

/// Signs of life: how long after one the next is asked for, while there are doubts and later.
const QUICK: Duration = Duration::from_millis(100);
const CALM: Duration = Duration::from_secs(1);
/// Good ways remembered per server.
const WAYS: usize = 16;
/// More signs of life than this, in seconds, don't make a way any better.
const HEARD: f32 = 60.0;
/// A request that went well counts as so many seconds.
const WENT_WELL: f32 = 2.0;
/// When a way can be used again: so long after the server hung up, or when nobody told how a
/// connection over it ended. If the port turns out to be taken, then later.
const REST: Duration = Duration::from_secs(1);
const IN_USE: Duration = Duration::from_secs(10);
const TAKEN: Duration = Duration::from_secs(60);

/// So many attempts lost in a row: it isn't the way, nothing gets through.
const CUT_OFF: u32 = 8;
/// So many that were of no use: from then on there is a pause before the next ones.
const IN_VAIN: u32 = 40;
const RETRY: Duration = Duration::from_secs(3);

/// The route is judged by the last connections over new ways, none older than this.
const JUDGED: usize = 20;
const JUDGED_AGE: Duration = Duration::from_secs(120);
/// It is a bad one if so many of them get lost.
const BAD_ROUTE: f32 = 0.25;

/// Requests kept for the window.
const LAST: usize = 60;
/// The status is written again at least this often; a much older one was left by a crash.
const BEAT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Tuning {
    /// Connections kept open per server. (Over a bad route, three times as many.)
    pub spares: usize,
    /// A spare is replaced at this age (the game's server hangs up after 60 s of silence).
    pub spare_age: Duration,
    /// No spares for a server the game hasn't used for this long.
    pub host_idle: Duration,
    /// Attempts that start together when the game needs a connection: the first to get through is
    /// used, and the others become spares.
    pub at_once: usize,
    /// As many more join in every time this passes without an answer.
    pub race: Duration,
    /// After signs of life for this long, a way counts as good.
    pub proof: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            spares: 2,
            spare_age: Duration::from_secs(45),
            host_idle: Duration::from_secs(180),
            at_once: 3,
            race: Duration::from_millis(400),
            proof: Duration::from_secs(3),
        }
    }
}

/// One request of the game's: how long it took, and whether a connection was ready for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub ms: f32,
    pub ready: bool,
    /// The round trip of the connection it went over.
    pub trip_ms: f32,
    /// What the server took to start answering, the round trip aside.
    pub server_ms: f32,
    /// From the start of the answer to its end.
    pub answer_ms: f32,
}

/// What the relay did since the game opened. The window reads it from a small file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// The game's requests, and how many found a connection ready.
    pub requests: u64,
    pub ready: u64,
    /// What those didn't wait, in all.
    pub saved_ms: f64,
    /// A round trip to the server, over the connection used last.
    pub trip_ms: Option<f32>,
    /// The share of new connections to the server that get lost on the way, from 0 to 1.
    pub lost: f32,
    /// The last requests, oldest first.
    pub last: Vec<Request>,
}

impl Status {
    /// What a request takes: the median of the last few, with a connection ready or without.
    pub fn typical_ms(&self, ready: bool) -> Option<f32> {
        let mut v: Vec<f32> = self
            .last
            .iter()
            .rev()
            .filter(|r| r.ready == ready)
            .take(15)
            .map(|r| r.ms)
            .collect();
        v.sort_by(f32::total_cmp);
        v.get(v.len() / 2).copied()
    }

    /// Does the route to the server lose too much?
    pub fn bad_route(&self) -> bool {
        self.lost >= BAD_ROUTE
    }
}

/// The running relay's status, if there is one.
pub fn read_status(file: &Path) -> Option<Status> {
    let written = std::fs::metadata(file).ok()?.modified().ok()?;
    if written.elapsed().is_ok_and(|age| age > 3 * BEAT) {
        return None;
    }
    read(file)
}

/// Next to the status: what the relay knows when the game opens again.
pub fn ways_file(status: &Path) -> PathBuf {
    status.with_extension("ways.json")
}

fn read<T: DeserializeOwned>(file: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

fn write(file: &Path, what: &impl Serialize) {
    // (Renamed into place: the window never reads half a file.)
    let new = file.with_extension("new");
    let text = serde_json::to_string(what).unwrap_or_default();
    if std::fs::write(&new, text).is_ok() {
        let _ = std::fs::rename(&new, file);
    }
}

// ---------------------------------------------------------------------------------------
// Connections, and the ways they go.

/// What settles which way a connection goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Way {
    to: SocketAddr,
    /// The local port.
    port: u16,
}

/// An open connection to a server.
struct Line {
    stream: TcpStream,
    way: Way,
    opened: Instant,
    /// A round trip: what it took to open.
    trip_ms: f32,
    /// How long its way had shown signs of life before, in seconds.
    record: f32,
    /// How often it is asked for them, if it is.
    asked: Option<Duration>,
    /// Opened ahead of time.
    spare: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Health {
    Fine,
    HungUp,
    /// No signs of life any more.
    Lost,
}

impl Line {
    /// Connects to this address, from this local port if one is given.
    async fn open(to: SocketAddr, port: Option<u16>) -> io::Result<Self> {
        let start = Instant::now();
        let stream = match port {
            None => TcpStream::connect(to).await?,
            Some(port) => {
                let (socket, any) = if to.is_ipv4() {
                    (TcpSocket::new_v4()?, IpAddr::from(Ipv4Addr::UNSPECIFIED))
                } else {
                    (TcpSocket::new_v6()?, IpAddr::from(Ipv6Addr::UNSPECIFIED))
                };
                socket.bind((any, port).into())?;
                socket.connect(to).await?
            }
        };
        let trip_ms = start.elapsed().as_secs_f32() * 1000.0;
        stream.set_nodelay(true)?;
        Ok(Self {
            way: Way {
                to,
                port: stream.local_addr()?.port(),
            },
            stream,
            opened: Instant::now(),
            trip_ms,
            record: 0.0,
            asked: None,
            spare: false,
        })
    }

    /// Connects to the first of these addresses that takes it, as any program would.
    async fn open_any(addrs: &[SocketAddr]) -> io::Result<Self> {
        let mut error = io::Error::from(io::ErrorKind::AddrNotAvailable);
        for &to in addrs {
            match Self::open(to, None).await {
                Ok(line) => return Ok(line),
                Err(e) => error = e,
            }
        }
        Err(error)
    }

    /// Windows asks the other end for a sign of life whenever it has been silent for this long. After
    /// two in a row without an answer the connection is over. (The server's program doesn't notice.)
    /// Never, while the game uses it: a slow connection is better than none.
    fn ask_every(&mut self, silence: Option<Duration>) {
        if self.asked == silence {
            return;
        }
        self.asked = silence;
        let socket = SockRef::from(&self.stream);
        let _ = match silence {
            Some(silence) => {
                let signs = TcpKeepalive::new().with_time(silence).with_interval(late(self.trip_ms));
                socket.set_tcp_keepalive(&signs.with_retries(2))
            }
            None => socket.set_keepalive(false),
        };
    }

    /// Closing it cuts it off, which frees the port at once. Otherwise all that was said arrives
    /// first, as it should once the game uses it.
    fn cut_off_at_end(&self, yes: bool) {
        let _ = SockRef::from(&self.stream).set_linger(yes.then_some(Duration::ZERO));
    }

    /// The server says nothing before TLS starts: anything to read means that it hung up.
    fn health(&self) -> Health {
        match self.stream.try_read(&mut [0]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Health::Fine,
            // (Without signs of life Windows says that the other end reset it.)
            Err(_) => Health::Lost,
            Ok(_) => Health::HungUp,
        }
    }
}

/// About what a request takes over a way, in ms: three round trips and, where packets get lost, the
/// wait until they are sent again. (The longer it has shown signs of life, the less of that.)
fn cost(trip_ms: f32, heard: f32, lost: f32) -> f32 {
    3.0 * trip_ms + 3000.0 * lost / (1.0 + 2.0 * heard)
}

/// When an answer is overdue: after a round trip and some slack.
fn late(trip_ms: f32) -> Duration {
    Duration::from_secs_f32((1.5 * trip_ms + 100.0) / 1000.0)
        .clamp(Duration::from_millis(300), Duration::from_secs(3))
}

/// How long the server's first answer may take before another connection asks too. (A lost packet
/// is only sent again after about three round trips.)
fn patience(trip_ms: f32) -> Duration {
    late(trip_ms).min(Duration::from_secs(1))
}

/// A good way.
#[derive(Clone, Debug)]
struct Known {
    way: Way,
    trip_ms: f32,
    /// How long it has shown signs of life, in seconds. Much less once it didn't.
    heard: f32,
    not_before: Instant,
}

struct Host {
    spares: Vec<Line>,
    /// Attempts under way that aren't late.
    opening: usize,
    uses: u64,
    used: Instant,
    /// A round trip over one of the slower ways.
    trip_ms: Option<f32>,
    /// The good ways there.
    known: Vec<Known>,
    /// Did the last connections over new ways get through?
    judged: VecDeque<(Instant, bool)>,
    lost_in_a_row: u32,
    /// Attempts since the last that was of use: it went a good way, or the game needed it.
    in_vain: u32,
    not_before: Instant,
    /// Does it show signs of life when asked? (Some servers never do.)
    answers: Option<bool>,
    /// Which of its addresses is next.
    turn: usize,
}

impl Host {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            spares: Vec::new(),
            opening: 0,
            uses: 0,
            used: now,
            trip_ms: None,
            known: Vec::new(),
            judged: VecDeque::new(),
            lost_in_a_row: 0,
            in_vain: 0,
            not_before: now,
            answers: None,
            turn: 0,
        }
    }

    /// The share of new connections that get lost. (One or two don't make a bad route.)
    fn lost(&self) -> f32 {
        let recent = || self.judged.iter().filter(|(at, _)| at.elapsed() < JUDGED_AGE);
        recent().filter(|(_, through)| !through).count() as f32 / recent().count().max(10) as f32
    }

    fn bad_route(&self) -> bool {
        self.lost() >= BAD_ROUTE
    }

    /// How many spares there should be over good ways, and at most in all.
    fn wanted(&self, tuning: &Tuning) -> (usize, usize) {
        if self.bad_route() {
            (3 * tuning.spares, 3 * tuning.spares + 2 * tuning.at_once - 1)
        } else {
            (tuning.spares, tuning.spares + tuning.at_once - 1)
        }
    }

    /// An attempt got through, or it got lost.
    fn judge(&mut self, known: Option<Way>, through: bool) {
        self.lost_in_a_row = if through { 0 } else { self.lost_in_a_row + 1 };
        match known {
            Some(way) if !through => self.failed(way),
            Some(_) => self.in_vain = 0,
            None => {
                if self.judged.len() >= JUDGED {
                    self.judged.pop_front();
                }
                self.judged.push_back((Instant::now(), through));
            }
        }
    }

    /// That is a good way.
    fn remember(&mut self, way: Way, trip_ms: f32, heard: f32) {
        let heard = heard.min(HEARD);
        if let Some(k) = self.known.iter_mut().find(|k| k.way == way) {
            (k.trip_ms, k.heard) = (trip_ms, heard);
        } else {
            self.in_vain = 0;
            self.known.push(Known {
                way,
                trip_ms,
                heard,
                not_before: Instant::now() + IN_USE,
            });
        }
        self.rank();
    }

    /// The best first.
    fn rank(&mut self) {
        let lost = self.lost();
        let cost = |k: &Known| cost(k.trip_ms, k.heard, lost);
        self.known.sort_by(|a, b| cost(a).total_cmp(&cost(b)));
        self.known.truncate(WAYS);
    }

    /// No signs of life there this time. That weighs more than what was heard before: after some
    /// seconds of it the first time is enough to forget the way, after a minute it takes four.
    fn failed(&mut self, way: Way) {
        // (If nothing gets through at all, it isn't the way.)
        let cut_off = self.lost_in_a_row >= CUT_OFF;
        self.known.retain_mut(|k| {
            if k.way == way {
                k.not_before = Instant::now() + REST;
                if !cut_off {
                    k.heard = 0.3 * k.heard - 1.0;
                }
            }
            k.heard > 0.0
        });
    }

    /// A connection can go this way again after so long.
    fn free(&mut self, way: Way, after: Duration) {
        if let Some(k) = self.known.iter_mut().find(|k| k.way == way) {
            k.not_before = Instant::now() + after;
        }
    }

    /// The best ways known that are free, at most so many. From now on they are in use.
    fn best_ways(&mut self, most: usize) -> Vec<Way> {
        self.rank();
        let now = Instant::now();
        let spare = |way: Way| self.spares.iter().any(|s| s.way == way);
        let free = self.known.iter_mut().filter(|k| k.not_before <= now && !spare(k.way));
        free.take(most)
            .map(|k| {
                k.not_before = now + IN_USE;
                k.way
            })
            .collect()
    }

    /// How long this spare's way has shown signs of life, in seconds.
    fn heard(&self, s: &Line) -> f32 {
        let here = s.opened.elapsed().as_secs_f32();
        s.record + if self.answers == Some(false) { 0.0 } else { here }
    }

    fn cost(&self, s: &Line) -> f32 {
        cost(s.trip_ms, self.heard(s), self.lost())
    }

    /// Does it go a good way, as far as that can be told?
    fn good(&self, s: &Line, tuning: &Tuning) -> bool {
        self.answers == Some(false) || self.heard(s) >= tuning.proof.as_secs_f32()
    }

    /// Lets go of the spares that are over, too old or too many, and learns from them which ways
    /// are good.
    fn sort_out(&mut self, tuning: &Tuning, keep: bool, health: impl Fn(&Line) -> Health) {
        for mut s in std::mem::take(&mut self.spares) {
            let lived = s.opened.elapsed();
            match health(&s) {
                Health::Fine => {
                    if self.answers.is_none() && lived >= tuning.proof {
                        self.answers = Some(true);
                    }
                    let good = self.good(&s, tuning);
                    if self.answers != Some(false) {
                        if good {
                            self.remember(s.way, s.trip_ms, self.heard(&s));
                        }
                        s.ask_every(Some(if good && !self.bad_route() { CALM } else { QUICK }));
                    }
                    if keep && lived < tuning.spare_age {
                        self.spares.push(s);
                    } else {
                        self.free(s.way, Duration::ZERO);
                    }
                }
                Health::HungUp => self.free(s.way, REST),
                Health::Lost => {
                    self.failed(s.way);
                    // (They all get through and then they all go silent: that isn't the route.)
                    if self.answers.is_none() && self.in_vain >= 6 && !self.bad_route() {
                        self.answers = Some(false);
                    }
                }
            }
        }
        let wanted = self.wanted(tuning).0;
        while self.spares.iter().filter(|s| self.good(s, tuning)).count() > wanted {
            let good = self.spares.iter().enumerate().filter(|(_, s)| self.good(s, tuning));
            let Some((worst, _)) = good.max_by(|(_, a), (_, b)| self.cost(a).total_cmp(&self.cost(b))) else {
                break;
            };
            let s = self.spares.swap_remove(worst);
            self.free(s.way, Duration::ZERO);
        }
    }

    /// The attempts to start now: over the best ways known and one new way, in case it is better. If
    /// not enough good ones are known, over as many new ones as there is room for.
    fn plan(&mut self, tuning: &Tuning) -> Vec<Option<Way>> {
        let (wanted, most) = self.wanted(tuning);
        let missing = wanted.saturating_sub(self.spares.iter().filter(|s| self.good(s, tuning)).count());
        let room = most.saturating_sub(self.spares.len());
        // (Those under way first: they get through or are late soon.)
        if missing == 0 || room == 0 || self.opening > 0 || Instant::now() < self.not_before {
            return Vec::new();
        }
        let known = self.best_ways(missing.min(room));
        let new = if known.len() < missing { room } else { 1 };
        let attempts = (known.len() + new).min(room);
        let mut plan: Vec<_> = known.into_iter().map(Some).collect();
        plan.resize(attempts, None);
        self.opening += attempts;
        self.in_vain += attempts as u32;
        if self.in_vain >= IN_VAIN {
            self.not_before = Instant::now() + RETRY;
        }
        plan
    }
}

/// What the relay knows when the game opens again: the server used last and the good ways there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    server: String,
    /// With their round trips, in ms.
    ways: Vec<(Way, f32)>,
}

impl Saved {
    fn new(hosts: &HashMap<String, Host>) -> Option<Self> {
        let used = hosts.iter().filter(|(_, h)| h.uses >= 2 && !h.known.is_empty());
        let (server, h) = used.max_by_key(|(_, h)| h.used)?;
        Some(Self {
            server: server.clone(),
            ways: h.known.iter().map(|k| (k.way, k.trip_ms)).collect(),
        })
    }

    /// The game will use it again: its spares can be opened before the first request.
    fn into_host(self) -> (String, Host) {
        let mut h = Host::new();
        h.uses = 2;
        for (way, trip_ms) in self.ways.into_iter().take(WAYS) {
            h.known.push(Known {
                way,
                trip_ms,
                // (That was some time ago: if it isn't good any more, the first time is enough.)
                heard: 3.0,
                not_before: Instant::now(),
            });
        }
        (self.server, h)
    }
}

// ---------------------------------------------------------------------------------------
// What the two sides say.

/// Reads the game's `CONNECT host:port` and its headers; `None` if it is anything else.
async fn read_target(client: &mut TcpStream) -> io::Result<Option<String>> {
    // Byte by byte: what comes after the blank line belongs to the server.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Ok(None);
        }
        head.push(client.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let mut words = head.split_whitespace();
    let connect = words.next() == Some("CONNECT");
    let target = words.next().filter(|t| {
        t.rsplit_once(':')
            .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
    });
    Ok(target.filter(|_| connect).map(str::to_owned))
}

/// The game's first words, whole: one TLS record. (Anything else goes as it comes.)
async fn first_words(client: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut words = Vec::new();
    loop {
        if client.read_buf(&mut words).await? == 0 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let whole = match words[..] {
            // The type (a handshake), the version, the length.
            [22, 3, _, a, b, ..] => 5 + usize::from(u16::from_be_bytes([a, b])),
            [22, ..] if words.len() < 5 => 5,
            _ => 0,
        };
        if words.len() >= whole {
            return Ok(words);
        }
    }
}

/// Is this all the server says before it is the game's turn again? Its handshake records end with a
/// "done" (TLS 1.2), or another kind of record follows them. Anything else goes as it comes.
fn is_whole(answer: &[u8]) -> bool {
    const DONE: [u8; 4] = [14, 0, 0, 0];
    let mut rest = answer;
    while let [22, ..] = rest {
        let [_, _, _, a, b, body @ ..] = rest else {
            return false;
        };
        let Some((record, more)) = body.split_at_checked(usize::from(u16::from_be_bytes([*a, *b]))) else {
            return false;
        };
        if record.ends_with(&DONE) {
            return true;
        }
        rest = more;
    }
    !rest.is_empty()
}

/// Says the game's first words over this connection and waits for the server's answer. All of it:
/// the game can't go on with less, and more than one packet has to get through for it.
async fn ask(mut line: Line, words: Arc<[u8]>) -> io::Result<(Line, Vec<u8>)> {
    line.stream.write_all(&words).await?;
    let mut answer = Vec::with_capacity(16 * 1024);
    while !is_whole(&answer) {
        let begun = !answer.is_empty();
        let more = line.stream.read_buf(&mut answer);
        // (If nothing follows the beginning, that was all after all.)
        let read = match begun {
            false => more.await?,
            true => timeout(SILENCE, more).await.unwrap_or(Ok(0))?,
        };
        if read == 0 {
            break;
        }
    }
    if answer.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok((line, answer))
}

/// Waits until the other side closes the connection.
async fn hung_up(s: &TcpStream) {
    if matches!(s.peek(&mut [0]).await, Ok(n) if n > 0) {
        // (It has more to say: that can wait.)
        std::future::pending::<()>().await;
    }
}

/// Passes what one side says to the other until it hangs up, also if the other doesn't listen any
/// more.
async fn pass(from: &mut ReadHalf<'_>, to: &mut WriteHalf<'_>, each: impl Fn()) -> io::Result<()> {
    let mut b = vec![0u8; 16 * 1024];
    let mut passed = Ok(());
    loop {
        let n = from.read(&mut b).await?;
        if n == 0 {
            return passed;
        }
        each();
        if passed.is_ok() {
            passed = to.write_all(&b[..n]).await;
        }
    }
}

/// When the two sides of a request spoke, in ms since it began.
#[derive(Default)]
struct Talk {
    asked: u32,
    waiting: bool,
    /// From the game's last words to the start of the answer.
    wait: u32,
    /// All of those, and how many.
    waited: u32,
    turns: u32,
    began: u32,
    ended: u32,
}

impl Talk {
    fn game_spoke(&mut self, now: u32) {
        self.asked = now;
        self.waiting = true;
    }

    fn server_spoke(&mut self, now: u32) {
        if std::mem::take(&mut self.waiting) {
            self.wait = now.saturating_sub(self.asked);
            self.waited += self.wait;
            self.turns += 1;
            self.began = now;
        }
        self.ended = now;
    }

    /// Was its way good? There is no telling if it was in between, or if little was said.
    fn went_well(&self, trip_ms: f32) -> Option<bool> {
        // (Some slack for the server's own work.)
        let usual = self.turns * late(trip_ms).as_millis() as u32 + 300;
        match self.waited {
            _ if self.turns == 0 => None,
            w if w <= usual => Some(true),
            w if w > 2 * usual => Some(false),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// The relay.

struct State {
    tuning: Tuning,
    /// By `host:port`, as the game asks for them.
    hosts: Mutex<HashMap<String, Host>>,
    status: Mutex<Status>,
    on: AtomicBool,
    /// The process whose window has to be in front for spares to be opened (0: always).
    game: AtomicU32,
    in_front: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn note(&self, f: impl FnOnce(&mut Status)) {
        f(&mut lock(&self.status));
    }

    fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    fn host<T>(&self, target: &str, f: impl FnOnce(&mut Host) -> T) -> T {
        let mut hosts = lock(&self.hosts);
        if !hosts.contains_key(target) {
            hosts.insert(target.to_owned(), Host::new());
        }
        f(hosts.get_mut(target).expect("just inserted"))
    }

    /// The server's addresses. (Good ways to others don't lead there any more.)
    async fn addresses(&self, target: &str) -> io::Result<Arc<[SocketAddr]>> {
        let addrs: Arc<[SocketAddr]> = tokio::net::lookup_host(target).await?.collect();
        if addrs.is_empty() {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        }
        self.host(target, |h| h.known.retain(|k| addrs.contains(&k.way.to)));
        Ok(addrs)
    }

    /// One attempt at a connection, over this way or a new one. It counts as `opening` until it gets
    /// through or is late; from then on it only goes on until it is `no_use`.
    async fn attempt(
        &self,
        target: &str,
        way: Option<Way>,
        addrs: &[SocketAddr],
        no_use: impl Future<Output = ()>,
    ) -> io::Result<Line> {
        let (known, record, to, limit) = self.host(target, |h| {
            let known = h.known.iter().find(|k| Some(k.way) == way && addrs.contains(&k.way.to));
            h.turn = (h.turn + 1) % addrs.len();
            (
                known.map(|k| k.way),
                known.map_or(0.0, |k| k.heard),
                known.map_or(addrs[h.turn], |k| k.way.to),
                h.trip_ms.map_or(SENT_AGAIN, late),
            )
        });
        let opening = Line::open(to, known.map(|w| w.port));
        tokio::pin!(opening);
        let in_time = timeout(limit, &mut opening).await;
        self.host(target, |h| h.opening -= 1);
        let opened = match in_time {
            Ok(opened) => opened,
            Err(_) => tokio::select! {
                opened = &mut opening => opened,
                _ = no_use => Err(io::ErrorKind::TimedOut.into()),
            },
        };
        let opened = opened.map(|line| Line { record, ..line });
        self.host(target, |h| match &opened {
            Ok(line) => {
                // (After that, it was the one sent again: that says nothing about the round trip.)
                let through = line.trip_ms < limit.max(SENT_AGAIN).as_secs_f32() * 1000.0;
                h.judge(known, through);
                if through {
                    let before = h.trip_ms.unwrap_or(0.0);
                    h.trip_ms = Some(line.trip_ms.max(0.9 * before + 0.1 * line.trip_ms));
                }
                line.cut_off_at_end(true);
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => h.judge(known, false),
            // The port is taken for now, or the server refuses.
            Err(_) => match known {
                Some(way) => h.free(way, TAKEN),
                None => h.not_before = Instant::now() + RETRY,
            },
        });
        opened
    }

    /// A new connection, as soon as possible. Attempts start together, over the best ways known and
    /// then new ones, and as many more join in every `race`.
    async fn race(self: &Arc<Self>, target: &str, addrs: Arc<[SocketAddr]>) -> io::Result<Line> {
        let (at_once, known) = self.host(target, |h| {
            let at_once = self.tuning.at_once * if h.bad_route() { 2 } else { 1 };
            (at_once, h.best_ways(at_once))
        });
        let ways = known.into_iter().map(Some).chain(std::iter::repeat(None));
        let mut ways = ways.take(ROUNDS * at_once).peekable();
        let (through, mut first) = mpsc::unbounded_channel();
        let mut running = 0;
        let mut error = io::Error::from(io::ErrorKind::AddrNotAvailable);
        loop {
            for way in ways.by_ref().take(at_once) {
                running += 1;
                self.host(target, |h| h.opening += 1);
                let (state, target, through) = (self.clone(), target.to_owned(), through.clone());
                let addrs = addrs.clone();
                tokio::spawn(async move {
                    let opened = state.attempt(&target, way, &addrs, through.closed()).await;
                    // (The game has its connection: this one is for the next request.)
                    if let Err(mpsc::error::SendError(Ok(line))) = through.send(opened) {
                        state.keep(&target, line);
                    }
                });
            }
            let more = tokio::time::Instant::now() + self.tuning.race;
            // (Until it is time for more, or all of these have failed.)
            while running > 0 {
                match timeout_at(more, first.recv()).await {
                    Ok(Some(Ok(line))) => {
                        first.close();
                        while let Ok(opened) = first.try_recv() {
                            if let Ok(line) = opened {
                                self.keep(target, line);
                            }
                        }
                        return Ok(line);
                    }
                    Ok(Some(Err(e))) => {
                        error = e;
                        running -= 1;
                    }
                    _ => break,
                }
            }
            if running == 0 && ways.peek().is_none() {
                return Err(error);
            }
        }
    }

    async fn connect(self: &Arc<Self>, target: &str) -> io::Result<Line> {
        let addrs = self.addresses(target).await?;
        if self.on() {
            self.race(target, addrs).await
        } else {
            Line::open_any(&addrs).await
        }
    }

    /// Keeps a connection for the next requests, if there is room for it.
    fn keep(&self, target: &str, mut line: Line) {
        let wanted = self.on() && self.in_front.load(Ordering::Relaxed);
        self.host(target, |h| {
            if !wanted || h.spares.len() >= h.wanted(&self.tuning).1 {
                h.free(line.way, REST);
                return;
            }
            if h.answers != Some(false) {
                line.ask_every(Some(QUICK));
            }
            h.spares.push(Line { spare: true, ..line });
        });
    }

    /// The best spare.
    fn take(&self, target: &str) -> Option<Line> {
        let on = self.on();
        self.host(target, |h| {
            h.sort_out(&self.tuning, on, Line::health);
            let spares = h.spares.iter().enumerate();
            let (best, _) = spares.min_by(|(_, a), (_, b)| h.cost(a).total_cmp(&h.cost(b)))?;
            let mut line = h.spares.swap_remove(best);
            line.ask_every(None);
            h.in_vain = 0;
            Some(line)
        })
    }

    /// A connection to the server: a spare, if there is one.
    async fn line(self: &Arc<Self>, target: &str) -> io::Result<Line> {
        let spare = self.take(target);
        self.refill();
        match spare {
            Some(line) => Ok(line),
            None => timeout(CONNECT_LIMIT, self.connect(target)).await?,
        }
    }

    /// Opens the spares that are missing and drops the old ones.
    fn refill(self: &Arc<Self>) {
        let (on, in_front) = (self.on(), self.in_front.load(Ordering::Relaxed));
        for (target, h) in lock(&self.hosts).iter_mut() {
            let keep = on && h.used.elapsed() < self.tuning.host_idle;
            h.sort_out(&self.tuning, keep, Line::health);
            // (A server asked only once may never be asked again.)
            if keep && in_front && h.uses >= 2 {
                for way in h.plan(&self.tuning) {
                    tokio::spawn(self.clone().open_spare(target.clone(), way));
                }
            }
        }
    }

    async fn open_spare(self: Arc<Self>, target: String, way: Option<Way>) {
        let Ok(addrs) = self.addresses(&target).await else {
            return self.host(&target, |h| {
                h.opening -= 1;
                h.not_before = Instant::now() + RETRY;
            });
        };
        if let Ok(line) = self.attempt(&target, way, &addrs, sleep(SENT_AGAIN)).await {
            self.keep(&target, line);
        }
    }

    async fn accept(self: Arc<Self>, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((client, _)) => {
                    let state = self.clone();
                    // (An error ends that connection, as it would have without the relay.)
                    tokio::spawn(async move {
                        let _ = state.serve(client).await;
                    });
                }
                Err(_) => sleep(TICK).await,
            }
        }
    }

    /// One connection of the game's, from its `CONNECT` to the end.
    async fn serve(self: Arc<Self>, mut client: TcpStream) -> io::Result<()> {
        let start = Instant::now();
        let ms = || start.elapsed().as_millis() as u32;
        client.set_nodelay(true)?;
        let Some(target) = timeout(CONNECT_LIMIT, read_target(&mut client)).await?? else {
            return client
                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                .await;
        };
        self.host(&target, |h| (h.uses, h.used) = (h.uses + 1, Instant::now()));
        let line = match self.line(&target).await {
            Ok(line) => line,
            Err(e) => {
                client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await?;
                return Err(e);
            }
        };
        client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await?;
        let (mut line, answer) = self.first_exchange(&target, line, &mut client).await?;
        line.cut_off_at_end(false);
        let heard = self.host(&target, |h| h.heard(&line)) + WENT_WELL;
        let now = ms();
        let talk = Mutex::new(Talk {
            began: now,
            ended: now,
            ..Talk::default()
        });
        client.write_all(&answer).await?;

        let (way, trip_ms, ready) = (line.way, line.trip_ms, line.spare);
        let (mut from_game, mut to_game) = client.split();
        let (mut from_server, mut to_server) = line.stream.split();
        let mut up = Box::pin(pass(&mut from_game, &mut to_server, || lock(&talk).game_spoke(ms())));
        let mut down = Box::pin(pass(&mut from_server, &mut to_game, || lock(&talk).server_spoke(ms())));
        let (game_closed, end) = tokio::select! {
            r = &mut up => (true, r),
            r = &mut down => (false, r),
        };
        // The game closes the connection as soon as it has its answer.
        let (request, went_well) = {
            let t = lock(&talk);
            let request = Request {
                ms: t.ended as f32,
                ready,
                trip_ms,
                server_ms: (t.wait as f32 - trip_ms).max(0.0),
                answer_ms: (t.ended - t.began) as f32,
            };
            (request, t.went_well(trip_ms))
        };
        self.note(|s| {
            s.requests += 1;
            s.trip_ms = Some(trip_ms);
            if ready {
                s.ready += 1;
                s.saved_ms += trip_ms as f64;
            }
            if s.last.len() >= LAST {
                s.last.remove(0);
            }
            s.last.push(request);
        });
        self.host(&target, |h| match went_well {
            // (One request alone doesn't say much.)
            Some(true) if heard >= self.tuning.proof.as_secs_f32() || h.answers == Some(false) => {
                h.remember(way, trip_ms, heard);
            }
            Some(false) => h.failed(way),
            _ => {}
        });
        end?;
        if !game_closed {
            drop(down);
            to_game.shutdown().await?;
            let end = timeout(GOODBYE, up).await;
            to_server.shutdown().await?;
            self.host(&target, |h| h.free(way, REST));
            return end.unwrap_or(Ok(()));
        }
        // Whoever hangs up first has to keep the port for some minutes. The server does it by itself
        // when the game says goodbye, and then this way can be used again.
        let goodbye = timeout(GOODBYE, &mut down).await;
        drop(up);
        to_server.shutdown().await?;
        match goodbye {
            Ok(end) => {
                self.host(&target, |h| h.free(way, REST));
                end
            }
            Err(_) => down.await,
        }
    }

    /// Passes on the game's first words. Returns the server's first answer and the connection it
    /// came over. When it is late, a packet got lost or the connection is dead: the same words
    /// also go over another one, and the first to answer is used. (Over a bad route, two ask from
    /// the start.) The game can't tell: the server it ends up talking to has heard it only once.
    async fn first_exchange(
        self: &Arc<Self>,
        target: &str,
        line: Line,
        client: &mut TcpStream,
    ) -> io::Result<(Line, Vec<u8>)> {
        let words: Arc<[u8]> = first_words(client).await?.into();
        let bad_route = self.host(target, |h| h.bad_route());
        let mut extra = match (self.on(), bad_route) {
            (false, _) => 0,
            (true, false) => EXTRA,
            (true, true) => 3 * EXTRA,
        };
        let mut patience = patience(line.trip_ms);
        let mut ways = vec![line.way];
        let mut asked = JoinSet::new();
        asked.spawn(ask(line, words.clone()));
        if let Some(second) = bad_route.then(|| self.take(target)).flatten() {
            ways.push(second.way);
            asked.spawn(ask(second, words.clone()));
            self.refill();
        }
        let mut late = false;
        let mut answered = loop {
            tokio::select! {
                done = asked.join_next() => match done {
                    Some(Ok(Ok(answered))) => break answered,
                    Some(Ok(Err(e))) if extra == 0 && asked.is_empty() => return Err(e),
                    None => return Err(io::ErrorKind::ConnectionAborted.into()),
                    Some(_) => {}
                },
                _ = sleep(patience), if extra > 0 => late = true,
                _ = hung_up(client) => return Err(io::ErrorKind::ConnectionAborted.into()),
            }
            if extra > 0 {
                extra -= 1;
                patience = patience * 3 / 2;
                let (state, target, words) = (self.clone(), target.to_owned(), words.clone());
                asked.spawn(async move { ask(state.line(&target).await?, words).await });
            }
        };
        // The better one is only a little behind, if it is any good.
        if !late && answered.0.way != ways[0] {
            if let Ok(Some(Ok(Ok(other)))) = timeout(A_LITTLE, asked.join_next()).await {
                if other.0.way == ways[0] {
                    answered = other;
                }
            }
        }
        // (The others are cut off.)
        drop(asked);
        self.host(target, |h| {
            for way in ways.into_iter().filter(|w| *w != answered.0.way) {
                if late {
                    h.failed(way);
                } else {
                    h.free(way, REST);
                }
            }
        });
        Ok(answered)
    }

    /// Keeps the spares fresh and the files up to date.
    async fn tend(self: Arc<Self>, file: Option<PathBuf>) {
        let mut written: Option<(Instant, Status)> = None;
        let mut saved = None;
        for tick in 0u64.. {
            let game = self.game.load(Ordering::Relaxed);
            let in_front = game == 0 || sys::front_process() == Some(game);
            self.in_front.store(in_front, Ordering::Relaxed);
            self.refill();
            // (The server asked last is the one that matters.)
            let lost = lock(&self.hosts).values().max_by_key(|h| h.used).map_or(0.0, Host::lost);
            self.note(|s| s.lost = lost);
            if let Some(file) = file.as_ref().filter(|_| tick % 4 == 0) {
                let status = lock(&self.status).clone();
                if written
                    .as_ref()
                    .is_none_or(|(at, s)| at.elapsed() >= BEAT || *s != status)
                {
                    write(file, &status);
                    written = Some((Instant::now(), status));
                }
            }
            if let Some(file) = file.as_ref().filter(|_| tick % 8 == 0) {
                let now = Saved::new(&lock(&self.hosts));
                if now.is_some() && now != saved {
                    write(&ways_file(file), &now);
                    saved = now;
                }
            }
            sleep(TICK).await;
        }
    }
}

pub struct Relay {
    state: Arc<State>,
    port: u16,
    // (Dropping the runtime ends the relay.)
    _runtime: Runtime,
}

impl Relay {
    /// Listens on a free port of this computer only. The status goes to `file`.
    pub fn start(tuning: Tuning, file: Option<PathBuf>) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("relay")
            .enable_all()
            .build()?;
        let listener = runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        let saved: Option<Saved> = file.as_ref().and_then(|f| read(&ways_file(f)));
        let state = Arc::new(State {
            tuning,
            hosts: Mutex::new(saved.map(Saved::into_host).into_iter().collect()),
            status: Mutex::new(Status::default()),
            on: AtomicBool::new(true),
            game: AtomicU32::new(0),
            in_front: AtomicBool::new(true),
        });
        runtime.spawn(state.clone().accept(listener));
        runtime.spawn(state.clone().tend(file));
        Ok(Self {
            state,
            port,
            _runtime: runtime,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Opens spares only while this process's window is in front.
    pub fn follow(&self, pid: u32) {
        self.state.game.store(pid, Ordering::Relaxed);
    }

    /// Off: the requests go through with no connection ready, as if the relay weren't there.
    pub fn set_on(&self, on: bool) {
        self.state.on.store(on, Ordering::Relaxed);
    }

    pub fn status(&self) -> Status {
        lock(&self.state.status).clone()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener as StdListener, TcpStream as StdStream};

    use super::*;

    /// The pretend server repeats what it is told, except:
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        /// It hangs up when it is told "bye".
        Echo,
        /// On a dead connection (see [`Pretend::next_is_dead`]) it hangs up.
        HangsUp,
        /// On a dead connection it never answers.
        Ignores,
        /// On a dead connection the answer takes half a second.
        Late,
        /// Hangs up on connections left silent for 200 ms.
        Impatient,
    }

    struct Pretend {
        target: String,
        /// The other ends of its connections.
        connections: Arc<Mutex<Vec<SocketAddr>>>,
        /// The next connection something arrives on is a dead one.
        next_is_dead: Arc<AtomicBool>,
    }

    impl Pretend {
        fn count(&self) -> usize {
            lock(&self.connections).len()
        }

        /// How many connections came from a port that one before them had used.
        fn came_back(&self) -> usize {
            let all = lock(&self.connections);
            all.iter().enumerate().filter(|(i, a)| all[..*i].contains(a)).count()
        }
    }

    fn server(kind: Server) -> Pretend {
        let l = StdListener::bind("127.0.0.1:0").unwrap();
        let target = l.local_addr().unwrap().to_string();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let next_is_dead = Arc::new(AtomicBool::new(false));
        let (all, dead) = (connections.clone(), next_is_dead.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                // (It may be gone already.)
                if let Ok(from) = s.peer_addr() {
                    lock(&all).push(from);
                }
                let dead = dead.clone();
                std::thread::spawn(move || answer(s, kind, &dead));
            }
        });
        Pretend {
            target,
            connections,
            next_is_dead,
        }
    }

    fn answer(mut s: StdStream, kind: Server, next_is_dead: &AtomicBool) {
        if kind == Server::Impatient {
            s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        }
        let mut dead = false;
        let mut b = [0u8; 1024];
        while let Ok(k) = s.read(&mut b) {
            if k == 0 || b[..k] == *b"bye" {
                return;
            }
            dead |= next_is_dead.swap(false, Ordering::SeqCst);
            if dead && kind == Server::HangsUp {
                return;
            }
            // (Long enough to be counted in whole milliseconds.)
            let late = dead && kind == Server::Late;
            std::thread::sleep(Duration::from_millis(if late { 500 } else { 5 }));
            if (late || !dead) && s.write_all(&b[..k]).is_err() {
                return;
            }
        }
    }

    /// One attempt at each connection, so that they can be counted.
    fn one_by_one() -> Tuning {
        Tuning {
            at_once: 1,
            ..Tuning::default()
        }
    }

    fn relay() -> Relay {
        Relay::start(one_by_one(), None).unwrap()
    }

    /// Asks the relay for something; returns the first line of its answer.
    fn ask(relay: &Relay, first_line: &str) -> (StdStream, String) {
        let mut s = StdStream::connect(("127.0.0.1", relay.port())).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(s, "{first_line} HTTP/1.1\r\nHost: x\r\nUser-Agent: test\r\n\r\n").unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        let line = String::from_utf8(head).unwrap().lines().next().unwrap().to_owned();
        (s, line)
    }

    /// One request of the game's: connects, says something, reads it back, says goodbye, closes.
    /// Returns the relay's status once it has counted it.
    fn request(relay: &Relay, target: &str, text: &str) -> Status {
        let before = relay.status().requests;
        let (mut s, line) = ask(relay, &format!("CONNECT {target}"));
        assert_eq!(line, "HTTP/1.1 200 Connection established");
        s.write_all(text.as_bytes()).unwrap();
        let mut back = vec![0u8; text.len()];
        if let Err(e) = s.read_exact(&mut back) {
            panic!("no answer to {text:?}: {e}");
        }
        assert_eq!(String::from_utf8(back).unwrap(), text);
        s.write_all(b"bye").unwrap();
        drop(s);
        wait_for("the count", || relay.status().requests > before);
        relay.status()
    }

    fn wait_for(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn sum(relay: &Relay, of: impl Fn(&Host) -> usize) -> usize {
        lock(&relay.state.hosts).values().map(of).sum()
    }

    fn spares(relay: &Relay) -> usize {
        sum(relay, |h| h.spares.len())
    }

    /// The first two requests: from then on the server is worth keeping spares for.
    fn warm_up(relay: &Relay, server: &Pretend) {
        request(relay, &server.target, "first");
        assert_eq!(spares(relay), 0, "asked only once");
        request(relay, &server.target, "second");
        wait_for("the spares", || spares(relay) == 2);
        assert_eq!(relay.status().ready, 0);
    }

    #[test]
    fn requests_find_a_connection_ready() {
        let (server, relay) = (server(Server::Echo), relay());
        warm_up(&relay, &server);
        for i in 1..=5 {
            wait_for("the spares", || spares(&relay) == 2);
            request(&relay, &server.target, &format!("request {i}"));
        }
        let s = relay.status();
        assert_eq!((s.requests, s.ready), (7, 5));
        assert!(s.saved_ms > 0.0 && s.trip_ms.is_some());
        let ready: Vec<bool> = s.last.iter().map(|r| r.ready).collect();
        assert_eq!(ready, [false, false, true, true, true, true, true]);
        // One connection per request and the two spares: none is wasted.
        wait_for("the spares", || spares(&relay) == 2);
        assert_eq!(server.count(), 9);
    }

    #[test]
    fn several_are_tried_and_the_best_stay() {
        let server = server(Server::Echo);
        let tuning = Tuning {
            proof: Duration::from_millis(300),
            ..Tuning::default()
        };
        let relay = Relay::start(tuning, None).unwrap();
        // The attempts that the first request didn't need are there for the second.
        request(&relay, &server.target, "first");
        wait_for("the others", || spares(&relay) == 2);
        assert_eq!(request(&relay, &server.target, "second").ready, 1);
        wait_for("some to choose from", || spares(&relay) == 4);
        wait_for("the choice", || {
            let good = |h: &Host| h.spares.iter().filter(|s| h.good(s, &relay.state.tuning)).count();
            sum(&relay, good) == 2 && spares(&relay) == 2
        });
        assert!(sum(&relay, |h| h.known.len()) >= 4, "the ways are known");
    }

    #[test]
    fn switched_off_it_connects_as_the_game_would() {
        let server = server(Server::Echo);
        let relay = Relay::start(Tuning::default(), None).unwrap();
        request(&relay, &server.target, "first");
        request(&relay, &server.target, "second");
        wait_for("the spares", || spares(&relay) > 0);
        relay.set_on(false);
        wait_for("the spares to go", || spares(&relay) + sum(&relay, |h| h.opening) == 0);
        std::thread::sleep(Duration::from_millis(50));
        let (before, ready) = (server.count(), relay.status().ready);
        assert_eq!(request(&relay, &server.target, "off").ready, ready);
        assert_eq!(server.count(), before + 1);
        relay.set_on(true);
        wait_for("the spares", || spares(&relay) > 0);
        assert_eq!(request(&relay, &server.target, "on").ready, ready + 1);
    }

    #[test]
    fn the_best_spare_goes_first() {
        let (server, relay) = (server(Server::Echo), relay());
        for bad_route in [false, true] {
            if bad_route {
                request(&relay, &server.target, "again");
            } else {
                warm_up(&relay, &server);
            }
            wait_for("the spares", || spares(&relay) == 2);
            relay.state.host(&server.target, |h| {
                h.judged.extend((0..10).map(|_| (Instant::now(), !bad_route)));
                assert_eq!(h.bad_route(), bad_route);
                // The slower one goes a way that is known to be good.
                (h.spares[0].trip_ms, h.spares[0].record) = (240.0, 20.0);
                (h.spares[1].trip_ms, h.spares[1].record) = (210.0, 0.0);
            });
            let order = [(); 3].map(|_| relay.state.take(&server.target).map(|s| s.trip_ms));
            if bad_route {
                assert_eq!(order, [Some(240.0), Some(210.0), None]);
            } else {
                assert_eq!(order, [Some(210.0), Some(240.0), None]);
            }
        }
    }

    #[test]
    fn a_good_way_is_used_again() {
        let server = server(Server::Echo);
        let tuning = Tuning {
            proof: Duration::from_millis(300),
            ..one_by_one()
        };
        let relay = Relay::start(tuning, None).unwrap();
        warm_up(&relay, &server);
        wait_for("the proof", || sum(&relay, |h| h.known.len()) >= 2);
        assert_eq!(server.came_back(), 0);
        // Used and, as the server hung up first, soon free again.
        request(&relay, &server.target, "over a good way");
        wait_for("a connection over it", || {
            request(&relay, &server.target, "over another");
            std::thread::sleep(Duration::from_millis(100));
            server.came_back() >= 2
        });
        // A spare that nobody used leaves its port at once.
        let way = relay.state.take(&server.target).unwrap().way;
        let again = relay.state.clone();
        let opened = relay._runtime.block_on(async move {
            let opened = Line::open(way.to, Some(way.port)).await;
            drop(again);
            opened
        });
        assert_eq!(opened.unwrap().way, way);
    }

    /// Some open connections to the pretend server, each over its own way.
    fn lines(runtime: &Runtime, server: &Pretend, count: usize) -> Vec<Line> {
        let to = server.target.parse().unwrap();
        (0..count)
            .map(|_| runtime.block_on(Line::open(to, None)).unwrap())
            .collect()
    }

    /// (Long enough ago to have proved something.)
    fn a_while_ago() -> Instant {
        Instant::now() - Duration::from_secs(4)
    }

    #[test]
    fn spares_without_signs_of_life_are_dropped() {
        let (server, runtime) = (server(Server::Echo), Runtime::new().unwrap());
        let (tuning, mut h) = (Tuning::default(), Host::new());
        h.spares = lines(&runtime, &server, 4);
        let ways: Vec<Way> = h.spares.iter().map(|s| s.way).collect();
        h.spares[1].opened = a_while_ago();
        // The first is too young to tell, the second is good, the third is dead, and the server hung
        // up on the fourth.
        let health = |s: &Line| match ways.iter().position(|w| *w == s.way) {
            Some(2) => Health::Lost,
            Some(3) => Health::HungUp,
            _ => Health::Fine,
        };
        h.sort_out(&tuning, true, health);
        let left: Vec<(Way, bool)> = h.spares.iter().map(|s| (s.way, h.good(s, &tuning))).collect();
        assert_eq!(left, [(ways[0], false), (ways[1], true)]);
        assert_eq!(h.known.iter().map(|k| k.way).collect::<Vec<_>>(), [ways[1]]);
        assert_eq!(h.answers, Some(true));
        // It is in use. When the spare is too old, the next one goes the same way.
        assert_eq!(h.best_ways(8), []);
        h.spares[1].opened = Instant::now() - tuning.spare_age;
        h.sort_out(&tuning, true, health);
        assert_eq!(h.spares.len(), 1);
        assert_eq!(h.plan(&tuning), [Some(ways[1]), None, None]);
        assert_eq!(h.plan(&tuning), [], "those are under way");
    }

    #[test]
    fn the_best_ways_go_first_and_failures_weigh() {
        let to = "192.0.2.1:443".parse().unwrap();
        let ways = [1, 2, 3].map(|port| Way { to, port });
        let mut h = Host::new();
        for (way, (trip_ms, heard)) in ways.into_iter().zip([(250.0, 3.0), (210.0, 5.0), (230.0, 60.0)]) {
            h.remember(way, trip_ms, heard);
            h.free(way, Duration::ZERO);
        }
        let known = |h: &mut Host| {
            h.rank();
            h.known.iter().map(|k| k.way.port).collect::<Vec<_>>()
        };
        assert_eq!(known(&mut h), [2, 3, 1], "the quickest first");
        assert_eq!(h.best_ways(2), [ways[1], ways[2]]);
        assert_eq!(h.best_ways(2), [ways[0]], "the others are in use");
        // Over a bad route the one heard for longest, and then both matter.
        h.judged.extend((0..20).map(|k| (Instant::now(), k % 2 == 0)));
        assert_eq!(known(&mut h), [3, 2, 1]);
        // After a few seconds of signs one failure is enough, after a minute it takes more.
        for way in ways {
            h.judge(Some(way), false);
        }
        assert_eq!(known(&mut h), [3, 2]);
        for left in [1, 1, 0] {
            for way in ways {
                h.judge(Some(way), false);
            }
            h.lost_in_a_row = 0;
            assert_eq!(h.known.len(), left);
        }
        // Nothing gets through at all: that says nothing about a way.
        h.remember(ways[0], 250.0, 3.5);
        for _ in 0..CUT_OFF {
            h.judge(None, false);
        }
        for _ in 0..5 {
            h.judge(Some(ways[0]), false);
        }
        assert_eq!(known(&mut h), [1]);
    }

    #[test]
    fn some_servers_never_show_signs_of_life() {
        let (server, runtime) = (server(Server::Echo), Runtime::new().unwrap());
        let (tuning, mut h) = (Tuning::default(), Host::new());
        for round in 0.. {
            let attempts = h.plan(&tuning).len();
            h.opening = 0;
            h.spares = lines(&runtime, &server, attempts);
            for _ in 0..attempts {
                h.judge(None, true);
            }
            if h.answers.is_some() {
                assert_eq!(round, 2);
                break;
            }
            h.sort_out(&tuning, true, |_| Health::Lost);
            assert!(h.spares.is_empty());
        }
        assert_eq!(h.answers, Some(false));
        // They count as they are from then on.
        assert_eq!(h.spares.len(), 4);
        h.sort_out(&tuning, true, |_| Health::Fine);
        assert_eq!((h.spares.len(), h.plan(&tuning).len()), (2, 0));
    }

    #[test]
    fn attempts_in_vain_slow_down() {
        let (server, runtime) = (server(Server::Echo), Runtime::new().unwrap());
        for good in [0, 1] {
            // (One good spare isn't enough, and doesn't change anything.)
            let (tuning, mut h) = (Tuning::default(), Host::new());
            h.spares = lines(&runtime, &server, good);
            h.spares.iter_mut().for_each(|s| s.opened = a_while_ago());
            let mut attempts = 0;
            loop {
                h.sort_out(&tuning, true, |_| Health::Fine);
                let plan = h.plan(&tuning).len();
                if plan == 0 {
                    break;
                }
                attempts += plan;
                h.opening = 0;
                for _ in 0..plan {
                    h.judge(None, false);
                }
            }
            assert!((40..52).contains(&attempts), "{attempts} with {good}");
            h.not_before = Instant::now();
            assert_eq!(h.plan(&tuning).len(), 11 - good, "a bad route needs more of them");
            h.not_before = Instant::now();
            h.opening = 0;
            if let Some(way) = h.known.first().map(|k| k.way) {
                h.judge(Some(way), true);
                assert_eq!(h.in_vain, 0, "that one was of use");
            }
        }
    }

    #[test]
    fn another_connection_takes_over_without_the_game_noticing() {
        for kind in [Server::HangsUp, Server::Ignores, Server::Late] {
            let (server, relay) = (server(kind), relay());
            warm_up(&relay, &server);
            server.next_is_dead.store(true, Ordering::SeqCst);
            let s = request(&relay, &server.target, "on the dead one");
            // The other spare did it, and before the late answer came.
            assert_eq!(s.ready, 1);
            assert!(s.last[2].ms < 490.0, "{:?}", s.last[2]);
            assert_eq!(request(&relay, &server.target, "on another").ready, 2);
            assert!(!server.next_is_dead.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn over_a_bad_route_two_ask_from_the_start() {
        let (server, relay) = (server(Server::Ignores), relay());
        warm_up(&relay, &server);
        relay.state.host(&server.target, |h| {
            h.judged.extend((0..10).map(|_| (Instant::now(), false)));
        });
        wait_for("more spares", || spares(&relay) >= 6);
        server.next_is_dead.store(true, Ordering::SeqCst);
        let s = request(&relay, &server.target, "on both");
        assert!(s.last[2].ready && s.last[2].ms < 250.0, "{:?}", s.last[2]);
        wait_for("the window's status", || relay.status().bad_route());
    }

    #[test]
    fn the_first_words_go_whole() {
        // A TLS record in three pieces: the server gets it in one.
        let (server, relay) = (server(Server::Echo), relay());
        let (mut s, _) = ask(&relay, &format!("CONNECT {}", server.target));
        s.set_nodelay(true).unwrap();
        let record = [&[22, 3, 1, 0, 10][..], b"hello!", &[14, 0, 0, 0]].concat();
        for piece in [&record[..2], &record[2..8], &record[8..]] {
            s.write_all(piece).unwrap();
            std::thread::sleep(Duration::from_millis(40));
        }
        let mut back = [0u8; 64];
        let n = s.read(&mut back).unwrap();
        assert_eq!(back[..n], record);
    }

    #[test]
    fn the_answer_is_waited_for_until_it_is_whole() {
        let record = |kind: u8, body: &[u8]| [&[kind, 3, 3, 0, body.len() as u8], body].concat();
        let hello = record(22, b"hello");
        let certificate = record(22, b"a certificate");
        let done = record(22, &[14, 0, 0, 0]);
        // TLS 1.2: everything up to the "done", in records of its own or in one.
        let answer = [&hello[..], &certificate, &done].concat();
        for n in 0..answer.len() {
            assert!(!is_whole(&answer[..n]), "{n} of {}", answer.len());
        }
        assert!(is_whole(&answer));
        assert!(is_whole(&record(22, &[&b"hello, certificate"[..], &[14, 0, 0, 0]].concat())));
        // A session that goes on, TLS 1.3, a refusal, anything else.
        assert!(is_whole(&[&hello[..], &record(20, &[1])].concat()));
        assert!(is_whole(&record(21, &[2, 40])));
        assert!(is_whole(b"hello"));
        assert!(!is_whole(b""));
    }

    #[test]
    fn notes_where_the_time_went() {
        let (server, relay) = (server(Server::Late), relay());
        let (mut s, _) = ask(&relay, &format!("CONNECT {}", server.target));
        let mut back = [0u8; 5];
        for (late, words) in [(false, b"hello"), (true, b"again")] {
            server.next_is_dead.store(late, Ordering::SeqCst);
            s.write_all(words).unwrap();
            s.read_exact(&mut back).unwrap();
        }
        drop(s);
        wait_for("the count", || relay.status().requests == 1);
        let r = relay.status().last[0];
        assert!(r.server_ms > 450.0 && r.ms > r.server_ms, "{r:?}");
        assert!(r.trip_ms > 0.0 && r.answer_ms < 100.0, "{r:?}");
    }

    #[test]
    fn a_request_tells_whether_its_way_was_good() {
        let talk = |waits: &[u32]| {
            let (mut t, mut now) = (Talk::default(), 0);
            for wait in waits {
                t.game_spoke(now);
                now += wait;
                t.server_spoke(now);
                // (The game's own pauses don't count.)
                now += 5000;
            }
            t.went_well(200.0)
        };
        assert_eq!(talk(&[]), None);
        assert_eq!(talk(&[210, 250]), Some(true));
        assert_eq!(talk(&[210, 800]), Some(true), "the server may take its time");
        assert_eq!(talk(&[210, 1300]), None);
        assert_eq!(talk(&[1200, 1300]), Some(false));
    }

    #[test]
    fn spares_the_server_closed_are_not_handed_out() {
        let (server, relay) = (server(Server::Impatient), relay());
        for i in 0..5 {
            request(&relay, &server.target, &format!("request {i}"));
            std::thread::sleep(Duration::from_millis(230));
        }
        assert_eq!(relay.status().requests, 5);
    }

    #[test]
    fn spares_stop_when_the_game_is_behind_or_done_with_the_server() {
        let server = server(Server::Echo);
        let tuning = Tuning {
            host_idle: Duration::from_millis(800),
            ..Tuning::default()
        };
        let relay = Relay::start(tuning, None).unwrap();
        request(&relay, &server.target, "first");
        request(&relay, &server.target, "second");
        wait_for("the spares", || spares(&relay) == 4);
        wait_for("the spares to go", || spares(&relay) == 0);
        // Behind another window (no process has this id): none is opened.
        relay.follow(u32::MAX);
        std::thread::sleep(2 * TICK);
        request(&relay, &server.target, "behind");
        request(&relay, &server.target, "behind");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(spares(&relay), 0);
    }

    #[test]
    fn a_lost_packet_does_not_hold_the_connection() {
        let server = server(Server::Echo);
        let good = server.target.parse().unwrap();
        // (Nobody has the first address: it is reserved for documentation.)
        let addrs: Arc<[SocketAddr]> = Arc::new(["192.0.2.1:443".parse().unwrap(), good]);
        // One at a time, the second joining in soon; or both together.
        for (at_once, race) in [(1, 100), (2, 5000)] {
            let tuning = Tuning {
                at_once,
                race: Duration::from_millis(race),
                ..Tuning::default()
            };
            let relay = Relay::start(tuning, None).unwrap();
            // (The next one is the bad one.)
            relay.state.host("x", |h| h.turn = 1);
            let start = Instant::now();
            let line = relay._runtime.block_on(relay.state.race("x", addrs.clone())).unwrap();
            assert_eq!(line.way.to, good);
            assert!(start.elapsed() < Duration::from_millis(900), "{:?}", start.elapsed());
            assert!(line.trip_ms < 100.0, "only the attempt that got through counts: {}", line.trip_ms);
            wait_for("the other to end", || sum(&relay, |h| h.opening) == 0);
        }
    }

    #[test]
    fn patience_follows_the_round_trip() {
        assert_eq!(patience(0.2), Duration::from_millis(300));
        assert_eq!(patience(220.0).as_millis(), 430);
        assert_eq!(patience(1300.0), Duration::from_secs(1));
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let relay = relay();
        for line in ["GET /", "CONNECT nowhere", "CONNECT :443"] {
            assert_eq!(ask(&relay, line).1, "HTTP/1.1 405 Method Not Allowed", "{line}");
        }
        // A port nobody listens on.
        let free = StdListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (_, line) = ask(&relay, &format!("CONNECT {free}"));
        assert_eq!(line, "HTTP/1.1 502 Bad Gateway");
        assert_eq!(relay.status().requests, 0);
    }

    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ae-booster-{name}-{}.json", std::process::id()))
    }

    #[test]
    fn the_status_reaches_the_window() {
        let file = temp_file("status");
        assert_eq!(read_status(&file), None);
        let (server, relay) = (
            server(Server::Echo),
            Relay::start(Tuning::default(), Some(file.clone())).unwrap(),
        );
        wait_for("the file", || read_status(&file).is_some());
        request(&relay, &server.target, "hello");
        wait_for("the request", || read_status(&file) == Some(relay.status()));
        drop(relay);
        // Left behind by a relay that is gone.
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(old).unwrap();
        drop(f);
        assert_eq!(read_status(&file), None);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn the_next_time_a_connection_is_ready_from_the_start() {
        let (file, server) = (temp_file("ways"), server(Server::Echo));
        let tuning = Tuning {
            proof: Duration::from_millis(300),
            ..one_by_one()
        };
        let relay = Relay::start(tuning, Some(file.clone())).unwrap();
        warm_up(&relay, &server);
        let ways = || read::<Saved>(&ways_file(&file)).map_or(0, |s| s.ways.len());
        wait_for("the ways to be saved", || ways() >= 2);
        drop(relay);
        let before = server.count();
        let relay = Relay::start(one_by_one(), Some(file.clone())).unwrap();
        wait_for("the spares", || spares(&relay) == 2);
        assert_eq!(server.count(), before + 2);
        assert_eq!(server.came_back(), 2, "the same ways");
        assert_eq!(request(&relay, &server.target, "first").ready, 1);
        drop(relay);
        for file in [ways_file(&file), file] {
            std::fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn the_typical_request() {
        let request = |ms, ready| Request {
            ms,
            ready,
            ..Request::default()
        };
        let s = Status {
            last: vec![
                request(1300.0, false),
                request(1200.0, false),
                request(5000.0, true),
                request(1000.0, true),
                request(980.0, true),
            ],
            ..Status::default()
        };
        assert_eq!(s.typical_ms(true), Some(1000.0));
        assert_eq!(s.typical_ms(false), Some(1300.0));
        assert_eq!(Status::default().typical_ms(true), None);
    }
}
