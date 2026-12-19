//! The interface around both characters: a bar above them, a boost in the dark column on each
//! side, and the download in the sea below. Without a download the sea goes down, and shows more of
//! them.

use eframe::egui::{lerp, pos2, vec2, Align, Rect, Stroke, Ui};

use super::place::{Place, Shape};
use super::{choose_folder, moving, percent, progress_of, App, Progress};
use crate::engine::{GameState, Snapshot};
use crate::scene::pair::Stage;
use crate::theme::{self, Palette};
use crate::widgets as w;

pub const BAR_H: f32 = 44.0;
/// How far down the drawing the deep water starts when there is no download in it.
const LOW: f32 = 710.0;

/// The interface was drawn for a window of 1200 × 800 points: in others it stretches down with
/// the window, and its letters follow.
#[derive(Clone, Copy)]
pub struct Layout {
    pub stage: Stage,
    /// Points down the window for each one of the drawing's.
    down: f32,
    /// The size of the letters and the small pieces, for the drawing's.
    size: f32,
    /// The same across the window. (A small one doesn't get narrower columns: the letters only
    /// shrink a little.)
    across: f32,
    /// How far under the window's border the download's part is.
    away: f32,
}

impl Layout {
    pub fn new(screen: Rect, open: f32, idle: f32) -> Self {
        let (down, size) = super::sizes(screen);
        let across = size.max(1.0);
        let side = 206.0 * across;
        let deep = lerp(648.0..=LOW, idle) * down;
        Self {
            stage: Stage { bare: idle, ..Stage::new(screen, [side, side], [BAR_H, deep], open) },
            down,
            size,
            across,
            away: 120.0 * open.max(idle),
        }
    }

    /// A height in the drawing → the screen.
    fn y(&self, y: f32) -> f32 {
        self.stage.screen.top() + y * self.down
    }

    /// Both columns: the left one's texts stand by the window's left border, and the right one's
    /// by the other.
    fn place(&self, side: Align) -> Place {
        let screen = self.stage.screen;
        let away = 0.7 * self.stage.left * self.stage.open;
        let (margin, width) = (25.0 * self.across, 150.0 * self.across);
        let left = if side == Align::Min {
            screen.left() + margin - away
        } else {
            screen.right() - margin - width + away
        };
        Place {
            area: Rect::from_x_y_ranges(left..=left + width, self.y(92.0)..=self.y(534.0)),
            down: self.down,
            size: self.size,
            shape: Shape::Narrow(side),
        }
    }

    pub fn connection(&self) -> Place {
        self.place(Align::Min)
    }

    pub fn cdn(&self) -> Place {
        self.place(Align::Max)
    }

    /// In the sea, from one height of the drawing to another.
    fn sea(&self, top: f32, bottom: f32) -> Rect {
        let screen = self.stage.screen.x_range().shrink(25.0 * self.across);
        Rect::from_x_y_ranges(screen, self.y(top)..=self.y(bottom)).translate(vec2(0.0, self.away))
    }

    /// The row of tiles along the bottom, and the size of their numbers.
    pub fn tiles(&self) -> (Rect, f32) {
        let r = self.sea(744.0, 776.0);
        let r = Rect::from_center_size(r.center(), vec2(r.width(), 31.0 * self.size));
        (r, 17.0 * self.size)
    }
}

/// What the title bar stands on.
pub fn bar(ui: &Ui, p: &Palette, screen: Rect) {
    let r = screen.with_max_y(screen.top() + BAR_H);
    ui.painter().rect_filled(r, 0.0, p.background.gamma_multiply(0.96));
    ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.border_strong));
}

/// How far the download got, in the sea. Returns the area that tells more on hover.
pub fn download(app: &mut App, ui: &mut Ui, p: &Palette, lay: &Layout, snap: &Snapshot, t: f32) -> Rect {
    let painter = ui.painter().clone();
    let clock = app.animated().then_some(t);
    let sea = lay.sea(652.0, 726.0);
    let left = sea.left() + 10.0 * lay.across;
    let bar = |from: f32| {
        let h = 30.0 * lay.size;
        Rect::from_min_max(pos2(from, sea.bottom() - h), pos2(sea.right(), sea.bottom()))
    };
    match progress_of(snap) {
        Progress::Part { part, title, eta, files, speed, longest } => {
            // (Two digits are as tall as it.)
            let number = sea.with_min_x(left).with_max_x(left + 178.0 * lay.across);
            w::water_number(&painter, number, &percent(part), 1.1, t);
            // What it is about, in up to four lines beside it.
            let x = sea.left() + 202.0 * lay.across;
            let body = || theme::body(15.0 * lay.size);
            let column = (x + w::text_width(&painter, &longest, body()) + 24.0 * lay.across)
                .max(sea.left() + 380.0 * lay.across);
            let lines: Vec<String> = [title, eta, files, speed].into_iter().filter(|s| !s.is_empty()).collect();
            let pitch = 20.5 * lay.down;
            let first = sea.center().y - pitch * (lines.len() - 1) as f32 / 2.0;
            for (i, line) in lines.iter().enumerate() {
                let (font, color) = if i == 0 {
                    (theme::semi(16.0 * lay.size), p.title)
                } else {
                    (body(), p.text)
                };
                let at = pos2(x, first + pitch * i as f32);
                w::text(&painter, at, line, font, color, column - x - 10.0, Align::Min);
            }
            w::channel(&painter, p, &app.scene, bar(column), moving(ui, part), clock);
            sea
        }
        Progress::Reading(title) => {
            let size = 36.0 * lay.size;
            let at = pos2(left, sea.bottom() - size * w::CAP);
            let said = w::headline(&painter, at, &title.replace('\n', " "), size, p.title, sea.width());
            w::channel_busy(&painter, p, bar(said.right() + 34.0 * lay.across), clock);
            sea
        }
        Progress::State(title, sub) => {
            let size = 40.0 * lay.size;
            let at = pos2(left, sea.top());
            let title = w::headline(&painter, at, &title.replace('\n', " "), size, p.title, sea.width());
            let at = pos2(left, lay.sea(706.0, 706.0).top());
            let font = theme::body(16.0 * lay.size);
            let sub = w::paragraph(&painter, at, &sub, font, p.text, sea.right() - left, Align::Min);
            let said = Rect::from_min_max(sea.min, pos2(title.right().max(sub.right()), sub.bottom()));
            // When the game isn't found, the way to show where it is.
            if snap.game == GameState::NotFound {
                choose_folder(app, ui, p, pos2(said.right() + 40.0 * lay.across, sea.center().y - 17.0));
            }
            said
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Pos2;

    #[test]
    fn the_columns_stay_in_the_dark_and_out_of_the_sea() {
        for (w, h) in [(1200.0, 800.0), (1060.0, 720.0), (1920.0, 1032.0), (2560.0, 1400.0), (1060.0, 1300.0)] {
            for idle in [0.0, 1.0] {
                let lay = Layout::new(Rect::from_min_size(Pos2::ZERO, vec2(w, h)), 0.0, idle);
                let (left, right) = (lay.connection().area, lay.cdn().area);
                for y in [left.top(), left.bottom()] {
                    let [a, b] = lay.stage.borders(y);
                    assert!(left.right() + 8.0 < a && right.left() - 8.0 > b, "{w}x{h} {idle} at {y}: {a} {b}");
                }
                assert!(left.bottom() < lay.stage.crests(), "{w}x{h} {idle}: the crests pass over the charts");
            }
            let lay = Layout::new(Rect::from_min_size(Pos2::ZERO, vec2(w, h)), 0.0, 0.0);
            let (tiles, _) = lay.tiles();
            assert!(tiles.bottom() < h - 12.0, "{w}x{h}");
            assert!(tiles.top() > lay.sea(652.0, 726.0).bottom() + 8.0, "{w}x{h}");
        }
    }
}
