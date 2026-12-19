//! The program's windows. Each one has the size it was drawn for, and nobody can change it. Where the
//! screen has no room for that (a small one, or one with everything enlarged), all of it is drawn
//! smaller.

use eframe::egui::{pos2, Pos2, Rect, Vec2, ViewportBuilder};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::{single_instance, test_mode, ui};

/// Opens a window of this size (in points) in the middle of the screen, or out of the way when it is
/// `hidden`, and waits for it to close.
pub fn run(
    title: &str,
    id: &str,
    size: Vec2,
    hidden: bool,
    app: impl FnOnce(&eframe::CreationContext<'_>) -> Box<dyn eframe::App> + 'static,
) -> eframe::Result {
    let room = if hidden { test_mode::screen() } else { free_screen() };
    let (zoom, corner) = fit(size, room.unwrap_or(Rect::from_min_size(Pos2::ZERO, size)));
    let mut viewport = ViewportBuilder::default()
        .with_title(title)
        .with_app_id(id)
        .with_inner_size(size * zoom)
        .with_position(corner)
        .with_resizable(false)
        .with_maximize_button(false)
        .with_decorations(false)
        .with_icon(ui::icon_image());
    if hidden {
        viewport = test_mode::out_of_the_way(viewport);
    }
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        title,
        native,
        Box::new(move |cc| {
            cc.egui_ctx.options_mut(|o| {
                o.zoom_factor = zoom;
                // (Ctrl and + would draw more than the window has room for.)
                o.zoom_with_keyboard = false;
            });
            if let Some(window) = single_instance::window_handle(cc) {
                round_corners(window);
            }
            Ok(app(cc))
        }),
    )
}

/// Windows 11 rounds by itself the windows with its usual frame. One without borders to size it by
/// has to ask. (On Windows 10 no window has them, and this does nothing.)
fn round_corners(window: isize) {
    let how = DWMWCP_ROUND;
    // SAFETY: the window belongs to this process, and `how` has the size told and lives through the
    // call.
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(window as *mut _),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const how).cast(),
            size_of_val(&how) as u32,
        );
    }
}

/// How large to draw a window of this size for all of it to be in there (1 at most), and where its
/// corner goes for it to be in the middle.
fn fit(size: Vec2, room: Rect) -> (f32, Pos2) {
    let zoom = (room.size() / size).min_elem().min(1.0);
    (zoom, room.center() - size * zoom / 2.0)
}

/// What the main screen has for windows, in points: the taskbar's place isn't in it.
fn free_screen() -> Option<Rect> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    let (mut across, mut down) = (0, 0);
    // SAFETY: what they fill in lives through the calls, and `cbSize` tells which structure it is.
    unsafe {
        let screen = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        GetMonitorInfoW(screen, &mut info).ok().ok()?;
        GetDpiForMonitor(screen, MDT_EFFECTIVE_DPI, &mut across, &mut down).ok()?;
    }
    let points = |pixels: i32| pixels as f32 * 96.0 / across as f32;
    let free = info.rcWork;
    Some(Rect::from_min_max(
        pos2(points(free.left), points(free.top)),
        pos2(points(free.right), points(free.bottom)),
    ))
}

#[cfg(test)]
mod tests {
    use eframe::egui::vec2;

    use super::*;

    #[test]
    fn a_window_is_whole_on_any_screen() {
        for (what, left, top, right, bottom, zoom) in [
            ("full HD", 0.0, 0.0, 1920.0, 1032.0, 1.0),
            ("full HD, everything at 150%", 0.0, 0.0, 1280.0, 672.0, 0.84),
            ("a small laptop", 0.0, 0.0, 1366.0, 728.0, 0.91),
            ("a tall one", 0.0, 0.0, 900.0, 1552.0, 0.75),
            ("the taskbar on the left", 62.0, 0.0, 1920.0, 1080.0, 1.0),
            ("just enough", 0.0, 0.0, 1200.0, 800.0, 1.0),
        ] {
            let room = Rect::from_min_max(pos2(left, top), pos2(right, bottom));
            let (drawn, corner) = fit(ui::SIZE, room);
            let window = Rect::from_min_size(corner, ui::SIZE * drawn);
            assert!((drawn - zoom).abs() < 0.001, "{what}: {drawn}");
            assert!(room.expand(0.01).contains_rect(window), "{what}: {window:?}");
            assert!((window.center() - room.center()).length() < 0.01, "{what}: {window:?}");
        }
        assert_eq!(fit(vec2(960.0, 580.0), Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 672.0))).0, 1.0);
    }

    #[test]
    fn this_screen_has_room_for_windows() {
        let free = free_screen().expect("there is a main screen");
        assert!(free.width() > 300.0 && free.height() > 300.0, "{free:?}");
    }
}
