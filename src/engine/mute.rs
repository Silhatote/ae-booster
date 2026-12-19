//! Mutes the game while another window is in front: the same switch as the game's entry in
//! Windows' volume mixer. The game itself isn't touched.
//!
//! Windows remembers that switch for the next time the game opens, so it must never be left on
//! by accident:
//!
//! - what was muted here is written to a small file until it is undone, and undone when the game
//!   comes to the front, the option is turned off, the booster closes, or (after a crash) the
//!   next time the booster runs;
//! - when the game closes while muted, its entry is unmuted at that very moment. A few
//!   milliseconds later Windows saves the switch, and until the next run it can't be changed (it
//!   says it did). An undo that came too late stays in the file;
//! - the game is only muted while it has a window. Closing, it loses the window first, then its
//!   sound (when Windows saves the switch), and its process goes last, almost a second later.
//!
//! A game the user muted by hand stays muted, and one they unmuted by hand in the background is
//! left alone until the next time it leaves the front.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the front window is looked at, and the mixer (for entries that appear later, like
/// when the sound moves to another device).
const LOOK_EVERY: Duration = Duration::from_millis(100);
const MIXER_EVERY: Duration = Duration::from_secs(1);

/// The game's entry in the volume mixer (one per sound device and process).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The same every time the game runs: what Windows remembers the switch by.
    pub id: String,
    /// This run's.
    pub instance: String,
    pub muted: bool,
}

/// The volume mixer; the tests have a pretend one.
pub trait Mixer {
    fn entries(&mut self, pid: u32) -> Vec<Entry>;
    /// Returns whether it worked. An entry seen before can still be set for a moment after its
    /// process closed.
    fn set_muted(&mut self, instance: &str, muted: bool) -> bool;
}

/// What to mute, as a function of what is in front.
struct Rules<M> {
    mixer: M,
    /// Muted here and not undone yet (entry ids), and the file that remembers it.
    ours: BTreeSet<String>,
    file: Option<PathBuf>,
    /// Entries of the running game dealt with since it left the front.
    handled: HashSet<String>,
    /// The entries muted here, by instance: to undo them when the game closes.
    muted_now: Vec<Entry>,
    pid: Option<u32>,
    behind: bool,
    next_mixer: Instant,
}

impl<M: Mixer> Rules<M> {
    fn new(mixer: M, file: Option<PathBuf>, now: Instant) -> Self {
        let ours = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        Self {
            mixer,
            ours,
            file,
            handled: HashSet::new(),
            muted_now: Vec::new(),
            pid: None,
            behind: false,
            next_mixer: now,
        }
    }

    /// One look: `front` is the process of the window in front (`None` while Windows switches
    /// between two).
    fn step(&mut self, enabled: bool, pid: Option<u32>, front: Option<u32>, now: Instant) {
        if pid != self.pid {
            // Closed (or opened again): what it left muted is undone.
            self.undo_closed();
            self.pid = pid;
            self.handled.clear();
            self.behind = false;
            self.next_mixer = now;
        }
        let Some(pid) = pid else {
            return;
        };
        let behind = match front {
            _ if !enabled => false,
            Some(f) => f != pid,
            None => self.behind,
        };
        if behind != self.behind {
            self.behind = behind;
            self.handled.clear();
            self.next_mixer = now;
        }
        if now < self.next_mixer || (!behind && self.ours.is_empty()) {
            return;
        }
        self.next_mixer = now + MIXER_EVERY;
        for e in self.mixer.entries(pid) {
            if behind {
                // (Muted already: by the user, or here in an earlier run.)
                if self.handled.insert(e.instance.clone())
                    && !e.muted
                    && self.mixer.set_muted(&e.instance, true)
                {
                    self.remember(&e);
                }
            } else if self.ours.contains(&e.id)
                && (!e.muted || self.mixer.set_muted(&e.instance, false))
            {
                self.forget(&e.id);
            }
        }
    }

    /// Everything muted here sounds again (the booster closes).
    fn undo_all(&mut self) {
        if let Some(pid) = self.pid {
            self.step(false, Some(pid), None, self.next_mixer);
        }
        self.undo_closed();
    }

    /// The game closed: what it leaves muted is undone (if it is too late, in its next run).
    fn undo_closed(&mut self) {
        for e in std::mem::take(&mut self.muted_now) {
            if self.ours.contains(&e.id) && self.mixer.set_muted(&e.instance, false) {
                self.forget(&e.id);
            }
        }
    }

    fn remember(&mut self, e: &Entry) {
        self.muted_now.push(e.clone());
        if self.ours.insert(e.id.clone()) {
            self.save();
        }
    }

    fn forget(&mut self, id: &str) {
        self.muted_now.retain(|e| e.id != id);
        if self.ours.remove(id) {
            self.save();
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else {
            return;
        };
        if self.ours.is_empty() {
            let _ = std::fs::remove_file(file);
        } else {
            let lines: Vec<&str> = self.ours.iter().map(String::as_str).collect();
            let _ = std::fs::write(file, lines.join("\n"));
        }
    }
}

struct Wish {
    enabled: bool,
    pid: Option<u32>,
    quit: bool,
}

/// The thread that watches the front window.
pub struct Mute {
    wish: Arc<Mutex<Wish>>,
    thread: Option<JoinHandle<()>>,
}

impl Mute {
    /// `file` remembers what is muted (see the module's description).
    #[cfg(windows)]
    pub fn start(file: PathBuf) -> Self {
        let wish = Arc::new(Mutex::new(Wish {
            enabled: false,
            pid: None,
            quit: false,
        }));
        let w = wish.clone();
        let thread = std::thread::Builder::new()
            .name("mute".into())
            .spawn(move || watch(&w, file))
            .ok();
        Self { wish, thread }
    }

    #[cfg(not(windows))]
    pub fn start(_file: PathBuf) -> Self {
        Self {
            wish: Arc::new(Mutex::new(Wish {
                enabled: false,
                pid: None,
                quit: false,
            })),
            thread: None,
        }
    }

    pub fn set(&self, enabled: bool, pid: Option<u32>) {
        if let Ok(mut w) = self.wish.lock() {
            w.enabled = enabled;
            w.pid = pid;
        }
    }

    pub fn shutdown(&mut self) {
        if let Ok(mut w) = self.wish.lock() {
            w.quit = true;
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Mute {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn watch(wish: &Mutex<Wish>, file: PathBuf) {
    use super::sys;

    let mut rules = Rules::new(windows_mixer::WindowsMixer::default(), Some(file), Instant::now());
    let mut watched = None;
    let mut game: Option<sys::Running> = None;
    loop {
        let (enabled, pid, quit) = match wish.lock() {
            Ok(w) => (w.enabled, w.pid, w.quit),
            Err(_) => (false, None, true),
        };
        if quit {
            rules.undo_all();
            return;
        }
        if pid != watched {
            watched = pid;
            game = pid.and_then(sys::Running::open);
        }
        let front = match (sys::front_process(), pid) {
            // (Without a window it is opening or closing, not in the background.)
            (Some(f), Some(game)) if f != game && !sys::has_window(game) => pid,
            (front, _) => front,
        };
        rules.step(enabled, pid, front, Instant::now());
        match &game {
            // (At once: see the module's description.)
            Some(g) if g.ends_within(LOOK_EVERY) => {
                rules.undo_closed();
                game = None;
            }
            Some(_) => {}
            None => std::thread::sleep(LOOK_EVERY),
        }
    }
}

/// The real mixer: Windows' audio sessions.
#[cfg(windows)]
mod windows_mixer {
    use std::collections::HashMap;

    use windows::core::{Interface, PWSTR};
    use windows::Win32::Media::Audio::{
        eRender, AudioSessionStateExpired, IAudioSessionControl, IAudioSessionControl2,
        IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    use super::{Entry, Mixer};

    /// Belongs to one thread (COM is started on its first use there).
    #[derive(Default)]
    pub struct WindowsMixer {
        started: bool,
        /// The entries seen, kept so that the switch can be undone after the game closed.
        volumes: HashMap<String, ISimpleAudioVolume>,
        pid: u32,
    }

    /// A string Windows allocated.
    fn take(s: PWSTR) -> String {
        // SAFETY: a null-terminated string from CoTaskMemAlloc, freed once, here.
        unsafe {
            let text = s.to_string().unwrap_or_default();
            CoTaskMemFree(Some(s.0.cast()));
            text
        }
    }

    impl WindowsMixer {
        fn read(&mut self, pid: u32) -> windows::core::Result<Vec<Entry>> {
            if pid != self.pid {
                self.volumes.clear();
                self.pid = pid;
            }
            let mut out = Vec::new();
            // SAFETY: plain COM calls on interfaces that live through them; every result is
            // checked, and the strings are freed in `take`.
            unsafe {
                if !self.started {
                    // (An error means COM was already started on this thread another way.)
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    self.started = true;
                }
                let devices: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let devices = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
                for d in 0..devices.GetCount()? {
                    let Ok(manager) = devices
                        .Item(d)
                        .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                    else {
                        continue;
                    };
                    let sessions = manager.GetSessionEnumerator()?;
                    for s in 0..sessions.GetCount()? {
                        let Ok(c) = sessions
                            .GetSession(s)
                            .and_then(|s| s.cast::<IAudioSessionControl2>())
                        else {
                            continue;
                        };
                        if c.GetProcessId().ok() != Some(pid)
                            || c.GetState()? == AudioSessionStateExpired
                        {
                            continue;
                        }
                        let volume: ISimpleAudioVolume = c.cast()?;
                        let entry = Entry {
                            id: take(c.GetSessionIdentifier()?),
                            instance: take(c.GetSessionInstanceIdentifier()?),
                            muted: volume.GetMute()?.as_bool(),
                        };
                        self.volumes.insert(entry.instance.clone(), volume);
                        out.push(entry);
                    }
                }
            }
            Ok(out)
        }
    }

    impl Mixer for WindowsMixer {
        fn entries(&mut self, pid: u32) -> Vec<Entry> {
            self.read(pid).unwrap_or_default()
        }

        fn set_muted(&mut self, instance: &str, muted: bool) -> bool {
            self.volumes.get(instance).is_some_and(|v| {
                // SAFETY: COM calls on an interface held here; no event context.
                unsafe {
                    v.SetMute(muted, std::ptr::null()).is_ok()
                        // (Once expired, it takes the change and forgets it.)
                        && v.cast::<IAudioSessionControl>()
                            .and_then(|c| c.GetState())
                            .is_ok_and(|state| state != AudioSessionStateExpired)
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: u32 = 100;
    const OTHER: u32 = 200;

    /// A mixer with one entry per running game.
    #[derive(Default)]
    struct Pretend {
        entries: Vec<Entry>,
        sets: Vec<(String, bool)>,
        /// The game closed a while ago.
        expired: bool,
    }

    impl Mixer for Pretend {
        fn entries(&mut self, pid: u32) -> Vec<Entry> {
            if pid == GAME && !self.expired {
                self.entries.clone()
            } else {
                Vec::new()
            }
        }
        fn set_muted(&mut self, instance: &str, muted: bool) -> bool {
            if self.expired {
                return false;
            }
            self.sets.push((instance.to_owned(), muted));
            let found = self.entries.iter_mut().find(|e| e.instance == instance);
            found.map(|e| e.muted = muted).is_some()
        }
    }

    fn entry(run: u32, muted: bool) -> Entry {
        Entry {
            id: "speakers|game.exe".into(),
            instance: format!("speakers|game.exe|{run}"),
            muted,
        }
    }

    fn mixer(entries: Vec<Entry>) -> Pretend {
        Pretend {
            entries,
            ..Pretend::default()
        }
    }

    fn rules(entries: Vec<Entry>) -> Rules<Pretend> {
        Rules::new(mixer(entries), None, Instant::now())
    }

    impl Rules<Pretend> {
        /// Looks a few times, a second apart, with this window in front; returns whether the
        /// game is muted.
        fn with_front(&mut self, front: u32) -> bool {
            for _ in 0..3 {
                let at = self.next_mixer;
                self.step(true, Some(GAME), Some(front), at);
            }
            self.mixer.entries[0].muted
        }
    }

    #[test]
    fn mutes_behind_and_sounds_in_front() {
        let mut r = rules(vec![entry(1, false)]);
        assert!(!r.with_front(GAME));
        assert!(r.with_front(OTHER));
        assert!(!r.with_front(GAME));
        assert!(r.with_front(OTHER));
        assert_eq!(r.mixer.sets.len(), 3, "one change each time");
        // Between two windows nothing is in front: no change.
        let at = r.next_mixer;
        r.step(true, Some(GAME), None, at);
        assert!(r.mixer.entries[0].muted);
    }

    #[test]
    fn what_the_user_did_by_hand_stays() {
        // Muted by hand: still muted in front.
        let mut r = rules(vec![entry(1, true)]);
        assert!(r.with_front(OTHER));
        assert!(r.with_front(GAME));
        assert!(r.mixer.sets.is_empty());
        // Unmuted by hand while behind: not muted again until it comes back and leaves.
        let mut r = rules(vec![entry(1, false)]);
        assert!(r.with_front(OTHER));
        r.mixer.entries[0].muted = false;
        assert!(!r.with_front(OTHER));
        assert!(!r.with_front(GAME));
        assert!(r.with_front(OTHER));
    }

    #[test]
    fn sounds_again_when_turned_off_or_closed() {
        let mut r = rules(vec![entry(1, false)]);
        assert!(r.with_front(OTHER));
        let at = Instant::now();
        r.step(false, Some(GAME), Some(OTHER), at);
        assert!(!r.mixer.entries[0].muted, "option off");
        assert!(r.with_front(OTHER));
        r.undo_all();
        assert!(!r.mixer.entries[0].muted, "booster closed");
        assert!(r.ours.is_empty());
    }

    #[test]
    fn a_game_closed_while_muted_is_unmuted() {
        let mut r = rules(vec![entry(1, false)]);
        assert!(r.with_front(OTHER));
        let at = Instant::now();
        r.step(true, None, Some(OTHER), at);
        assert!(!r.mixer.entries[0].muted);
        assert!(r.ours.is_empty());
    }

    #[test]
    fn an_undo_that_comes_too_late_is_done_in_the_next_run() {
        let mut r = rules(vec![entry(1, false)]);
        assert!(r.with_front(OTHER));
        r.mixer.expired = true;
        let at = Instant::now();
        r.step(true, None, Some(OTHER), at);
        assert!(!r.ours.is_empty(), "not undone yet");
        // Windows starts the next run muted.
        r.mixer = mixer(vec![entry(2, true)]);
        assert!(r.with_front(OTHER), "behind: as it was");
        assert!(!r.with_front(GAME), "in front: undone");
        assert!(r.ours.is_empty());
    }

    #[test]
    fn a_new_entry_is_muted_too() {
        let mut r = rules(vec![entry(1, false)]);
        assert!(r.with_front(OTHER));
        // The sound moves to other speakers.
        r.mixer.entries.push(Entry {
            id: "headphones|game.exe".into(),
            instance: "headphones|game.exe|1".into(),
            muted: false,
        });
        r.with_front(OTHER);
        assert!(r.mixer.entries[1].muted);
        r.with_front(GAME);
        assert!(r.mixer.entries.iter().all(|e| !e.muted));
    }

    #[test]
    fn a_crash_is_undone_next_time() {
        let file = std::env::temp_dir().join(format!("ae-booster-muted-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut r = rules(vec![entry(1, false)]);
        r.file = Some(file.clone());
        assert!(r.with_front(OTHER));
        // Killed: nothing was undone, and Windows starts the game's next run muted.
        drop(r);
        let next = |run| Rules::new(mixer(vec![entry(run, true)]), Some(file.clone()), Instant::now());
        let mut r = next(2);
        assert!(r.with_front(OTHER), "behind: as it was");
        assert!(!r.with_front(GAME), "in front: undone");
        assert!(!file.exists());
        // Also with the option off.
        std::fs::write(&file, "speakers|game.exe").unwrap();
        let mut r = next(3);
        let at = Instant::now();
        r.step(false, Some(GAME), Some(OTHER), at);
        assert!(!r.mixer.entries[0].muted);
        assert!(!file.exists());
    }

    /// Windows' own mixer, with a pretend game that plays silence. By hand, since it needs a
    /// sound device: `cargo test real_mixer -- --ignored`.
    #[cfg(windows)]
    mod real_mixer {
        use std::process::{Child, Command, Stdio};
        use std::sync::{MutexGuard, PoisonError};

        use windows::core::w;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
            AUDCLNT_SHAREMODE_SHARED,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, ShowWindow, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        };

        use super::super::windows_mixer::WindowsMixer;
        use super::*;

        const PLAYER: &str = "AE_BOOSTER_TEST_PLAYER";

        /// The pretend game: this executable again, started by the test below.
        #[test]
        #[ignore = "only with a sound device"]
        fn player() {
            if std::env::var_os(PLAYER).is_none() {
                return;
            }
            let window = window();
            let _sound = silence().unwrap();
            // Until it is closed. Like the real game, it loses the window first.
            let _ = std::io::stdin().read_line(&mut String::new());
            // SAFETY: the window is this thread's.
            unsafe { DestroyWindow(window) }.unwrap();
            std::thread::sleep(Duration::from_millis(800));
        }

        /// An open sound with nothing in it, for as long as this lives.
        fn silence() -> windows::core::Result<IAudioClient> {
            // SAFETY: plain COM calls on interfaces that live through them; the format is freed
            // once, here.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
                let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let sound: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let format = sound.GetMixFormat()?;
                let second = 10_000_000;
                let ready = sound.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, second, 0, format, None);
                CoTaskMemFree(Some(format.cast()));
                ready?;
                sound.Start()?;
                Ok(sound)
            }
        }

        /// A window off screen, that never comes to the front.
        fn window() -> HWND {
            // SAFETY: one of Windows' own window classes, and no other pointers.
            unsafe {
                let style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
                let (class, title) = (w!("STATIC"), w!("AE Booster test"));
                let window = CreateWindowExW(
                    style, class, title, WS_POPUP, -4000, -4000, 10, 10, None, None, None, None,
                )
                .unwrap();
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                window
            }
        }

        /// The pretend games of all tests are the same one to Windows: one test at a time.
        static MIXER: Mutex<()> = Mutex::new(());

        struct Game(Child);

        impl Game {
            fn open() -> Self {
                let name = "engine::mute::tests::real_mixer::player";
                let child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", name, "--ignored", "--nocapture"])
                    .env(PLAYER, "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap();
                Self(child)
            }

            /// Its entry in the mixer, as a fresh look sees it.
            fn entry(&self) -> (WindowsMixer, Entry) {
                let start = Instant::now();
                loop {
                    let mut mixer = WindowsMixer::default();
                    if let Some(e) = mixer.entries(self.0.id()).pop() {
                        return (mixer, e);
                    }
                    assert!(start.elapsed() < Duration::from_secs(15), "no entry in the mixer");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }

            fn muted(&self) -> bool {
                self.entry().1.muted
            }
        }

        /// One test at a time, and nothing left from one that failed.
        fn start() -> MutexGuard<'static, ()> {
            let one = MIXER.lock().unwrap_or_else(PoisonError::into_inner);
            let game = Game::open();
            let (mut mixer, e) = game.entry();
            assert!(mixer.set_muted(&e.instance, false));
            one
        }

        impl Drop for Game {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        /// Closed while muted, by itself or killed: Windows saves the switch right after.
        #[test]
        #[ignore = "only with a sound device"]
        fn a_game_closed_while_muted_opens_with_its_sound() {
            let _one = start();
            let file = std::env::temp_dir().join(format!("ae-booster-closed-{}.txt", std::process::id()));
            let wait_for = |what: &str, f: &dyn Fn() -> bool| {
                let start = Instant::now();
                while !f() {
                    assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            };
            let mute = Mute::start(file.clone());
            let mut game = Game::open();
            for killed in [false, true] {
                assert!(!game.muted());
                mute.set(true, Some(game.0.id()));
                wait_for("the mute", &|| game.muted());
                if killed {
                    game.0.kill().unwrap();
                } else {
                    // The sound is back before the process ends: with the real game, that would
                    // be too late.
                    drop(game.0.stdin.take());
                    wait_for("the sound", &|| !game.muted());
                    assert_eq!(game.0.try_wait().unwrap(), None, "still closing");
                }
                game.0.wait().unwrap();
                // The engine finds out a while later.
                std::thread::sleep(Duration::from_millis(500));
                mute.set(true, None);
                std::thread::sleep(3 * LOOK_EVERY);
                game = Game::open();
                assert!(!game.muted(), "killed: {killed}");
            }
            // Seen with its sound: there is nothing left to undo.
            mute.set(false, Some(game.0.id()));
            wait_for("the file to go", &|| !file.exists());
        }

        #[test]
        #[ignore = "only with a sound device"]
        fn a_crash_while_muted_is_undone() {
            let _one = start();
            let file = std::env::temp_dir().join(format!("ae-booster-mixer-{}.txt", std::process::id()));
            let rules = || Rules::new(WindowsMixer::default(), Some(file.clone()), Instant::now());
            let look = |r: &mut Rules<WindowsMixer>, pid: Option<u32>, front: Option<u32>| {
                let at = r.next_mixer;
                r.step(true, pid, front, at);
            };
            let other = Some(std::process::id());

            let game = Game::open();
            let pid = Some(game.0.id());
            assert!(!game.muted());
            let mut r = rules();
            look(&mut r, pid, other);
            assert!(game.muted(), "behind");
            look(&mut r, pid, pid);
            assert!(!game.muted(), "in front");
            assert!(!file.exists());

            // Both killed while muted: Windows starts the next run muted, and it is undone.
            look(&mut r, pid, other);
            assert!(game.muted() && file.exists());
            std::mem::forget(r);
            drop(game);
            let game = Game::open();
            assert!(game.muted(), "Windows remembers the switch");
            let pid = Some(game.0.id());
            let mut r = rules();
            look(&mut r, pid, pid);
            assert!(!game.muted(), "undone after a crash");
            assert!(!file.exists());
        }
    }
}
