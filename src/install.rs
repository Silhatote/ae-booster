//! Installing, updating and uninstalling, done by the booster itself: there is no separate
//! installer program.
//!
//! There is one way to install it: into the game's folder, for whoever opens the installer (their
//! Start menu, and their "Installed apps" entry in HKEY_CURRENT_USER). It gets an "AE Booster"
//! folder of its own in there, so it neither mixes with the game's files nor loads the game's
//! libraries (Windows looks for them beside the program first).
//!
//! Where it went is in the "Installed apps" entry: updates and the uninstaller read it there, and
//! installing again after the game went to another Steam library takes the booster along.
//! Uninstalling deletes only the booster's own files, and the folder only if that leaves it empty.
//! While Steam opens the game through the program (see [`play`]), that file stays.
//!
//! Anyone can write in the folders of Steam's games, so this takes no administrator rights. If the
//! game's is closed to the user all the same, a second copy of this executable, started through
//! Windows' permission prompt, puts the program there or deletes it ([`Job`]), and nothing else: the
//! shortcuts, the entry and the settings stay the user's.
//!
//! The same executable has these faces:
//! - with "setup" in its name (the download, `AE-Booster-<version>-Setup.exe`) or with
//!   `--install`: the installer's window, or none with `--quiet`;
//! - `--uninstall` (what Windows runs): the uninstaller's window, or none with `--quiet`. It runs
//!   from a copy in the temporary folder, to be able to delete the program's;
//! - `--put-program <folder>`, `--remove-program <folder>`: that second copy, without a window;
//! - `--apply-update`: an update that the booster downloaded. It waits for the window to close,
//!   takes the installed program's place and opens it again;
//! - anything else: the booster.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};

use crate::engine::log::app_dir;
use crate::engine::{game, sys};
use crate::play::{self, Leftover};
use crate::settings::{self, Settings};
use crate::updater::VERSION;
use crate::{i18n, single_instance, test_mode};

pub const APP_NAME: &str = "AE Booster";
/// What it was called at first. An installation from then becomes this one: its shortcuts give their
/// places to the new ones, and its folder is like the one of a game that went to another.
const FIRST_NAME: &str = "AE Download Booster";
pub const EXE_NAME: &str = "ae-booster.exe";
const PUBLISHER: &str = "Oz Vessalius (@Silhatote)";
const URL: &str = "https://github.com/Silhatote";
/// (Nobody sees this name. With another one, an installation from before would stay in the list.)
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\AEDownloadBooster";
const TEST_KEY: &str = r"Software\Silhatote\AE Booster Test";
/// The entry's values with the folder of the program, and the one that it had to stay in too when
/// the game went to another.
const LOCATION: &str = "InstallLocation";
const PREVIOUS: &str = "PreviousLocation";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Mode {
    Booster,
    Install { quiet: bool },
    Uninstall { quiet: bool },
    /// With administrator rights, in this folder.
    Job(Job, PathBuf),
    ApplyUpdate,
}

/// Which face to show, from the command line and the executable's name.
pub fn mode() -> Mode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    mode_for(&args, std::env::current_exe().ok().as_deref())
}

fn mode_for(args: &[String], exe: Option<&Path>) -> Mode {
    let position = |flag: &str| args.iter().position(|a| a == flag);
    let has = |flag: &str| position(flag).is_some();
    for job in [Job::Put, Job::Remove] {
        if let Some(dir) = position(job.flag()).and_then(|at| args.get(at + 1)) {
            return Mode::Job(job, dir.into());
        }
    }
    let quiet = has("--quiet");
    if has("--apply-update") {
        return Mode::ApplyUpdate;
    }
    if has("--uninstall") {
        return Mode::Uninstall { quiet };
    }
    let named_setup = exe
        .and_then(Path::file_stem)
        .is_some_and(|s| s.to_string_lossy().to_lowercase().contains("setup"));
    if has("--install") || named_setup {
        Mode::Install { quiet }
    } else {
        Mode::Booster
    }
}

/// What the work goes through, for the progress bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Closing the booster's window, if it is open.
    Closing,
    /// Copying or deleting the program.
    Files,
    Shortcuts,
    /// The "Installed apps" entry.
    Registry,
    /// What is the user's own: the settings, and what Steam still opens the game through.
    User,
}

impl Step {
    const ALL: [Step; 5] = [Step::Closing, Step::Files, Step::Shortcuts, Step::Registry, Step::User];

    /// How far along it is (0 to 1).
    pub fn progress(self) -> f32 {
        let at = Step::ALL.iter().position(|s| *s == self).unwrap_or(0);
        (at + 1) as f32 / (Step::ALL.len() + 1) as f32
    }
}

// ---------------------------------------------------------------------------------------
// Places.

/// One of Windows' own folders, wherever the user or Windows put it.
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the path Windows returns is copied and freed here, once.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(PathBuf::from)
    }
}

/// Where the booster goes: a folder of its own inside the game's. `None`: the game wasn't found.
pub fn program_dir() -> Option<PathBuf> {
    // (With Windows' own separators, whichever the settings have.)
    let game: PathBuf = game_dir()?.components().collect();
    Some(game.join(APP_NAME))
}

/// The game's folder, looked for as the booster does: the one chosen in its settings, the one of
/// the game that is open, or the one in Steam's libraries.
fn game_dir() -> Option<PathBuf> {
    Settings::load()
        .game_dir
        .filter(|dir| game::is_game_dir(dir))
        .or_else(|| open_game().filter(|dir| game::is_game_dir(dir)))
        .or_else(game::find_installed)
}

/// (The tests have a Steam of their own, and leave the real game alone.)
fn open_game() -> Option<PathBuf> {
    if test_mode::folder().is_some() {
        return None;
    }
    sys::find_process(game::EXE)?.exe?.parent().map(Path::to_path_buf)
}

fn no_game() -> String {
    tr!("O Another Eden não foi encontrado neste PC.", "Another Eden wasn't found on this PC.").into()
}

#[derive(Clone, Copy)]
enum Place {
    StartMenu,
    Desktop,
}

/// The user's own shortcut.
fn shortcut(place: Place) -> Option<PathBuf> {
    shortcut_called(APP_NAME, place)
}

fn shortcut_called(name: &str, place: Place) -> Option<PathBuf> {
    let dir = match (test_mode::folder(), place) {
        (Some(test), Place::StartMenu) => Some(test.join("shortcuts").join("Start Menu")),
        (Some(test), Place::Desktop) => Some(test.join("shortcuts").join("Desktop")),
        (None, Place::StartMenu) => known_folder(&FOLDERID_Programs),
        (None, Place::Desktop) => known_folder(&FOLDERID_Desktop),
    };
    dir.map(|d| d.join(format!("{name}.lnk")))
}

/// Is there a shortcut on the desktop?
pub fn on_desktop() -> bool {
    has_shortcut(Place::Desktop)
}

fn has_shortcut(place: Place) -> bool {
    let links = [APP_NAME, FIRST_NAME].map(|name| shortcut_called(name, place));
    links.into_iter().flatten().any(|link| link.is_file())
}

/// The "Installed apps" entry.
fn entry() -> String {
    match test_mode::folder() {
        Some(test) => format!(r"{TEST_KEY}\{}", test_mode::folder_id(&test)),
        None => UNINSTALL_KEY.into(),
    }
}

fn folder_in_entry(name: &str) -> Option<PathBuf> {
    reg::read(&entry(), name)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

/// Where the entry says that the program is.
fn registered_dir() -> Option<PathBuf> {
    folder_in_entry(LOCATION)
}

/// The installed program.
pub fn installed_program() -> Option<PathBuf> {
    registered_dir().map(|dir| dir.join(EXE_NAME)).filter(|exe| exe.is_file())
}

/// The version that is installed.
pub fn installed_version() -> Option<String> {
    installed_program()?;
    Some(reg::read(&entry(), "DisplayVersion").unwrap_or_default())
}

/// Is this process the installed program?
pub fn runs_installed() -> bool {
    std::env::current_exe().is_ok_and(|me| installed_program().is_some_and(|p| same(&me, &p)))
}

/// The other folders where there may be a program that Steam opens the game through: the one where
/// the game was before, and the user's own, with the copy of a booster that wasn't installed.
fn earlier_dirs() -> impl Iterator<Item = PathBuf> {
    let now = registered_dir();
    // (The game may be back where it was.)
    let previous = folder_in_entry(PREVIOUS).filter(|dir| !now.is_some_and(|now| same(&now, dir)));
    [previous, Some(app_dir())].into_iter().flatten()
}

/// Every folder with a program of the booster's: what uninstalling empties.
pub fn program_dirs() -> Vec<PathBuf> {
    let earlier = earlier_dirs().filter(|dir| dir.join(EXE_NAME).is_file());
    registered_dir().into_iter().chain(earlier).collect()
}

/// Why the programs in these folders have to stay.
pub fn needed(dirs: &[PathBuf]) -> Leftover {
    let reasons = dirs.iter().map(|dir| play::needed(&dir.join(EXE_NAME)));
    reasons.max().unwrap_or(Leftover::Nothing)
}

/// The same file or folder, whichever way it is written.
pub fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The folder, or the nearest one above it that exists.
fn existing(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| d.is_dir())
}

/// Does writing there take administrator rights?
pub fn needs_admin(dir: &Path) -> bool {
    !writable(dir) || test_mode::needs_admin()
}

/// Can this user create files and folders there? It asks Windows for the right and doesn't use it:
/// nothing is written in the game's folder just to find out.
fn writable(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    };
    existing(dir).is_some_and(|dir| {
        std::fs::OpenOptions::new()
            .access_mode((FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY).0)
            // (Windows opens a folder only with this.)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(dir)
            .is_ok()
    })
}

/// Is the program running? (Windows lets nobody write in it then. Nothing is written here.)
pub fn in_use(exe: &Path) -> bool {
    use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;
    let opened = std::fs::OpenOptions::new().write(true).open(exe);
    opened.is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32))
}

/// The free space on the folder's drive.
pub fn free_space(dir: &Path) -> Option<u64> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let dir = HSTRING::from(existing(dir)?.as_os_str());
    let mut free = 0;
    // SAFETY: the string and the number live through the call.
    unsafe { GetDiskFreeSpaceExW(&dir, Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// The room that the program takes: this executable.
pub fn needed_space() -> u64 {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map_or(0, |m| m.len())
}

// ---------------------------------------------------------------------------------------
// Replacing the program.

/// Puts a copy of `program` where `target` is, even while `target` runs: Windows lets a running
/// program be renamed, though not written over or deleted.
pub fn put_copy(program: &Path, target: &Path) -> std::io::Result<()> {
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = target.with_extension("exe.new");
    let result = std::fs::copy(program, &new).and_then(|_| swap_in(&new, target));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn swap_in(new: &Path, target: &Path) -> std::io::Result<()> {
    let mut old = target.with_extension("exe.old");
    if std::fs::remove_file(&old).is_err() && old.exists() {
        // (The one set aside before is still running.)
        old = target.with_extension(format!("exe.{}.old", now_ms()));
    }
    let had_target = target.exists();
    if had_target {
        std::fs::rename(target, &old)?;
    }
    if let Err(e) = std::fs::rename(new, target) {
        if had_target {
            let _ = std::fs::rename(&old, target);
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Deletes the programs that updates set aside beside `exe` (the ones that don't run any more).
pub fn remove_set_aside(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else {
        return;
    };
    let prefix = format!("{}.", name.to_string_lossy());
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".old") {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// When the booster's window opens, and when Steam opens the game: what nothing uses any more goes.
/// That is the program that an update replaced and, once the booster is installed, the ones that
/// Steam opened the game through before.
pub fn tidy_up() {
    if let Ok(me) = std::env::current_exe() {
        remove_set_aside(&me);
    }
    if installed_program().is_none() {
        return;
    }
    for dir in earlier_dirs() {
        let exe = dir.join(EXE_NAME);
        // (Without asking anybody for rights, and without waiting.)
        let gone = || std::fs::remove_file(&exe).is_ok() || !exe.exists();
        if play::needed(&exe) == Leftover::Nothing && gone() {
            let _ = remove_program(&dir);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Installing, updating and uninstalling.

/// Installs into the game's folder, with a shortcut on the desktop or not or, if it isn't told, as it
/// was. `window` is the one that Windows' permission prompt belongs to, if there has to be one.
pub fn install(
    desktop: Option<bool>,
    window: Option<isize>,
    mut step: impl FnMut(Step),
) -> Result<(), String> {
    let dir = program_dir().ok_or_else(no_game)?;
    step(Step::Closing);
    single_instance::close_open(Duration::from_secs(10));
    write_program(&dir, desktop, window, &mut step)?;
    step(Step::User);
    tidy_up();
    // (If that doesn't work, the one that was there still opens the game.)
    let _ = play::renew_copy();
    Ok(())
}

/// The program, its shortcuts and its entry.
fn write_program(
    dir: &Path,
    desktop: Option<bool>,
    window: Option<isize>,
    step: &mut dyn FnMut(Step),
) -> Result<(), String> {
    // (Where it was until now.)
    let previous = registered_dir();
    step(Step::Files);
    Job::Put.carry_out(dir, window)?;

    step(Step::Shortcuts);
    let target = dir.join(EXE_NAME);
    for (place, wanted) in [(Place::StartMenu, Some(true)), (Place::Desktop, desktop)] {
        let Some(link) = shortcut(place) else {
            continue;
        };
        // (One that stays is made again too: the program may have moved to another folder.)
        if wanted.unwrap_or_else(|| has_shortcut(place)) {
            create_shortcut(&link, &target).map_err(|e| {
                format!("{}: {e}", tr!("Não deu para criar o atalho", "Couldn't create the shortcut"))
            })?;
        } else {
            let _ = std::fs::remove_file(link);
        }
        if let Some(first) = shortcut_called(FIRST_NAME, place) {
            let _ = std::fs::remove_file(first);
        }
    }

    step(Step::Registry);
    register(dir, &target).map_err(|e| {
        format!("{}: {e}", tr!("Não deu para registrar no Windows", "Couldn't register with Windows"))
    })?;
    // The game went to another folder: the program in the old one goes too, now or (see [`tidy_up`])
    // when Steam doesn't open the game through it any more.
    if let Some(old) = previous.filter(|old| !same(old, dir)) {
        if !matches!(retire(&old, window), Ok(Leftover::Nothing)) {
            let _ = reg::write(&entry(), &[(PREVIOUS, reg::Value::Text(old.display().to_string()))]);
        }
    }
    Ok(())
}

/// The "Installed apps" entry.
fn register(dir: &Path, exe: &Path) -> Result<(), String> {
    use reg::Value::{Number, Text};
    let size = std::fs::metadata(exe).map_or(0, |m| m.len());
    let exe = exe.display();
    let uninstall = format!("\"{exe}\" --uninstall");
    reg::write(
        &entry(),
        &[
            ("DisplayName", Text(APP_NAME.into())),
            ("DisplayVersion", Text(VERSION.into())),
            ("Publisher", Text(PUBLISHER.into())),
            ("DisplayIcon", Text(format!("{exe},0"))),
            (LOCATION, Text(dir.display().to_string())),
            ("QuietUninstallString", Text(format!("{uninstall} --quiet"))),
            ("UninstallString", Text(uninstall)),
            ("URLInfoAbout", Text(URL.into())),
            ("NoModify", Number(1)),
            ("NoRepair", Number(1)),
            ("EstimatedSize", Number((size / 1024) as u32)),
        ],
    )
}

/// Deletes the program in this folder, unless the game needs it.
fn retire(dir: &Path, window: Option<isize>) -> Result<Leftover, String> {
    let exe = dir.join(EXE_NAME);
    remove_set_aside(&exe);
    if play::needed(&exe) == Leftover::Line {
        return Ok(Leftover::Line);
    }
    if std::env::current_exe().is_ok_and(|me| same(&me, &exe)) {
        // (Started from the program's folder, when the temporary copy couldn't be made.)
        delete_after_exit(&[exe], &[dir.into()]);
        return Ok(Leftover::Nothing);
    }
    match Job::Remove.carry_out(dir, window) {
        Err(_) if in_use(&exe) => Ok(Leftover::Game),
        done => done.map(|()| Leftover::Nothing),
    }
}

/// Uninstalls, from all of these folders (see [`program_dirs`]). Returns what had to stay for the
/// game to open. Once nothing has to, doing it again finishes the work.
pub fn uninstall(
    dirs: &[PathBuf],
    delete_settings: bool,
    window: Option<isize>,
    mut step: impl FnMut(Step),
) -> Result<Leftover, String> {
    step(Step::Closing);
    single_instance::close_open(Duration::from_secs(10));

    // (The program goes first: if it can't, the entry is still there to try again.)
    step(Step::Files);
    let mut leftover = Leftover::Nothing;
    for dir in dirs {
        leftover = leftover.max(retire(dir, window)?);
    }
    step(Step::Shortcuts);
    for link in [Place::StartMenu, Place::Desktop].into_iter().filter_map(shortcut) {
        let _ = std::fs::remove_file(link);
    }
    step(Step::Registry);
    reg::delete(&entry());

    step(Step::User);
    play::uninstalled(leftover);
    if delete_settings {
        settings::delete_all();
    }
    Ok(leftover)
}

/// `--install --quiet`: without a window. Returns the exit code.
pub fn quiet_install() -> i32 {
    quietly(|| install(None, None, |_| {}))
}

/// `--uninstall --quiet`: without a window. The settings stay. Returns the exit code.
pub fn quiet_uninstall() -> i32 {
    let code = quietly(|| uninstall(&program_dirs(), false, None, |_| {}));
    finish_temp_copy();
    code
}

fn quietly<T>(work: impl FnOnce() -> Result<T, String>) -> i32 {
    i18n::set_language(Settings::load().language);
    match work() {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Hands an update to the copy that was downloaded; the window must close right after.
pub fn hand_over(update: &Path) -> std::io::Result<()> {
    Command::new(update)
        .arg("--apply-update")
        .current_dir(std::env::temp_dir())
        .spawn()
        .map(drop)
}

/// `--apply-update`: the downloaded copy waits for the window to close, takes the installed
/// program's place and opens it again (the old one, if it couldn't).
pub fn apply_update() {
    single_instance::close_open(Duration::from_secs(15));
    if let Some(dir) = registered_dir() {
        if let Err(e) = write_program(&dir, None, None, &mut |_| {}) {
            eprintln!("{e}");
        }
    }
    let _ = open_installed();
    if let Ok(me) = std::env::current_exe() {
        delete_after_exit(&[me], &[]);
    }
}

/// Opens the installed booster.
pub fn open_installed() -> std::io::Result<()> {
    let dir = registered_dir().ok_or(std::io::ErrorKind::NotFound)?;
    Command::new(dir.join(EXE_NAME))
        .arg("--replace")
        .current_dir(&dir)
        .spawn()
        .map(drop)
}

// ---------------------------------------------------------------------------------------
// The uninstaller's copy in the temporary folder.

const TEMP_COPY: &str = "--temp-copy";

/// Nothing can delete the program it runs from. An uninstaller started from a program's folder
/// copies itself to the temporary folder and goes on from there: `true`, and this process should
/// end.
pub fn relaunch_from_temp() -> bool {
    if is_temp_copy() || !runs_installed() {
        return false;
    }
    let temp = std::env::temp_dir();
    let copy = temp.join(format!("ae-booster-uninstall-{}.exe", std::process::id()));
    std::env::current_exe().is_ok_and(|me| {
        std::fs::copy(me, &copy).is_ok()
            && Command::new(&copy)
                .args(std::env::args_os().skip(1))
                .arg(TEMP_COPY)
                .current_dir(temp)
                .spawn()
                .is_ok()
    })
}

fn is_temp_copy() -> bool {
    std::env::args_os().any(|a| a == TEMP_COPY)
}

/// The copy deletes itself on the way out.
pub fn finish_temp_copy() {
    if let (true, Ok(me)) = (is_temp_copy(), std::env::current_exe()) {
        delete_after_exit(&[me], &[]);
    }
}

/// Deletes these files, and then these folders if nothing else is in them, a couple of seconds from
/// now, when this process is gone.
pub fn delete_after_exit(files: &[PathBuf], folders: &[PathBuf]) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let files: String = files.iter().map(|f| format!(" \"{}\"", f.display())).collect();
    let folders: String = folders.iter().map(|f| format!(" & rmdir \"{}\"", f.display())).collect();
    let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
    let _ = Command::new(shell)
        .raw_arg(format!("/d /c ping 127.0.0.1 -n 3 >nul & del /f /q{files}{folders}"))
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

// ---------------------------------------------------------------------------------------
// In the program's folder.

/// What there is to do there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Job {
    /// Put this program in it.
    Put,
    /// Delete the booster's files, and the folder if that leaves it empty.
    Remove,
}

impl Job {
    fn flag(self) -> &'static str {
        match self {
            Job::Put => "--put-program",
            Job::Remove => "--remove-program",
        }
    }

    /// Does it or, if this user can't write there, has a second copy do it with administrator
    /// rights, for which Windows asks in front of `window`.
    fn carry_out(self, dir: &Path, window: Option<isize>) -> Result<(), String> {
        if self == Job::Remove && !dir.is_dir() {
            return Ok(());
        }
        let code = if needs_admin(dir) {
            self.run_as_admin(dir, window)?
        } else {
            self.run(dir)
        };
        if code == 0 {
            return Ok(());
        }
        let what = match self {
            Job::Put => tr!("Não deu para copiar o programa", "Couldn't copy the program"),
            Job::Remove => tr!("Não deu para apagar o programa", "Couldn't delete the program"),
        };
        Err(format!("{what}: {}", std::io::Error::from_raw_os_error(code)))
    }

    /// Returns Windows' number for what went wrong, or 0.
    fn run(self, dir: &Path) -> i32 {
        use windows::Win32::Foundation::ERROR_CAN_NOT_COMPLETE;
        let result = match self {
            Job::Put => put_program(dir),
            Job::Remove => remove_program(dir),
        };
        match result {
            Ok(()) => 0,
            Err(e) => e.raw_os_error().unwrap_or(ERROR_CAN_NOT_COMPLETE.0 as i32),
        }
    }

    fn run_as_admin(self, dir: &Path, window: Option<isize>) -> Result<i32, String> {
        use windows::core::{w, HSTRING, PCWSTR};
        use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND};
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        let refused = tr!(
            "O Windows não recebeu a permissão de administrador.",
            "Windows didn't get the administrator permission."
        );
        // (In the tests the prompt never opens: they tell the answer, and "yes" gives no rights.)
        let verb = match test_mode::admin_answer() {
            None => w!("runas"),
            Some(true) => w!("open"),
            Some(false) => return Err(refused.into()),
        };
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let file = HSTRING::from(me.as_os_str());
        let args = HSTRING::from(format!("{} {}", self.flag(), quote(&dir.display().to_string())));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: HWND(window.unwrap_or_default() as *mut _),
            lpVerb: verb,
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            ..Default::default()
        };
        let mut code = 0;
        // SAFETY: COM is started on this thread, as the call asks for; `info` and the strings it
        // points to live until it returns; the process is closed once, here.
        let done = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            ShellExecuteExW(&mut info).and_then(|_| {
                WaitForSingleObject(info.hProcess, INFINITE);
                let read = GetExitCodeProcess(info.hProcess, &mut code);
                let _ = CloseHandle(info.hProcess);
                read
            })
        };
        match done {
            Ok(()) => Ok(code as i32),
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err(refused.into()),
            Err(e) => Err(e.message()),
        }
    }
}

/// `--put-program`, `--remove-program`: the second copy. Returns the exit code.
pub fn do_job(job: Job, dir: &Path) -> i32 {
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // Windows' files come only from Windows' folder: this may be running as administrator from one
    // where anything could have been downloaded. SAFETY: a flag and no pointers.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
    job.run(dir)
}

fn put_program(dir: &Path) -> std::io::Result<()> {
    let (me, target) = (std::env::current_exe()?, dir.join(EXE_NAME));
    if !same(&me, &target) {
        put_copy(&me, &target)?;
    }
    remove_set_aside(&target);
    Ok(())
}

fn remove_program(dir: &Path) -> std::io::Result<()> {
    let exe = dir.join(EXE_NAME);
    // (A booster that is closing holds its file for a moment longer.)
    for tries_left in (0..25).rev() {
        match std::fs::remove_file(&exe) {
            Err(e) if exe.exists() => {
                if tries_left == 0 {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            _ => break,
        }
    }
    remove_set_aside(&exe);
    let _ = std::fs::remove_file(exe.with_extension("exe.new"));
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Windows.

/// One argument of a command line, as Windows programs read them.
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.into();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            // A quote, and the backslashes before it, are escaped.
            '"' => {
                out.push_str(&"\\".repeat(slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(c);
    }
    // (So are the ones before the closing quote.)
    out.push_str(&"\\".repeat(slashes));
    out.push('"');
    out
}

/// Creates or replaces a `.lnk` to the program, with its icon.
fn create_shortcut(link: &Path, target: &Path) -> Result<(), String> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let path = HSTRING::from(target.as_os_str());
    let folder = HSTRING::from(target.parent().unwrap_or(target).as_os_str());
    let about = HSTRING::from(tr!("Para Another Eden na Steam", "For Another Eden on Steam"));
    // SAFETY: COM calls on this thread, where it is started; the strings live through them.
    let create = || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&path)?;
        shell.SetWorkingDirectory(&folder)?;
        shell.SetIconLocation(&path, 0)?;
        shell.SetDescription(&about)?;
        shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
    };
    create().map_err(|e| e.message())
}

/// The user's own part of the registry.
mod reg {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    };

    pub enum Value {
        Text(String),
        Number(u32),
    }

    fn check(result: WIN32_ERROR) -> Result<(), String> {
        result.ok().map_err(|e| e.message())
    }

    pub fn write(path: &str, values: &[(&str, Value)]) -> Result<(), String> {
        let mut key = HKEY::default();
        // SAFETY: the strings and the key live through the call.
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        })?;
        let written = values.iter().try_for_each(|(name, value)| {
            let (kind, data): (_, Vec<u8>) = match value {
                Value::Text(s) => (REG_SZ, s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()),
                Value::Number(n) => (REG_DWORD, n.to_le_bytes().into()),
            };
            // SAFETY: the key is open, and the string and the data live through the call.
            check(unsafe { RegSetValueExW(key, &HSTRING::from(*name), None, kind, Some(&data)) })
        });
        // SAFETY: opened above, closed once.
        unsafe {
            let _ = RegCloseKey(key);
        }
        written
    }

    pub fn read(path: &str, name: &str) -> Option<String> {
        let mut text = [0u16; 1024];
        let mut size = std::mem::size_of_val(&text) as u32;
        // SAFETY: the size passed is the buffer's, in bytes.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(text.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        // (The size counts the zero at the end.)
        let len = (size as usize / 2).saturating_sub(1);
        (result == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..len]))
    }

    /// Deletes a key and everything in it.
    pub fn delete(path: &str) {
        // SAFETY: the string lives through the call.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode_of(exe: &str, args: &str) -> Mode {
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        mode_for(&args, Some(Path::new(exe)))
    }

    #[test]
    fn picks_the_face() {
        let app = r"C:\x\ae-booster.exe";
        let setup = r"C:\Downloads\AE-Booster-0.1.0-Setup (1).exe";
        assert_eq!(mode_of(app, ""), Mode::Booster);
        assert_eq!(mode_of(app, "--replace"), Mode::Booster);
        assert_eq!(mode_of(setup, ""), Mode::Install { quiet: false });
        assert_eq!(mode_of(app, "--install"), Mode::Install { quiet: false });
        assert_eq!(mode_of(app, "--install --quiet"), Mode::Install { quiet: true });
        assert_eq!(mode_of(app, "--uninstall"), Mode::Uninstall { quiet: false });
        assert_eq!(mode_of(setup, "--uninstall --quiet --temp-copy"), Mode::Uninstall { quiet: true });
        assert_eq!(mode_of(setup, r"--put-program D:\AEB"), Mode::Job(Job::Put, r"D:\AEB".into()));
        assert_eq!(mode_of(app, r"--remove-program D:\AEB"), Mode::Job(Job::Remove, r"D:\AEB".into()));
        assert_eq!(mode_of(app, "--put-program"), Mode::Booster, "without the folder");
        assert_eq!(mode_of(setup, "--apply-update"), Mode::ApplyUpdate);
    }

    #[test]
    fn steps_move_forward() {
        let progress = Step::ALL.map(Step::progress);
        assert!(progress.is_sorted() && progress[0] > 0.0 && progress[4] < 1.0, "{progress:?}");
    }

    #[test]
    fn windows_folders_are_there() {
        for place in [Place::StartMenu, Place::Desktop] {
            let link = shortcut(place).unwrap();
            assert!(link.parent().unwrap().is_dir(), "{}", link.display());
        }
    }

    /// Windows is asked for the rights, and the folder stays as it was.
    #[test]
    fn knows_where_this_user_can_write() {
        let dir = std::env::temp_dir().join(format!("ae-booster-rights-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let there_yet = dir.join("not").join("there yet");
        assert!(writable(&dir) && writable(&there_yet));
        // (Everyone is denied new files and folders in it, whoever runs the test.)
        let icacls = |args: &[&str]| Command::new("icacls").arg(&dir).args(args).output().unwrap().status;
        assert!(icacls(&["/deny", "*S-1-1-0:(WD,AD)"]).success());
        let denied = !writable(&dir) && !writable(&there_yet);
        assert!(icacls(&["/remove:d", "*S-1-1-0"]).success());
        assert!(denied && writable(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }

    /// (Or installing again would delete the program it has just put there.)
    #[test]
    fn a_folder_is_the_same_however_it_is_written() {
        let dir = std::env::temp_dir();
        let shown = dir.display().to_string();
        for other_way in [shown.to_uppercase(), shown.replace('\\', "/"), format!("{shown}\\.")] {
            assert!(same(&dir, Path::new(&other_way)), "{other_way}");
        }
        assert!(!same(&dir, dir.parent().unwrap()));
    }

    #[test]
    fn knows_a_running_program() {
        let dir = std::env::temp_dir().join(format!("ae-booster-in-use-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(EXE_NAME);
        assert!(!in_use(&exe), "not there");
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
        std::fs::copy(ping, &exe).unwrap();
        let before = std::fs::read(&exe).unwrap();
        assert!(!in_use(&exe), "not running");
        let mut running = Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(in_use(&exe));
        running.kill().unwrap();
        running.wait().unwrap();
        for _ in 0..50 {
            if !in_use(&exe) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!in_use(&exe) && std::fs::read(&exe).unwrap() == before, "and nothing was written");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Only the booster's files go, and the folder only when nothing else is in it.
    #[test]
    fn uninstalling_leaves_other_files_alone() {
        let dir = std::env::temp_dir().join(format!("ae-booster-remove-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(writable(&dir.join("not").join("there yet")));
        assert!(free_space(&dir.join("not").join("there yet")).unwrap() > 0);
        let ours = [EXE_NAME, "ae-booster.exe.old", "ae-booster.exe.12.old", "ae-booster.exe.new"];
        for name in ours.iter().chain(&["my notes.txt"]) {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        remove_program(&dir).unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["my notes.txt"]);
        std::fs::remove_file(dir.join("my notes.txt")).unwrap();
        remove_program(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_running_program_is_replaced() {
        let dir = std::env::temp_dir().join(format!("ae-booster-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (target, new) = (dir.join(EXE_NAME), dir.join("ae-booster.exe.new"));
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
        std::fs::copy(&ping, &target).unwrap();
        let run = || {
            Command::new(&target)
                .args(["-n", "30", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut running = vec![run()];
        // Twice: the first one set aside is still running.
        put_copy(&ping, &target).unwrap();
        running.push(run());
        let program = dir.join("program");
        std::fs::write(&program, "new").unwrap();
        put_copy(&program, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(put_copy(&dir.join("not there"), &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(!new.exists());
        std::fs::remove_file(&program).unwrap();
        for mut p in running {
            assert_eq!(p.try_wait().unwrap(), None, "the old ones go on");
            p.kill().unwrap();
            p.wait().unwrap();
        }
        // They go once nothing runs them.
        let files = || std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files(), 3);
        for _ in 0..50 {
            remove_set_aside(&target);
            if files() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(files(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn arguments_survive_the_command_line() {
        assert_eq!(quote(r"C:\AB"), r"C:\AB");
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote(r"C:\A B\C"), r#""C:\A B\C""#);
        assert_eq!(quote(r"C:\A B\"), r#""C:\A B\\""#);
        assert_eq!(quote(r#"a "b\" c"#), r#""a \"b\\\" c""#);
    }

    #[test]
    fn registry_entries_come_and_go() {
        let key = format!(r"{TEST_KEY}\unit-{}", std::process::id());
        assert_eq!(reg::read(&key, "Name"), None);
        let values = [
            ("Name", reg::Value::Text("Olá, ção".into())),
            ("Empty", reg::Value::Text(String::new())),
            ("Size", reg::Value::Number(7)),
        ];
        reg::write(&key, &values).unwrap();
        assert_eq!(reg::read(&key, "Name").as_deref(), Some("Olá, ção"));
        assert_eq!(reg::read(&key, "Empty").as_deref(), Some(""));
        assert_eq!(reg::read(&key, "Size"), None, "not a text");
        reg::delete(&key);
        assert_eq!(reg::read(&key, "Name"), None);
    }
}
