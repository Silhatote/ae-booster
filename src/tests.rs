//! End to end: the engine against the pretend game and CDN of [`crate::sim`] (real sockets,
//! real files, real HTTP; only the game and the CDN are pretend).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::engine::warmer::StopReason;
use crate::engine::{BoostState, Config, Engine, GameState};
use crate::sim::{Sim, SimConfig};

fn config(boost: bool) -> Config {
    Config {
        boost,
        ..Config::default()
    }
}

fn engine_for(sim: &Sim, boost: bool) -> Engine {
    Engine::start(config(boost), sim.env(), Some(sim.dir.join("booster-test.log")))
}

/// Waits until `f` holds, polling; panics after `limit`.
fn wait_for(limit: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The game's speed (files per second) over its next `n` files, from the moment it has `from`.
fn game_rate(sim: &Sim, from: u64, n: u64) -> f64 {
    wait_for(Duration::from_secs(60), "the game to get going", || {
        sim.game_files() >= from
    });
    let (t0, f0) = (Instant::now(), sim.game_files());
    wait_for(Duration::from_secs(60), "the game to progress", || {
        sim.game_files() >= f0 + n
    });
    (sim.game_files() - f0) as f64 / t0.elapsed().as_secs_f64()
}

fn booster_requests(sim: &Sim) -> usize {
    sim.requests().iter().filter(|r| r.from_booster).count()
}

#[test]
fn the_pretend_game_leaves_nothing_behind() {
    let mut cfg = SimConfig::fast();
    cfg.cold_ms = (600, 700);
    let sim = Sim::start(cfg).unwrap();
    // (A file asked for just before it stops gets there after its folder is gone.)
    wait_for(Duration::from_secs(30), "a file on its way", || {
        let last = sim.requests().pop();
        last.is_some_and(|r| !r.head && r.at.elapsed() < Duration::from_millis(50))
    });
    let dir = sim.dir.clone();
    assert!(dir.exists());
    drop(sim);
    std::thread::sleep(Duration::from_secs(1));
    assert!(!dir.exists(), "{}", dir.display());
}

#[test]
fn dry_run_shows_the_real_progress_and_sends_nothing() {
    let cfg = SimConfig::fast();
    let sim = Sim::start(cfg.clone()).unwrap();
    let mut engine = engine_for(&sim, false);
    wait_for(Duration::from_secs(30), "the phase 1 plan", || {
        let s = engine.snapshot();
        s.active == Some(1) && s.phases.first().is_some_and(|p| p.known)
    });
    let s = engine.snapshot();
    // The download is exactly the files that differ from the Steam install.
    assert_eq!(s.phases[0].files, cfg.phase1_files);
    assert_eq!(s.phases[0].remote_files, cfg.phase1_files + cfg.phase1_unchanged);
    assert_eq!(s.game, GameState::Running);
    assert_eq!(s.boost, BoostState::Off);

    let phases = 1 + cfg.later_phases;
    wait_for(Duration::from_secs(90), "the download to finish", || {
        sim.phases_done() == phases
    });
    wait_for(Duration::from_secs(10), "the engine to see it", || {
        engine.snapshot().all_done
    });
    let s = engine.snapshot();
    assert_eq!(s.phases.len() as u32, phases);
    for p in &s.phases {
        assert!(p.known, "phase {} was watched", p.n);
        assert_eq!(p.files_done, p.files, "phase {} complete", p.n);
    }
    assert_eq!(s.phases[1].files, cfg.later_files);
    assert_eq!(booster_requests(&sim), 0, "a dry run sends nothing");
    engine.shutdown();
}

#[test]
fn boost_makes_the_game_at_least_3x_faster() {
    let mut cfg = SimConfig::fast();
    cfg.phase1_files = 700;
    cfg.later_phases = 0;

    let base = {
        let sim = Sim::start(cfg.clone()).unwrap();
        let mut engine = engine_for(&sim, false);
        let rate = game_rate(&sim, 20, 50);
        engine.shutdown();
        rate
    };

    let sim = Sim::start(cfg.clone()).unwrap();
    let mut engine = engine_for(&sim, true);
    wait_for(Duration::from_secs(30), "the boost to start warming", || {
        engine.snapshot().boost == BoostState::Warming
    });
    // Once the warmer has a head start (it warms in its own order, the game in another).
    let boosted = game_rate(&sim, sim.game_files() + 100, 250);
    wait_for(Duration::from_secs(90), "the download to finish", || {
        sim.phases_done() == 1
    });
    wait_for(Duration::from_secs(10), "the boost to stop by itself", || {
        engine.snapshot().boost == BoostState::Done
    });
    engine.shutdown();

    // Only files the game downloads: for each, a HEAD and then a GET like the game's, each at
    // most once per server group.
    let wanted: HashSet<String> = (0..cfg.phase1_files).map(Sim::phase1_path).collect();
    let mut seen = HashSet::new();
    for r in sim.requests().iter().filter(|r| r.from_booster) {
        assert!(wanted.contains(&r.path), "asked for {} (not downloaded by the game)", r.path);
        assert!(
            r.head || seen.contains(&(r.group, true, r.path.clone())),
            "GET before the HEAD for {}",
            r.path
        );
        assert!(seen.insert((r.group, r.head, r.path.clone())), "asked twice for {}", r.path);
    }
    assert!(seen.iter().any(|(_, head, _)| !head));
    assert!(
        boosted >= 3.0 * base,
        "game: {base:.1} files/s without the boost, {boosted:.1} with it"
    );
    eprintln!("game: {base:.1} files/s without the boost, {boosted:.1} with it");
}

#[test]
fn follows_the_game_to_another_server_group() {
    let mut cfg = SimConfig::fast();
    cfg.phase1_files = 1500;
    cfg.later_phases = 0;
    let sim = Sim::start(cfg).unwrap();
    let mut engine = engine_for(&sim, true);
    wait_for(Duration::from_secs(30), "warming in the first group", || {
        sim.requests().iter().any(|r| r.from_booster && r.group == 0)
    });
    sim.switch_dns();
    let switched = Instant::now();
    wait_for(Duration::from_secs(30), "warming in the new group", || {
        sim.requests().iter().any(|r| r.from_booster && r.group == 1)
    });
    let first = sim
        .requests()
        .iter()
        .find(|r| r.from_booster && r.group == 1)
        .map(|r| r.at)
        .unwrap();
    // The spec asks for 30 s at most.
    let took = first.saturating_duration_since(switched);
    assert!(took < Duration::from_secs(10), "followed after {took:?}");
    // And it reaches the game's new connections: the group shows up as the game's.
    wait_for(Duration::from_secs(20), "the game's group to move", || {
        let s = engine.snapshot();
        s.game_servers
            .iter()
            .any(|(ip, _)| crate::engine::group_of(*ip) == "127.0.1")
    });
    engine.shutdown();
}

#[test]
fn stops_on_403() {
    let mut cfg = SimConfig::fast();
    cfg.phase1_files = 500;
    cfg.later_phases = 0;
    let sim = Sim::start(cfg).unwrap();
    for i in (0..500).step_by(25) {
        sim.forbid(&Sim::phase1_key(i));
    }
    let mut engine = engine_for(&sim, true);
    wait_for(Duration::from_secs(40), "the stop", || {
        engine.snapshot().boost == BoostState::Stopped(StopReason::Forbidden)
    });
    // (Requests already on their way when the 403 arrived may still land.)
    std::thread::sleep(Duration::from_millis(500));
    let sent = booster_requests(&sim);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(booster_requests(&sim), sent, "nothing more after the stop");
    // Trying again resumes (and stops again at the next forbidden file).
    engine.resume();
    wait_for(Duration::from_secs(20), "requests after trying again", || {
        booster_requests(&sim) > sent
    });
    engine.shutdown();
}
