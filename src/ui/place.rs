//! The room for one of the boosts: its name with the state and the switch, four numbers and a
//! chart. Or, in their place, a few words with a button, or a list of steps.
//!
//! It is either a wide part of a column, with things side by side, or a narrow column with one
//! under the other.

use eframe::egui::{pos2, vec2, Align, Color32, CursorIcon, Id, Rect, Response, Sense, Ui};

use crate::theme::{self, ic, Palette};
use crate::widgets as w;

#[derive(Clone, Copy, PartialEq)]
pub enum Shape {
    Wide,
    /// The texts stand by one of its borders.
    Narrow(Align),
}

#[derive(Clone, Copy)]
pub struct Place {
    /// From the middle of the name to the foot of the chart.
    pub area: Rect,
    /// Points down the window for each one of the drawing's.
    pub down: f32,
    /// The size of the letters, for the drawing's.
    pub size: f32,
    pub shape: Shape,
}

/// A step of a list: whether it's done, what to do, and the button that does it.
pub struct Step {
    pub done: bool,
    pub label: &'static str,
    pub action: Option<&'static str>,
}

impl Place {
    fn y(&self, y: f32) -> f32 {
        self.area.top() + y * self.down
    }

    fn align(&self) -> Align {
        match self.shape {
            Shape::Wide => Align::Min,
            Shape::Narrow(side) => side,
        }
    }

    /// Where its texts start (or end, when they stand by the right border).
    fn x(&self) -> f32 {
        if self.align() == Align::Max {
            self.area.right()
        } else {
            self.area.left()
        }
    }

    /// The name with the state and, if there is one (`on`), the switch. Returns whether the
    /// switch was clicked, and the line itself, to tell what the state means.
    #[allow(clippy::too_many_arguments)]
    pub fn name(
        &self,
        ui: &mut Ui,
        p: &Palette,
        id: &str,
        title: &str,
        (state, color): (&str, Color32),
        on: Option<bool>,
    ) -> (bool, Response) {
        let painter = ui.painter().clone();
        let area = self.area;
        let side = self.align();
        let room = area.width();
        let body = theme::body(16.0 * self.size);
        // Where the switch and the state go.
        let (switch, at, side, room) = match self.shape {
            Shape::Wide => {
                let name = theme::semi(18.5 * self.size);
                let name = w::text(&painter, pos2(area.left(), area.top()), title, name, p.title, room, side);
                let switch = pos2(area.right() - w::SWITCH.x / 2.0, area.top());
                let right = if on.is_some() { area.right() - w::SWITCH.x - 10.0 } else { area.right() };
                (switch, pos2(right, area.top()), Align::Max, right - name.right() - 10.0)
            }
            Shape::Narrow(side) => {
                let name = theme::semi(19.0 * self.size);
                w::text(&painter, pos2(self.x(), area.top()), title, name, p.title, room + 24.0, side);
                let y = self.y(41.0);
                let taken = if on.is_some() { w::SWITCH.x + 10.0 } else { 0.0 };
                if side == Align::Max {
                    // The state by the border, and the switch before it.
                    let width = w::text_width(&painter, state, body.clone());
                    let switch = pos2(area.right() - width - 10.0 - w::SWITCH.x / 2.0, y);
                    (switch, pos2(area.right(), y), side, room - taken)
                } else {
                    let switch = pos2(area.left() + w::SWITCH.x / 2.0, y);
                    (switch, pos2(area.left() + taken, y), side, room - taken)
                }
            }
        };
        let mut clicked = false;
        if let Some(on) = on {
            let r = Rect::from_center_size(switch, w::SWITCH);
            clicked = ui
                .interact(r.expand(4.0), Id::unique(("boost-switch", id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(if on {
                    tr!("Desligar o boost", "Switch the boost off")
                } else {
                    tr!("Ligar o boost", "Switch the boost on")
                })
                .clicked();
            w::toggle_switch(ui, p, switch, on, Id::unique(("boost-switch-anim", id)));
        }
        let said = w::text(&painter, at, state, body, color, room, side);
        let line = match self.shape {
            Shape::Wide => Rect::from_x_y_ranges(area.left()..=at.x, at.y - 14.0..=at.y + 14.0),
            Shape::Narrow(_) => said.expand(4.0),
        };
        (clicked, ui.interact(line, Id::unique(("boost-state", id)), Sense::hover()))
    }

    /// Four numbers, each under its name. Returns the space for the chart below them.
    pub fn figures(&self, ui: &Ui, p: &Palette, numbers: [(&str, String, Color32); 4]) -> Rect {
        let painter = ui.painter();
        let area = self.area;
        match self.shape {
            Shape::Wide => {
                let at = [0.0, 0.247, 0.527, 0.802, 1.04];
                for (i, (label, value, color)) in numbers.iter().enumerate() {
                    let x = area.left() + area.width() * at[i];
                    let room = area.width() * (at[i + 1] - at[i]) - 8.0;
                    let (name, number) = (theme::body(13.5 * self.size), theme::semi(18.5 * self.size));
                    w::text(painter, pos2(x, self.y(35.0)), label, name, p.muted, room, Align::Min);
                    w::text(painter, pos2(x, self.y(58.0)), value, number, *color, room, Align::Min);
                }
                area.with_min_y(self.y(83.0))
            }
            Shape::Narrow(side) => {
                for (i, (label, value, color)) in numbers.iter().enumerate() {
                    let y = 93.0 + 74.0 * i as f32;
                    let (name, number) = (theme::body(15.0 * self.size), theme::semi(25.0 * self.size));
                    w::text(painter, pos2(self.x(), self.y(y)), label, name, p.muted, area.width(), side);
                    w::text(painter, pos2(self.x(), self.y(y + 28.0)), value, number, *color, area.width(), side);
                }
                area.with_min_y(self.y(393.0))
            }
        }
    }

    /// A few words in place of the numbers. Returns where a button under them starts.
    pub fn message(&self, ui: &Ui, p: &Palette, s: &str) -> f32 {
        let font = theme::body(15.0 * self.size);
        let y = if self.shape == Shape::Wide { 27.0 } else { 86.0 };
        let at = pos2(self.x(), self.y(y));
        let said = w::paragraph(ui.painter(), at, s, font, p.text, self.area.width(), self.align());
        match self.shape {
            Shape::Wide => self.area.bottom() - 34.0,
            Shape::Narrow(_) => said.bottom() + 16.0,
        }
    }

    /// The button under a message, `width` across if there is room for it.
    pub fn button(&self, top: f32, width: f32) -> Rect {
        // (Only the charts, at the foot of a narrow column, need it to be that narrow.)
        let width = width.min(self.area.width() + 22.0 * self.size);
        let left = if self.align() == Align::Max { self.area.right() - width } else { self.area.left() };
        Rect::from_min_size(pos2(left, top), vec2(width, 34.0))
    }

    /// The cross that takes a list of steps away, at the end of its title.
    pub fn close(&self, ui: &mut Ui, p: &Palette, hint: &str, id: &str) -> bool {
        // (The narrow column is wider up there.)
        let x = self.area.right() + if self.shape == Shape::Wide { -9.0 } else { 10.0 * self.size };
        w::icon_button(ui, p, pos2(x, self.area.top()), ic::CLOSE, 11.0, hint, id).clicked()
    }

    /// A list of steps in place of the numbers. Returns the one whose button was clicked, and
    /// the text of the first one, to tell more about it.
    pub fn steps(&self, ui: &mut Ui, p: &Palette, steps: &[Step]) -> (Option<usize>, Option<Response>) {
        let current = steps.iter().position(|s| !s.done);
        let size = 14.5 * self.size;
        let (mut clicked, mut first) = (None, None);
        // (The steps have a little more room than the numbers.)
        let area = match self.shape {
            Shape::Wide => Rect::from_min_max(pos2(self.area.left(), self.y(19.0)), pos2(self.area.right(), self.y(143.0))),
            Shape::Narrow(_) => self.area.with_min_y(self.y(38.0)),
        };
        let mut y = area.top();
        for (i, step) in steps.iter().enumerate() {
            let state = (step.done, current == Some(i));
            let (button, text) = if self.shape == Shape::Wide {
                let h = area.height() / steps.len() as f32;
                let row = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), h));
                y += h;
                w::step_row(ui, p, row, i + 1, state, step.label, step.action, size)
            } else {
                let at = pos2(area.left(), y);
                let (bottom, button, text) = w::step_block(ui, p, at, area.width(), i + 1, state, step.label, step.action, size);
                y = bottom + 20.0 * self.down;
                (button, text)
            };
            if button.is_some_and(|b| b.clicked()) {
                clicked = Some(i);
            }
            if i == 0 {
                first = Some(text);
            }
        }
        (clicked, first)
    }
}
