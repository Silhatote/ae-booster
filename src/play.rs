//! Starting the game through the connection booster.
//!
//! With the line from [`launch_line`] in the game's launch options, Steam runs
//! `ae-booster.exe --play <the game>`. That starts the [relay](crate::relay) and then the game,
//! with the `https_proxy` variable that its network library (libcurl) reads. Nothing changes in
//! the system's settings or in the game's files and memory, and everything ends with the game.
//! If the relay can't start, the game opens as always.
//!
//! The mute in the background is done here too while the game runs, so that the window doesn't
//! have to stay open for it.
//!
//! The line names the installed program. A booster that runs without being installed can be moved
//! or deleted at any time, so that one puts a copy of itself in the user's own folder, and the line
//! names the copy. It goes once the booster is installed and Steam has the new line.
//!
//! Uninstalling can't take the line out of Steam, and without the program that it names the game
//! wouldn't open any more. So that program stays for as long as the line does, and only opens the
//! game.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime};

use crate::engine::game::{self, GameDir, LaunchOptions};
use crate::engine::log::{app_dir, FileLog};
use crate::engine::mute::Mute;
use crate::engine::sys;
use crate::install::{self, APP_NAME, EXE_NAME};
use crate::relay::{Relay, Status, Tuning};
use crate::settings::{self, Settings};

const TICK: Duration = Duration::from_millis(250);
/// How often the log is told about a bad route, for as long as it stays one.
const NEWS: Duration = Duration::from_secs(300);

/// What the relay leaves for the window.
pub fn status_file() -> PathBuf {
    status_in(&app_dir())
}

fn status_in(dir: &Path) -> PathBuf {
    dir.join("connection.json")
}

/// Where the mute notes what to undo (see [`Mute`]).
pub fn muted_file() -> PathBuf {
    muted_in(&app_dir())
}

fn muted_in(dir: &Path) -> PathBuf {
    dir.join("muted.txt")
}

/// `ae-booster.exe --play <command>`: runs the game and stays until it closes. Returns its exit
/// code.
pub fn play(command: &[OsString]) -> i32 {
    install::tidy_up();
    let (dir, me) = (app_dir(), std::env::current_exe().ok());
    if let Some(me) = &me {
        note_use(&dir, me);
    }
    let code = play_in(&dir, command);
    // Uninstalled, and the line left Steam in the meantime: this was the last time.
    if let Some(me) = me.filter(|me| uninstalled_in(&dir).exists() && !on_steam(me)) {
        // (Only from where the booster put it.)
        if let Some(home) = me.parent().filter(|home| home.ends_with(APP_NAME) || *home == dir) {
            let folders = [home.to_path_buf(), dir.clone()];
            install::delete_after_exit(&[me, uninstalled_in(&dir), used_in(&dir)], &folders);
        }
    }
    code
}

fn play_in(dir: &Path, command: &[OsString]) -> i32 {
    if uninstalled_in(dir).exists() {
        return just_open(dir, command);
    }
    let mut log = FileLog::open(Some(dir.join("booster.log")));
    if command.is_empty() {
        log.line("--play needs the game's command (Steam puts it in place of %command%)");
        return 2;
    }
    let proxied = ["https_proxy", "all_proxy"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    let relay = if proxied {
        Err(io::Error::other("a proxy is already set"))
    } else {
        Relay::start(Tuning::default(), Some(status_in(dir)))
    };

    let mut game = match open(command, relay.as_ref().ok().map(Relay::port)) {
        Ok(g) => g,
        Err(e) => {
            log.line(&format!("Couldn't open the game: {e}"));
            drop(relay);
            let _ = std::fs::remove_file(status_in(dir));
            return 1;
        }
    };

    let code = match relay {
        Ok(r) => {
            log.line("Game opened with the connection booster");
            let code = stay(&r, dir, &mut game, &mut log);
            log.line(&summary(&r));
            drop(r);
            let _ = std::fs::remove_file(status_in(dir));
            code
        }
        Err(e) => {
            log.line(&format!("Game opened without the connection booster: {e}"));
            game.wait().ok().and_then(|s| s.code())
        }
    };
    code.unwrap_or(0)
}

/// Starts the game, with the relay on this port if there is one.
fn open(command: &[OsString], relay: Option<u16>) -> io::Result<Child> {
    let (exe, args) = command.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let mut game = Command::new(exe);
    game.args(args);
    let folder = Path::new(exe).parent().filter(|d| d.is_dir());
    if let Some(folder) = folder {
        game.current_dir(folder);
    }
    if let Some(port) = relay {
        game.env("https_proxy", format!("http://127.0.0.1:{port}"));
        game.env("no_proxy", direct(folder));
    }
    let game = game.spawn()?;
    sys::let_take_front(game.id());
    Ok(game)
}

/// The hosts that the game reaches directly: its CDN's, which its own files name (the download boost
/// follows those connections), and this computer.
fn direct(folder: Option<&Path>) -> String {
    let mut hosts = folder.and_then(GameDir::open).map(|g| g.cdn_hosts()).unwrap_or_default();
    hosts.extend(["localhost".into(), "127.0.0.1".into()]);
    hosts.join(",")
}

/// After uninstalling: the game as if this weren't here.
fn just_open(dir: &Path, command: &[OsString]) -> i32 {
    let Ok(mut game) = open(command, None) else {
        return 1;
    };
    // (A mute that couldn't be undone before still has to be.)
    let file = muted_in(dir);
    let mute = file.exists().then(|| Mute::start(file));
    if let Some(mute) = &mute {
        mute.set(false, Some(game.id()));
    }
    game.wait().ok().and_then(|s| s.code()).unwrap_or(0)
}

/// Follows the choices made in the window until the game closes.
fn stay(relay: &Relay, dir: &Path, game: &mut Child, log: &mut FileLog) -> Option<i32> {
    let file = settings::file_in(dir);
    let mute = Mute::start(muted_in(dir));
    relay.follow(game.id());
    let mut settings = Settings::default();
    let mut told: Option<Instant> = None;
    for tick in 0u64.. {
        if tick % 4 == 0 {
            // (Being written right now: the last ones stand.)
            settings = Settings::read(&file).unwrap_or(settings);
            relay.set_on(settings.connection);
            mute.set(settings.mute_in_background, Some(game.id()));
            let s = relay.status();
            if s.bad_route() && told.is_none_or(|at| at.elapsed() >= NEWS) {
                log.line(&format!("Bad route to the game's server: {}", lost(&s)));
                told = Some(Instant::now());
            }
        }
        match game.try_wait() {
            Ok(None) => std::thread::sleep(TICK),
            Ok(Some(status)) => return status.code(),
            Err(_) => break,
        }
    }
    None
}

fn summary(relay: &Relay) -> String {
    let s = relay.status();
    let mut line = format!(
        "Connection booster: {} requests, {} with a connection ready, {:.1} s saved",
        s.requests,
        s.ready,
        s.saved_ms / 1000.0
    );
    for (ready, name) in [(true, "ready"), (false, "not ready")] {
        if let Some(ms) = s.typical_ms(ready) {
            line += &format!("; {name}: {:.2} s per request", ms / 1000.0);
        }
    }
    if s.lost > 0.0 {
        line += &format!("; {}", lost(&s));
    }
    line
}

fn lost(s: &Status) -> String {
    format!("{:.0}% of the last new connections lost on the way", 100.0 * s.lost)
}

// ---------------------------------------------------------------------------------------
// The line for Steam, and the program that it names.

/// The installed program or, if there is none, the copy.
fn program() -> PathBuf {
    install::installed_program().unwrap_or_else(|| copy_in(&app_dir()))
}

/// The line for the game's launch options on Steam.
pub fn launch_line() -> String {
    format!("\"{}\" --play %command%", program().display())
}

/// Gets ready for the line to go into Steam.
pub fn prepare() -> io::Result<()> {
    let dir = app_dir();
    if install::installed_program().is_none() {
        update_copy(&std::env::current_exe()?, &copy_in(&dir))?;
    }
    note_use(&dir, &program());
    let _ = std::fs::remove_file(uninstalled_in(&dir));
    Ok(())
}

/// Was the line ever handed over?
pub fn handed_over() -> bool {
    used_in(&app_dir()).exists()
}

/// The program that Steam may have the line of since this file was written: when the line is handed
/// over, and each time Steam runs a program.
fn used_in(dir: &Path) -> PathBuf {
    dir.join("last-use")
}

fn note_use(dir: &Path, program: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(used_in(dir), program.display().to_string());
}

fn last_use(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(used_in(dir)).and_then(|m| m.modified()).ok()
}

fn names(line: &str, program: &Path) -> bool {
    line.to_lowercase().contains(&program.display().to_string().to_lowercase())
}

/// Does Steam still have the line of another of the booster's programs? That is the copy, from
/// before the booster was installed, or the one in the folder where the game was before.
pub fn line_is_old() -> bool {
    let (dir, program) = (app_dir(), program());
    let last = std::fs::read_to_string(used_in(&dir)).unwrap_or_default();
    let handed_over = last_use(&dir).filter(|_| install::same(Path::new(&last), &program));
    is_old(&program, handed_over, &game::launch_options())
}

fn is_old(program: &Path, handed_over: Option<SystemTime>, accounts: &[LaunchOptions]) -> bool {
    // (The account in use is the one that Steam saved last.)
    accounts.iter().max_by_key(|a| a.saved).is_some_and(|account| {
        let another = |line: &String| line.to_lowercase().contains(EXE_NAME) && !names(line, program);
        // (Since it was handed over, the new one may be there already.)
        account.line.as_ref().is_some_and(another) && handed_over.is_none_or(|at| at <= account.saved)
    })
}

/// Why a program has to stay. (The stronger reason comes last.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Leftover {
    Nothing,
    /// The game is open through it.
    Game,
    /// Steam opens the game through it.
    Line,
}

pub fn needed(program: &Path) -> Leftover {
    if !program.is_file() {
        Leftover::Nothing
    } else if on_steam(program) {
        Leftover::Line
    } else if install::in_use(program) {
        Leftover::Game
    } else {
        Leftover::Nothing
    }
}

/// Is the program's line in the game's launch options? Where there's no telling, because Steam
/// hasn't saved them since the last use, the answer is yes: the game must go on opening.
fn on_steam(program: &Path) -> bool {
    on_steam_in(program, last_use(&app_dir()), &game::launch_options())
}

fn on_steam_in(program: &Path, used: Option<SystemTime>, accounts: &[LaunchOptions]) -> bool {
    let saved = accounts.iter().map(|a| a.saved).max();
    accounts.iter().filter_map(|a| a.line.as_ref()).any(|line| names(line, program))
        || matches!((saved, used), (Some(saved), Some(used)) if saved < used)
}

// ---------------------------------------------------------------------------------------
// After uninstalling.

/// While this is there, what stayed only opens the game.
fn uninstalled_in(dir: &Path) -> PathBuf {
    dir.join("uninstalled")
}

/// The programs are gone, all but what is left for the game.
pub fn uninstalled(leftover: Leftover) {
    let dir = app_dir();
    if leftover == Leftover::Nothing {
        let _ = std::fs::remove_file(uninstalled_in(&dir));
        let _ = std::fs::remove_file(used_in(&dir));
        // (Only if nothing else is in it.)
        let _ = std::fs::remove_dir(&dir);
    } else {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(uninstalled_in(&dir), "");
    }
}

/// Is there something left that only opens the game?
pub fn something_stayed() -> bool {
    uninstalled_in(&app_dir()).exists()
}

// ---------------------------------------------------------------------------------------
// The copy for Steam of a booster that isn't installed. ([`install::tidy_up`] deletes it.)

fn copy_in(dir: &Path) -> PathBuf {
    dir.join(EXE_NAME)
}

/// When the window opens: a newer booster replaces the copy, if there is one.
pub fn refresh_copy() {
    let dir = app_dir();
    let copy = copy_in(&dir);
    if let (true, Ok(me)) = (copy.is_file(), std::env::current_exe()) {
        let _ = update_copy(&me, &copy);
        let _ = std::fs::remove_file(uninstalled_in(&dir));
    }
}

fn update_copy(me: &Path, copy: &Path) -> io::Result<()> {
    install::remove_set_aside(copy);
    // (Windows keeps the date when it copies a file.)
    let date = |file: &Path| std::fs::metadata(file).and_then(|m| m.modified());
    match (date(copy), date(me)) {
        (Ok(theirs), Ok(mine)) if theirs >= mine => Ok(()),
        _ => install::put_copy(me, copy),
    }
}

/// Installing: the copy, if Steam still needs it, becomes this version, also when it is an older
/// one. What only opened the game does the rest again.
pub fn renew_copy() -> io::Result<()> {
    let dir = app_dir();
    let copy = copy_in(&dir);
    let _ = std::fs::remove_file(uninstalled_in(&dir));
    if copy.is_file() {
        install::put_copy(&std::env::current_exe()?, &copy)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: &str = r"E:\SteamLibrary\steamapps\common\ANOTHER EDEN\AE Booster\ae-booster.exe";
    const COPY: &str = r"C:\Users\Someone\AppData\Local\AE-Booster\ae-booster.exe";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ae-booster-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn line_of(program: &str) -> String {
        format!("\"{program}\" --play %command%")
    }

    /// An account whose launch options Steam saved this many seconds after `now`.
    fn account(now: SystemTime, after: i64, line: Option<&str>) -> LaunchOptions {
        let seconds = Duration::from_secs(after.unsigned_abs());
        LaunchOptions {
            saved: if after < 0 { now - seconds } else { now + seconds },
            line: line.map(String::from),
        }
    }

    #[test]
    fn plays_the_game_with_the_relay_and_cleans_up() {
        let dir = folder("play");
        // The "game" sees the variables and the status file, and its exit code comes back.
        let status = status_in(&dir);
        let manifests = dir.join(r"manifests\bundled\windows-us");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(manifests.join("phase.manifest.1"), r#"{"packageUrl": "https://cdn.example.net/us"}"#).unwrap();
        std::fs::write(
            dir.join("game.cmd"),
            format!(
                "@ping -n 2 127.0.0.1 >nul\r\n\
                 @if not exist \"{}\" exit 3\r\n\
                 @if not \"%no_proxy%\"==\"cdn.example.net,localhost,127.0.0.1\" exit 4\r\n\
                 @if not \"%https_proxy:~0,17%\"==\"http://127.0.0.1:\" exit 5\r\n\
                 @if not \"%~1\"==\"two words\" exit 6\r\n\
                 @if not \"%cd%\\\"==\"%~dp0\" exit 8\r\n\
                 @exit 7\r\n",
                status.display()
            ),
        )
        .unwrap();
        let command = [dir.join("game.cmd").into(), "two words".into()];
        assert_eq!(play_in(&dir, &command), 7);
        assert!(!status.exists(), "the status goes with the game");
        assert_eq!(play_in(&dir, &[]), 2);
        assert_eq!(play_in(&dir, &["no-such-game.exe".into()]), 1);
        assert!(!status.exists());
        let log = std::fs::read_to_string(dir.join("booster.log")).unwrap();
        assert!(log.contains("Game opened with the connection booster"), "{log}");
        assert!(log.contains("0 requests"), "{log}");
        assert!(log.contains("Couldn't open the game"), "{log}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn after_uninstalling_it_only_opens_the_game() {
        let dir = folder("uninstalled");
        std::fs::write(uninstalled_in(&dir), "").unwrap();
        std::fs::write(
            dir.join("game.cmd"),
            "@if defined https_proxy exit 3\r\n@if not \"%~1\"==\"two words\" exit 6\r\n@exit 7\r\n",
        )
        .unwrap();
        assert_eq!(play_in(&dir, &[dir.join("game.cmd").into(), "two words".into()]), 7);
        assert_eq!(play_in(&dir, &[]), 1);
        assert!(!dir.join("booster.log").exists() && !status_in(&dir).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_is_needed_while_steam_has_its_line() {
        let (program, used) = (Path::new(INSTALLED), SystemTime::now());
        let saved = |after, line| account(used, after, line);
        let (ours, copys) = (line_of(&INSTALLED.to_uppercase()), line_of(COPY));
        for (accounts, needed, what) in [
            (vec![saved(60, Some(&ours))], true, "the line is there"),
            (vec![saved(60, None), saved(-900, Some(&ours))], true, "in another account"),
            (vec![saved(-60, None)], true, "Steam hasn't saved since"),
            (vec![saved(60, Some("-windowed"))], false, "another line"),
            (vec![saved(60, Some(&copys))], false, "another program's"),
            (vec![saved(60, None), saved(-900, None)], false, "no line"),
            (vec![], false, "no Steam"),
        ] {
            assert_eq!(on_steam_in(program, Some(used), &accounts), needed, "{what}");
        }
        assert!(!on_steam_in(program, None, &[saved(-60, None)]), "never handed over");
    }

    #[test]
    fn an_old_line_is_told_until_the_new_one_is_handed_over() {
        let (program, now) = (Path::new(INSTALLED), SystemTime::now());
        let saved = |after, line| account(now, after, line);
        let (new, old) = (line_of(&INSTALLED.to_lowercase()), line_of(COPY));
        for (accounts, handed_over, told, what) in [
            (vec![saved(-60, Some(&old))], None, true, "the copy's"),
            (vec![saved(-60, Some(&old))], Some(now), false, "the new one may be there"),
            (vec![saved(60, Some(&old))], Some(now), true, "it isn't"),
            (vec![saved(-60, Some(&new))], None, false, "the new one"),
            (vec![saved(-60, Some(&new)), saved(-900, Some(&old))], None, false, "in an account that isn't in use"),
            (vec![saved(-60, Some("-windowed"))], None, false, "not the booster's"),
            (vec![saved(-60, None)], None, false, "no line"),
            (vec![], None, false, "no Steam"),
        ] {
            assert_eq!(is_old(program, handed_over, &accounts), told, "{what}");
        }
    }

    #[test]
    fn the_copy_follows_newer_versions_only() {
        let dir = folder("copy");
        let (me, copy) = (dir.join("me.exe"), dir.join("sub").join("copy.exe"));
        std::fs::write(&me, "one").unwrap();
        update_copy(&me, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "one");
        let set_age = |p: &Path, age: u64| {
            let f = std::fs::File::options().write(true).open(p).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        std::fs::write(&me, "two").unwrap();
        set_age(&copy, 100);
        update_copy(&me, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "two");
        // An older booster doesn't put its copy over a newer one.
        std::fs::write(&me, "old").unwrap();
        set_age(&me, 500);
        update_copy(&me, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "two");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_copy_is_replaced_even_while_it_runs() {
        let dir = folder("running");
        let (me, copy) = (dir.join("me.exe"), dir.join("copy.exe"));
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
        std::fs::copy(ping, &copy).unwrap();
        let mut running = std::process::Command::new(&copy)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(&me, "new").unwrap();
        assert!(std::fs::write(&copy, "new").is_err(), "it is in use");
        update_copy(&me, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "new");
        assert_eq!(running.try_wait().unwrap(), None, "the old one goes on");
        let files = || std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files(), 3, "set aside");
        running.kill().unwrap();
        running.wait().unwrap();
        // The old one goes when nothing uses it any more.
        wait_until(|| update_copy(&me, &copy).is_ok() && files() == 2);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn wait_until(f: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
