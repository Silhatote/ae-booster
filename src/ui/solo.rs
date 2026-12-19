//! The interface beside Dewey AS: a column in the wave's calm side, with how far the download got
//! and then the two boosts. Without a download they go up to its place.

use eframe::egui::{lerp, pos2, vec2, Align, Color32, Rect, Ui};

use super::place::{Place, Shape};
use super::{choose_folder, moving, percent, progress_of, App, Progress};
use crate::engine::{GameState, Snapshot};
use crate::scene::solo::Stage;
use crate::theme::{self, Palette};
use crate::widgets as w;

/// How far down the drawing the first boost is: below the download or, without one, under the crest.
const BELOW: f32 = 376.0;
const TOP: f32 = 200.0;

/// The interface was drawn for a window of 1200 × 800 points: in others it stretches down with
/// the window, and its letters follow.
#[derive(Clone, Copy)]
pub struct Layout {
    pub stage: Stage,
    /// Points down the window for each one of the drawing's.
    down: f32,
    /// The size of the letters and the small pieces, for the drawing's.
    size: f32,
    /// The column's borders.
    left: f32,
    right: f32,
    /// From a download at the top of it (0) to none (1).
    idle: f32,
}

impl Layout {
    pub fn new(screen: Rect, open: f32, idle: f32) -> Self {
        let (down, size) = super::sizes(screen);
        // (A small window doesn't get a narrower column: the letters only shrink a little.)
        let across = size.max(1.0);
        let edge = 389.0 * across;
        let left = screen.left() - 0.7 * edge * open;
        Self {
            stage: Stage::new(screen, edge, open),
            down,
            size,
            left: left + 33.0 * across,
            right: left + 356.0 * across,
            idle,
        }
    }

    /// A height in the drawing → the screen.
    fn y(&self, y: f32) -> f32 {
        self.stage.screen.top() + y * self.down
    }

    fn width(&self) -> f32 {
        self.right - self.left
    }

    /// The column, from one height of the drawing to another.
    fn column(&self, top: f32, bottom: f32) -> Rect {
        Rect::from_min_max(pos2(self.left, self.y(top)), pos2(self.right, self.y(bottom)))
    }

    /// A height in the drawing → where it is after the boosts went up.
    fn up(&self, y: f32) -> f32 {
        y - lerp(0.0..=BELOW - TOP, self.idle)
    }

    fn place(&self, top: f32) -> Place {
        let top = self.up(top);
        Place {
            area: self.column(top, top + 127.0),
            down: self.down,
            size: self.size,
            shape: Shape::Wide,
        }
    }

    pub fn connection(&self) -> Place {
        self.place(BELOW)
    }

    pub fn cdn(&self) -> Place {
        self.place(562.0)
    }

    /// The row of tiles along the bottom, and the size of their numbers.
    pub fn tiles(&self) -> (Rect, f32) {
        let screen = self.stage.screen;
        let side = 33.0 * self.size.max(1.0);
        let bottom = self.y(766.0) + 120.0 * self.stage.open.max(self.idle);
        let r = Rect::from_min_max(
            pos2(screen.left() + side, bottom - 46.0 * self.size),
            pos2(screen.right() - side, bottom),
        );
        (r, 19.0 * self.size)
    }

    /// The thin lines between the parts.
    pub fn dividers(&self, ui: &Ui, p: &Palette) {
        // (Without a download there is nothing above the first one.)
        let above = ui.painter().clone();
        for (y, there) in [(341.0, 1.0 - self.idle), (527.0, 1.0)] {
            let mut painter = above.clone();
            painter.multiply_opacity(there);
            w::divide(&painter, p, (self.left..=self.right).into(), self.y(self.up(y)));
        }
    }
}

/// How far the download got, at the top of the column. Returns the area that tells more on hover.
pub fn download(app: &mut App, ui: &mut Ui, p: &Palette, lay: &Layout, snap: &Snapshot, t: f32) -> Rect {
    let painter = ui.painter().clone();
    let clock = app.animated().then_some(t);
    let big = lay.column(112.0, 221.0);
    let bar = Rect::from_center_size(lay.column(282.0, 282.0).center(), vec2(lay.width(), 16.0 * lay.size));
    let mut bottom = lay.y(322.0);
    match progress_of(snap) {
        Progress::Part { part, title, eta, files, speed, .. } => {
            let shown = moving(ui, part);
            // (The little there is at the start can be seen, and the end is full to the brim.)
            let level = if part >= 1.0 { 1.1 } else { 0.14 + 0.82 * shown };
            w::water_number(&painter, big, &percent(part), level, t);
            let font = || theme::body(17.0 * lay.size);
            let pair = |y: f32, left: &str, right: &str, color: Color32| {
                let y = lay.y(y);
                let r = w::text(&painter, pos2(lay.right, y), right, font(), p.muted, lay.width(), Align::Max);
                let room = lay.width() - r.width() - 12.0;
                w::text(&painter, pos2(lay.left, y), left, font(), color, room, Align::Min);
            };
            pair(255.0, &title, &eta, p.text);
            pair(309.0, &files, &speed, p.muted);
            w::channel(&painter, p, &app.scene, bar, shown, clock);
        }
        Progress::Reading(title) => {
            w::headline(&painter, big.min, &title, 46.0 * lay.size, p.title, lay.width());
            w::channel_busy(&painter, p, bar, clock);
        }
        Progress::State(title, sub) => {
            w::headline(&painter, big.min, title, 46.0 * lay.size, p.title, lay.width());
            let at = pos2(lay.left, lay.y(237.0));
            w::paragraph(&painter, at, &sub, theme::body(16.0 * lay.size), p.muted, lay.width(), Align::Min);
            // When the game isn't found, the way to show where it is.
            if snap.game == GameState::NotFound {
                let top = pos2(lay.left, lay.y(320.0) - 34.0);
                choose_folder(app, ui, p, top);
                bottom = top.y - 4.0;
            }
        }
    }
    Rect::from_min_max(big.min, pos2(lay.right, bottom))
}
