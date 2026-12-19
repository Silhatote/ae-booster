//! Test mode: runs the real program, installer included, without touching the computer or getting
//! in the way of whoever is using it.
//!
//! With `AE_BOOSTER_TEST=<folder>`:
//! - the windows open off screen, without taking the focus or a place in the taskbar, and as large as
//!   on a screen with room for `AE_BOOSTER_TEST_SCREEN` (in points, like `1280x672`);
//! - the settings and the log live in `<folder>\data`; Steam and the game are looked for in
//!   `<folder>\steam`, and the running game isn't looked for at all. The folder picked with "Choose
//!   folder…" is the one written in `<folder>\pick.txt`, and the line for Steam is copied to
//!   `<folder>\copied.txt`;
//! - the installer installs into that game's folder, puts the shortcuts in `<folder>\shortcuts` and
//!   its entry under `HKEY_CURRENT_USER\Software\Silhatote`, never in "Installed apps". Windows'
//!   permission prompt never opens: with `AE_BOOSTER_TEST_ADMIN=yes` or `no`, the game's folder takes
//!   administrator rights and that was the answer ("yes" runs the second copy without them);
//! - the updates come from `AE_BOOSTER_TEST_SITE` (its `/releases` is GitHub's list, and its
//!   `/download` has the files), or from nowhere;
//! - `<folder>\installer.txt`, `uninstaller.txt` and `window.txt` say what to do in each window,
//!   one step per line, with the seconds since it opened. The clicks and keys happen inside the
//!   program (not with the real mouse), and the pictures are its own drawing (not the screen):
//!
//! ```text
//! 1.0  shot ready.png
//! 1.5  click 790 530
//! 2.0  key Escape
//! 2.5  scroll 910 400 -300
//! 9.0  close
//! ```
//!
//! (Scrolling by less than zero shows what is further down.)

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2,
    RawInput, Rect, TouchPhase, ViewportBuilder, ViewportCommand,
};

/// The test folder, in test mode.
pub fn folder() -> Option<PathBuf> {
    std::env::var_os("AE_BOOSTER_TEST").map(PathBuf::from)
}

/// Tells the test folders apart, in the names that aren't inside them (the registry key, the
/// single instance): the folder itself, without the backslash that those names can't have.
pub fn folder_id(folder: &Path) -> String {
    folder.display().to_string().replace('\\', "/")
}

/// What stands in for GitHub.
pub fn site() -> Option<String> {
    std::env::var("AE_BOOSTER_TEST_SITE").ok()
}

/// The game's folder takes administrator rights, whatever Windows says.
pub fn needs_admin() -> bool {
    folder().is_some() && std::env::var_os("AE_BOOSTER_TEST_ADMIN").is_some()
}

/// The answer to the permission prompt, in test mode.
pub fn admin_answer() -> Option<bool> {
    folder()?;
    Some(std::env::var_os("AE_BOOSTER_TEST_ADMIN").is_some_and(|answer| answer == "yes"))
}

/// The room on a pretend screen. `None`: there is enough for any window.
pub fn screen() -> Option<Rect> {
    folder()?;
    let size = std::env::var("AE_BOOSTER_TEST_SCREEN").ok()?;
    let (across, down) = size.split_once('x')?;
    Some(Rect::from_min_size(Pos2::ZERO, vec2(across.parse().ok()?, down.parse().ok()?)))
}

/// Off screen, without taking the focus from whatever the user is doing.
pub fn out_of_the_way(viewport: ViewportBuilder) -> ViewportBuilder {
    viewport
        .with_active(false)
        .with_taskbar(false)
        .with_position([-4000.0, 40.0])
}

enum Step {
    Click(Pos2),
    Scroll(Pos2, f32),
    Press(Key),
    Shot(PathBuf),
    Close,
}

fn parse(line: &str, folder: &Path) -> Option<(f64, Step)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let step = match words[1..] {
        ["click", x, y] => Step::Click(pos2(x.parse().ok()?, y.parse().ok()?)),
        ["scroll", x, y, by] => Step::Scroll(pos2(x.parse().ok()?, y.parse().ok()?), by.parse().ok()?),
        ["key", name] => Step::Press(Key::from_name(name)?),
        ["shot", file] => Step::Shot(folder.join(file)),
        ["close"] => Step::Close,
        _ => return None,
    };
    Some((words[0].parse().ok()?, step))
}

/// What to do in a window.
pub struct Script {
    steps: VecDeque<(f64, Step)>,
    opened: Instant,
    /// One group of events per frame (pressed in one, released in the next, like a real click).
    events: VecDeque<Event>,
}

impl Script {
    /// `<folder>\<window>.txt`, in test mode.
    pub fn load(window: &str) -> Option<Self> {
        let folder = folder()?;
        let text = std::fs::read_to_string(folder.join(format!("{window}.txt"))).ok()?;
        let lines = text.lines().filter(|l| !l.trim().is_empty());
        let steps = lines
            .map(|l| parse(l, &folder).unwrap_or_else(|| panic!("{window}.txt: {l}")))
            .collect();
        Some(Self {
            steps,
            opened: Instant::now(),
            events: VecDeque::new(),
        })
    }

    /// Before each frame: what is due by now.
    pub fn play(&mut self, ctx: &egui::Context, input: &mut RawInput) {
        let now = self.opened.elapsed().as_secs_f64();
        while self.steps.front().is_some_and(|s| s.0 <= now) {
            if let Some((_, step)) = self.steps.pop_front() {
                self.take(ctx, step);
            }
        }
        input.events.extend(self.events.pop_front());
        if !self.events.is_empty() {
            ctx.request_repaint();
        } else if let Some((at, _)) = self.steps.front() {
            ctx.request_repaint_after(Duration::from_secs_f64((at - now).max(0.0)));
        }
    }

    fn take(&mut self, ctx: &egui::Context, step: Step) {
        match step {
            Step::Click(pos) => {
                self.events.push_back(Event::PointerMoved(pos));
                self.events.extend([true, false].map(|pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }));
            }
            Step::Scroll(pos, by) => {
                self.events.push_back(Event::PointerMoved(pos));
                self.events.push_back(Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0.0, by),
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                });
            }
            Step::Press(key) => self.events.extend([true, false].map(|pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            })),
            Step::Shot(file) => save_picture(ctx, file, Arc::default()),
            Step::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }
}

/// Saves the window's next frame as a picture; `done` is set once the file is there.
pub fn save_picture(ctx: &egui::Context, file: PathBuf, done: Arc<AtomicBool>) {
    ctx.request_screenshot(move |img| {
        let [w, h] = img.size;
        let bytes = img.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
        if let Some(picture) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
            let _ = picture.save(&file);
        }
        done.store(true, Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_script() {
        let folder = Path::new(r"C:\t");
        let step = |line| parse(line, folder);
        assert!(matches!(step("1.5  click 10 20"), Some((1.5, Step::Click(p))) if p == pos2(10.0, 20.0)));
        assert!(matches!(step("2 key Enter"), Some((2.0, Step::Press(Key::Enter)))));
        assert!(matches!(step("3 shot a.png"), Some((_, Step::Shot(f))) if f == folder.join("a.png")));
        assert!(matches!(step("4 close"), Some((4.0, Step::Close))));
        assert!(matches!(step("4 scroll 1 2 -30"), Some((_, Step::Scroll(p, -30.0))) if p == pos2(1.0, 2.0)));
        for bad in ["5", "x close", "6 click 1", "7 key Nope", "8 dance", "9 scroll 1 2"] {
            assert!(step(bad).is_none(), "{bad}");
        }
    }
}
