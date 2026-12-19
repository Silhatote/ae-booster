//! The real executable installing and uninstalling itself, in test mode (see `src/test_mode.rs`):
//! everything happens in a folder of its own and under a registry key of its own. No window opens.

#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_ae-booster");
const APP: &str = "AE Booster";
/// What it was called at first.
const FIRST_NAME: &str = "AE Download Booster";
/// The game's folder in a Steam library.
const GAME: &str = r"steamapps\common\ANOTHER EDEN";
/// A "game" that tells whether it was opened through the relay (3) or not (7).
const PLAYED: &str = "@if defined https_proxy exit 3\r\n@exit 7\r\n";
const BOOSTED: Option<i32> = Some(3);
const ONLY_OPENED: Option<i32> = Some(7);

/// A pretend computer, with the game on its Steam.
struct Pc {
    folder: PathBuf,
    /// Windows' permission prompt: the folder takes one, and that is the answer.
    admin: Option<&'static str>,
}

impl Pc {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("ae-booster-pc-{name}-{}", std::process::id()));
        let pc = Self { folder, admin: None };
        put_game(&pc.game());
        std::fs::create_dir_all(pc.path("data")).unwrap();
        pc.settings(r#"{"language": "En"}"#);
        pc
    }

    fn settings(&self, json: &str) {
        std::fs::write(self.path("data").join("settings.json"), json).unwrap();
    }

    fn game(&self) -> PathBuf {
        self.path("steam").join(GAME)
    }

    fn path(&self, inside: &str) -> PathBuf {
        self.folder.join(inside)
    }

    fn command(&self, exe: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(exe);
        c.env("AE_BOOSTER_TEST", &self.folder).env("TEMP", &self.folder).env("TMP", &self.folder);
        c.envs(self.admin.map(|answer| ("AE_BOOSTER_TEST_ADMIN", answer)));
        c
    }

    /// Returns what went wrong.
    fn try_to_install(&self) -> Result<(), String> {
        let out = self.command(EXE).args(["--install", "--quiet"]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        match out.status.code() {
            Some(0) if said.is_empty() => Ok(()),
            Some(1) => Err(said),
            other => panic!("{other:?}: {said}"),
        }
    }

    fn install(&self) {
        assert_eq!(self.try_to_install(), Ok(()));
    }

    fn installed(&self) -> PathBuf {
        self.game().join(APP).join("ae-booster.exe")
    }

    fn shortcut(&self, place: &str) -> PathBuf {
        self.path("shortcuts").join(place).join(format!("{APP}.lnk"))
    }

    /// Does the shortcut open what is in this folder? (It holds it in UTF-16.)
    fn leads_to(&self, place: &str, dir: &Path) -> bool {
        let dir: Vec<u8> = dir.display().to_string().encode_utf16().flat_map(u16::to_le_bytes).collect();
        let link = std::fs::read(self.shortcut(place)).unwrap();
        link.windows(dir.len()).any(|w| w == dir)
    }

    fn key(&self) -> String {
        let id = self.folder.display().to_string().replace('\\', "/");
        format!(r"HKCU\Software\Silhatote\{APP} Test\{id}")
    }

    /// A value of the "Installed apps" entry.
    fn entry(&self, name: &str) -> Option<String> {
        let out = Command::new("reg").args(["query", &self.key(), "/v", name]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let line = text.lines().find(|l| l.trim_start().starts_with(name))?;
        let (_, value) = line.split_once("REG_SZ").or_else(|| line.split_once("REG_DWORD"))?;
        Some(value.trim().into())
    }

    /// Runs the entry's command the way Windows does.
    fn uninstall(&self) {
        let command = self.entry("QuietUninstallString").unwrap();
        let status = self.command("cmd").raw_arg(format!("/d /s /c \"{command}\"")).status();
        assert!(status.unwrap().success());
        // (It goes on from a copy, which is the last one to go.)
        wait_until("the uninstaller", || self.entry("DisplayName").is_none() && self.copies() == 0);
    }

    /// The uninstaller's copies in the temporary folder.
    fn copies(&self) -> usize {
        let files = std::fs::read_dir(&self.folder).unwrap().flatten();
        files.filter(|f| f.file_name().to_string_lossy().ends_with(".exe")).count()
    }

    /// Steam with this in the game's launch options.
    fn steam(&self, line: &str) {
        let dir = self.path("steam").join("userdata").join("1").join("config");
        std::fs::create_dir_all(&dir).unwrap();
        let line = line.replace('\\', r"\\").replace('"', "\\\"");
        let vdf = format!(
            "\"UserLocalConfigStore\"\n{{\n\"apps\"\n{{\n\"1252600\"\n{{\n\"LaunchOptions\"\t\t\"{line}\"\n}}\n}}\n}}\n"
        );
        std::fs::write(dir.join("localconfig.vdf"), vdf).unwrap();
    }

    /// The game's folder in another Steam library, where it isn't yet.
    fn other_library(&self) -> PathBuf {
        let library = self.path("other library (x86) & more");
        let shown = library.display().to_string().replace('\\', r"\\");
        let vdf = format!("\"libraryfolders\"\n{{\n\"1\"\n{{\n\"path\"\t\t\"{shown}\"\n}}\n}}\n");
        std::fs::write(self.path("steam").join(r"steamapps\libraryfolders.vdf"), vdf).unwrap();
        library.join(GAME)
    }

    /// Steam runs this program's line. Returns the "game"'s exit code.
    fn play(&self, program: &Path) -> Option<i32> {
        let game = self.path("game.cmd");
        std::fs::write(&game, PLAYED).unwrap();
        self.command(program).arg("--play").arg(&game).status().unwrap().code()
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = Command::new("reg").args(["delete", &self.key(), "/f"]).output();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// What the booster knows the game by, and something more.
fn put_game(dir: &Path) {
    std::fs::create_dir_all(dir.join(r"manifests\bundled\windows")).unwrap();
    std::fs::write(dir.join(r"manifests\bundled\windows\bundled.manifest"), "{}").unwrap();
    std::fs::write(dir.join("AnotherEden.exe"), "the game").unwrap();
}

/// Steam takes the game to another folder, and leaves in the old one what isn't its own.
fn move_game(from: &Path, to: &Path) {
    std::fs::remove_dir_all(from.join("manifests")).unwrap();
    std::fs::remove_file(from.join("AnotherEden.exe")).unwrap();
    put_game(to);
}

/// The booster's line for the game's launch options.
fn line_of(program: &Path) -> String {
    format!("\"{}\" --play %command%", program.display())
}

/// Everything in a folder, with the files' contents.
fn everything(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            all.extend(everything(&path));
            all.push((path, Vec::new()));
        } else {
            all.push((path.clone(), std::fs::read(path).unwrap()));
        }
    }
    all.sort();
    all
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    std::fs::read(a).unwrap() == std::fs::read(b).unwrap()
}

#[test]
fn installs_into_the_game_folder_and_uninstalls() {
    let pc = Pc::new("simple");
    let game = everything(&pc.game());
    pc.install();
    let exe = pc.installed();
    let dir = exe.parent().unwrap();
    assert!(same_file(&exe, Path::new(EXE)));
    assert!(pc.leads_to("Start Menu", dir) && !pc.shortcut("Desktop").exists());
    let shown = exe.display();
    for (name, value) in [
        ("DisplayName", APP.to_owned()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").into()),
        ("InstallLocation", dir.display().to_string()),
        ("DisplayIcon", format!("{shown},0")),
        ("UninstallString", format!("\"{shown}\" --uninstall")),
        ("NoModify", "0x1".into()),
    ] {
        assert_eq!(pc.entry(name), Some(value), "{name}");
    }

    // Another time, over the one that is there. A shortcut on the desktop is made again.
    std::fs::create_dir_all(pc.shortcut("Desktop").parent().unwrap()).unwrap();
    std::fs::write(pc.shortcut("Desktop"), "an old one").unwrap();
    pc.install();
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    assert!(same_file(&exe, Path::new(EXE)) && pc.leads_to("Desktop", dir));

    pc.uninstall();
    assert!(everything(&pc.game()) == game, "the game's folder is as it was");
    for place in ["Start Menu", "Desktop"] {
        assert!(!pc.shortcut(place).exists(), "{place}");
    }
    assert!(pc.path("data").join("settings.json").is_file(), "the settings stay");
}

#[test]
fn without_the_game_there_is_nowhere_to_install() {
    let pc = Pc::new("no-game");
    std::fs::remove_dir_all(pc.path("steam")).unwrap();
    let before = everything(&pc.folder);
    assert_eq!(pc.try_to_install(), Err("Another Eden wasn't found on this PC.".into()));
    assert!(pc.entry("DisplayName").is_none() && everything(&pc.folder) == before);

    // The folder chosen by hand in the settings will do.
    let game = pc.path("elsewhere");
    put_game(&game);
    pc.settings(&format!(r#"{{"game_dir": "{}"}}"#, game.display().to_string().replace('\\', "/")));
    pc.install();
    assert!(game.join(APP).join("ae-booster.exe").is_file());
    let shown = game.join(APP).display().to_string();
    assert_eq!(pc.entry("InstallLocation"), Some(shown), "with Windows' own separators");
}

/// Installing again after the game went to another library takes the booster along.
#[test]
fn follows_the_game_to_another_library() {
    let pc = Pc::new("moved");
    std::fs::create_dir_all(pc.shortcut("Desktop").parent().unwrap()).unwrap();
    std::fs::write(pc.shortcut("Desktop"), "").unwrap();
    pc.install();
    let old = pc.installed();
    let notes = old.with_file_name("my notes.txt");
    std::fs::write(&notes, "mine").unwrap();

    let library = pc.other_library();
    move_game(&pc.game(), &library);
    pc.install();
    let new = library.join(APP);
    assert!(new.join("ae-booster.exe").is_file());
    assert!(!old.exists() && notes.is_file(), "only the booster's own file goes");
    for place in ["Start Menu", "Desktop"] {
        assert!(pc.leads_to(place, &new) && !pc.leads_to(place, old.parent().unwrap()), "{place}");
    }
    assert_eq!(pc.entry("InstallLocation"), Some(new.display().to_string()));

    pc.uninstall();
    assert!(!new.exists() && !pc.shortcut("Start Menu").exists());
}

/// The game's folder takes administrator rights.
#[test]
fn asks_windows_when_the_folder_is_closed() {
    let mut pc = Pc::new("admin");
    let before = everything(&pc.folder);
    pc.admin = Some("no");
    assert_eq!(pc.try_to_install(), Err("Windows didn't get the administrator permission.".into()));
    assert!(pc.entry("DisplayName").is_none() && everything(&pc.folder) == before);
    pc.admin = Some("yes");
    pc.install();
    assert!(pc.installed().is_file() && pc.shortcut("Start Menu").is_file());
    pc.uninstall();
    assert!(!pc.installed().parent().unwrap().exists());
}

#[test]
fn a_program_that_cannot_be_put_there_is_told() {
    let pc = Pc::new("error");
    std::fs::write(pc.game().join(APP), "a file in its folder's place").unwrap();
    let before = everything(&pc.folder);
    let error = pc.try_to_install().unwrap_err();
    assert!(error.starts_with("Couldn't copy the program: "), "{error}");
    assert!(pc.entry("DisplayName").is_none() && everything(&pc.folder) == before);
}

/// Steam's launch options name the installed program, and uninstalling can't change them: without it
/// the game wouldn't open any more.
#[test]
fn the_game_still_opens_after_uninstalling() {
    let pc = Pc::new("steam");
    let before = everything(&pc.game());
    pc.install();
    let exe = pc.installed();
    pc.steam(&line_of(&exe));
    pc.uninstall();
    assert!(same_file(&exe, Path::new(EXE)) && !pc.shortcut("Start Menu").exists());
    assert_eq!(pc.play(&exe), ONLY_OPENED);
    assert!(!pc.path("data").join("booster.log").exists());

    // Installed again, it is the whole booster again.
    pc.install();
    assert_eq!(pc.play(&exe), BOOSTED);
    pc.uninstall();

    // The line goes while the game is open: that was the last time.
    let mut play = pc.command(&exe);
    play.args(["--play", "ping", "-n", "4", "127.0.0.1"]).stdout(std::process::Stdio::null());
    let mut game = play.spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    pc.steam("-windowed");
    assert!(game.wait().unwrap().success());
    wait_until("the program", || everything(&pc.game()) == before);
    wait_until("its notes", || !["uninstalled", "last-use"].iter().any(|f| pc.path("data").join(f).exists()));
}

/// Before it was installed, the booster left a copy of itself for Steam. It goes with its line.
#[test]
fn the_copy_from_before_goes_with_its_line() {
    let pc = Pc::new("copy");
    let (exe, copy) = (pc.installed(), pc.path("data").join("ae-booster.exe"));
    std::fs::write(&copy, "an older version").unwrap();
    pc.steam(&line_of(&copy));
    pc.install();
    assert!(same_file(&copy, Path::new(EXE)), "Steam still runs it");
    assert_eq!(pc.play(&copy), BOOSTED);
    pc.steam(&line_of(&exe));
    assert_eq!(pc.play(&exe), BOOSTED);
    assert!(exe.is_file() && !copy.exists(), "Steam runs the installed one now");

    // Uninstalled with the copy's line still on Steam: that is the one that stays.
    std::fs::copy(EXE, &copy).unwrap();
    pc.steam(&line_of(&copy));
    pc.uninstall();
    assert!(copy.is_file() && !exe.parent().unwrap().exists());
    assert_eq!(pc.play(&copy), ONLY_OPENED);

    // And with no line at all, nothing does.
    pc.install();
    for file in ["settings.json", "booster.log"] {
        std::fs::remove_file(pc.path("data").join(file)).unwrap();
    }
    pc.steam("-windowed");
    pc.uninstall();
    assert!(!pc.path("data").exists() && !exe.parent().unwrap().exists());
}

/// The game went to another library, and Steam still opens it through the program in the old folder.
#[test]
fn the_program_in_the_old_folder_goes_with_its_line() {
    let pc = Pc::new("moved-line");
    let library = pc.other_library();
    let (old, new) = (pc.installed(), library.join(APP).join("ae-booster.exe"));
    pc.install();
    pc.steam(&line_of(&old));
    move_game(&pc.game(), &library);
    pc.install();
    assert!(old.is_file() && new.is_file());
    assert_eq!(pc.play(&old), BOOSTED);
    pc.steam(&line_of(&new));
    assert_eq!(pc.play(&new), BOOSTED);
    assert!(new.is_file() && !old.parent().unwrap().exists());

    // The game comes back, and goes again: what is installed isn't taken for what stayed behind.
    move_game(&library, &pc.game());
    pc.install();
    assert!(old.is_file() && new.is_file(), "Steam still runs the other one");
    pc.steam(&line_of(&new));
    move_game(&pc.game(), &library);
    pc.install();
    assert!(new.is_file() && !old.exists());
    pc.steam("-windowed");
    pc.install();
    assert!(new.is_file());
}

/// The booster had another name at first, and so had its folder and its shortcuts.
#[test]
fn an_installation_with_the_first_name_becomes_this_one() {
    let pc = Pc::new("renamed");
    pc.install();
    let new = pc.installed();
    let (dir, old_dir) = (new.parent().unwrap(), pc.game().join(FIRST_NAME));
    let old = old_dir.join("ae-booster.exe");
    let old_shortcut = |place: &str| pc.shortcut(place).with_file_name(format!("{FIRST_NAME}.lnk"));
    std::fs::rename(dir, &old_dir).unwrap();
    std::fs::rename(pc.shortcut("Start Menu"), old_shortcut("Start Menu")).unwrap();
    std::fs::create_dir_all(old_shortcut("Desktop").parent().unwrap()).unwrap();
    std::fs::write(old_shortcut("Desktop"), "an old one").unwrap();
    let place = old_dir.display().to_string();
    let written = Command::new("reg").args(["add", &pc.key(), "/v", "InstallLocation", "/d", &place, "/f"]).output();
    assert!(written.unwrap().status.success());
    pc.steam(&line_of(&old));

    pc.install();
    assert_eq!(pc.entry("InstallLocation"), Some(dir.display().to_string()));
    for place in ["Start Menu", "Desktop"] {
        assert!(pc.leads_to(place, dir) && !old_shortcut(place).exists(), "{place}");
    }
    assert!(old.is_file(), "Steam still opens the game through it");
    assert_eq!(pc.play(&old), BOOSTED);
    pc.steam(&line_of(&new));
    assert_eq!(pc.play(&new), BOOSTED);
    assert!(new.is_file() && !old_dir.exists());
}
