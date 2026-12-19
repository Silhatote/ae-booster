//! One window at a time. Opening the booster while its window is open brings that window back
//! instead (two would both warm the CDN), and the installer can ask it to close before it
//! replaces the program.
//!
//! The first one holds a named mutex and waits on two named events, one to show itself and one to
//! close. All three belong to the Windows session and go with the process.

use std::time::{Duration, Instant};

use eframe::egui;
use windows::core::HSTRING;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WAIT_EVENT,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, SetEvent, WaitForMultipleObjects,
    EVENT_MODIFY_STATE, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, IsIconic, PostMessageW, SetForegroundWindow, ShowWindow, ASFW_ANY,
    SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, WM_CLOSE,
};

use crate::test_mode;

/// A test folder has its own names: the tests neither call the real booster nor wait for it.
fn name(what: &str) -> HSTRING {
    let test = test_mode::folder().map_or(String::new(), |f| format!("-{}", test_mode::folder_id(&f)));
    HSTRING::from(format!("Local\\AE-Booster-Silhatote-{what}{test}"))
}

/// A handle that is closed when this goes.
struct Handle(HANDLE);

// SAFETY: a handle to a mutex or an event is a number that any thread of the process can use.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by whoever made this, closed once, here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// What the open window holds.
pub struct Instance {
    _mutex: Handle,
    show: Handle,
    close: Handle,
}

/// Takes the place of the open window. `None`: there is one already; it was told to show itself,
/// and this process should end.
///
/// With `replace` (the booster reopened after an update), the open one is on its way out: it has
/// 10 seconds to go.
pub fn take(replace: bool) -> Option<Instance> {
    let start = Instant::now();
    loop {
        // SAFETY: a name that lives through the call; the error is read right after it.
        let (mutex, exists) = unsafe {
            let mutex = CreateMutexW(None, false, &name("instance"));
            (mutex, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        let mutex = Handle(mutex.ok()?);
        if !exists {
            // SAFETY: names that live through the calls; the events are closed with `Instance`.
            let event = |what| unsafe { CreateEventW(None, false, false, &name(what)) }.map(Handle);
            return Some(Instance {
                _mutex: mutex,
                show: event("show").ok()?,
                close: event("close").ok()?,
            });
        }
        drop(mutex);
        if !replace || start.elapsed() > Duration::from_secs(10) {
            if test_mode::folder().is_none() {
                // Whoever the user just opened may put windows in front; the open one takes over
                // that right. SAFETY: no pointers.
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                }
            }
            signal("show");
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Sets an event of the open window. `false`: there is none.
fn signal(what: &str) -> bool {
    // SAFETY: a name that lives through the call; the handle is closed at the end.
    unsafe {
        OpenEventW(EVENT_MODIFY_STATE, false, &name(what))
            .map(Handle)
            .is_ok_and(|event| SetEvent(event.0).is_ok())
    }
}

pub fn is_open() -> bool {
    // SAFETY: a name that lives through the call; the handle is closed right away.
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name("instance")) }
        .map(Handle)
        .is_ok()
}

/// Asks the open window to close, as with its button, and gives it this long. Returns whether
/// none is open any more.
pub fn close_open(limit: Duration) -> bool {
    signal("close");
    let start = Instant::now();
    while is_open() {
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// The window's handle, for Windows calls made from other threads.
pub fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

impl Instance {
    /// Answers, on a thread, whoever comes later: this window shows itself, or closes.
    pub fn answer(self, window: Option<isize>, ctx: egui::Context) {
        let _ = std::thread::Builder::new()
            .name("instance".into())
            .spawn(move || {
                let me = self;
                let window = HWND(window.unwrap_or_default() as *mut _);
                loop {
                    // SAFETY: the events stay open for as long as `me` lives, here.
                    let event = unsafe { WaitForMultipleObjects(&[me.show.0, me.close.0], false, INFINITE) };
                    match event {
                        WAIT_OBJECT_0 => show(window),
                        WAIT_EVENT(1) => close(window),
                        _ => return,
                    }
                    ctx.request_repaint();
                }
            });
    }
}

fn show(window: HWND) {
    // SAFETY: the window belongs to this process and lasts as long as it does; the calls only
    // send it messages.
    unsafe {
        let how = if IsIconic(window).as_bool() { SW_RESTORE } else { SW_SHOW };
        let _ = ShowWindow(window, how);
        // (In tests the window stays where it is: behind.)
        if test_mode::folder().is_none() {
            let _ = SetForegroundWindow(window);
        }
    }
}

fn close(window: HWND) {
    // SAFETY: as above.
    unsafe {
        // (Minimized, the window draws nothing, and it only closes when it draws.)
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
        let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}
