//! The interface's pieces: slanted plates and buttons, the big number and the channel that hold
//! water, the phase tiles that fill with it, switches, selectors and the two charts. Most draw
//! into a rect they are given; the `*_flow` versions take their place in a `Ui` (for the popups).
//!
//! Text is placed by the middle of its capitals, so that it lines up with icons and switches.

use std::f32::consts::TAU;
use std::hash::Hash;
use std::sync::Arc;

use eframe::egui::{
    self, epaint::Vertex, lerp, pos2, text::LayoutJob, vec2, Align, Color32, CornerRadius,
    CursorIcon, FontId, Frame, Galley, Id, Margin, Mesh, Painter, Pos2, Rect, Response, RichText,
    Sense, Shadow, Shape, Stroke, StrokeKind, TextFormat, Ui, Vec2,
};

use crate::engine::game::PhaseState;
use crate::engine::PhaseView;
use crate::fmt;
use crate::relay::Request;
use crate::scene::Scene;
use crate::theme::{self, Palette};

/// How far a slanted piece leans: its top is this much of its height to the right of its foot
/// (the same as the leaning numbers).
pub const LEAN: f32 = 0.25;
/// The height of the capitals and digits of the interface's font, for its size.
pub const CAP: f32 = 0.71;

/// The water's colors, from the light on its surface to the deep.
const FOAM: Color32 = Color32::from_rgb(0xe6, 0xfb, 0xff);
const SHALLOW: Color32 = Color32::from_rgb(0x66, 0xd6, 0xf2);
const DEEP: Color32 = Color32::from_rgb(0x2c, 0x93, 0xcf);
const ABYSS: Color32 = Color32::from_rgb(0x1c, 0x62, 0xa4);

// ---------------------------------------------------------------------------------------
// Color and light.

/// Additive light: a premultiplied color with zero alpha adds to what is below.
pub fn light(c: Color32, k: f32) -> Color32 {
    let k = k.clamp(0.0, 1.0);
    Color32::from_rgba_premultiplied(
        (c.r() as f32 * k) as u8,
        (c.g() as f32 * k) as u8,
        (c.b() as f32 * k) as u8,
        0,
    )
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

/// Elliptical radial gradient: `color` at the center, nothing at the edge. With an additive
/// color (see [`light`]) it is a glow.
pub fn radial(painter: &Painter, c: Pos2, r: Vec2, color: Color32) {
    const N: u32 = 40;
    const RINGS: [(f32, f32); 4] = [(0.25, 0.80), (0.5, 0.42), (0.75, 0.13), (1.0, 0.0)];
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color);
    for (f, a) in RINGS {
        for k in 0..N {
            let ang = k as f32 / N as f32 * TAU;
            mesh.colored_vertex(
                c + vec2(ang.cos() * r.x * f, ang.sin() * r.y * f),
                color.gamma_multiply(a),
            );
        }
    }
    for k in 0..N {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % N);
    }
    join_rings(&mut mesh, 1, N, RINGS.len() as u32);
    painter.add(mesh);
}

/// Triangles between `rings` rings of `n` vertices each, one after the other from `first`.
fn join_rings(mesh: &mut Mesh, first: u32, n: u32, rings: u32) {
    for ring in 0..rings - 1 {
        let a = first + ring * n;
        let b = a + n;
        for k in 0..n {
            let k2 = (k + 1) % n;
            mesh.add_triangle(a + k, b + k, a + k2);
            mesh.add_triangle(a + k2, b + k, b + k2);
        }
    }
}

/// A soft round glow of additive light.
pub fn glow(painter: &Painter, c: Pos2, r: f32, color: Color32, k: f32) {
    if k > 0.004 {
        radial(painter, c, vec2(r, r), light(color, k));
    }
}

/// A band of `color` from left to right, with the opacity at each stop (0..1 of the width).
pub fn horizontal_gradient(painter: &Painter, rect: Rect, color: Color32, stops: &[(f32, f32)]) {
    let mut mesh = Mesh::default();
    for &(x, a) in stops {
        let x = rect.left() + rect.width() * x;
        let c = color.gamma_multiply(a);
        mesh.colored_vertex(pos2(x, rect.top()), c);
        mesh.colored_vertex(pos2(x, rect.bottom()), c);
    }
    join_columns(&mut mesh, 0, 2, stops.len());
    painter.add(mesh);
}

/// Triangles between `columns` columns of `n` vertices each, one after the other from `first`.
fn join_columns(mesh: &mut Mesh, first: u32, n: u32, columns: usize) {
    for c in 1..columns as u32 {
        let (a, b) = (first + (c - 1) * n, first + c * n);
        for k in 0..n - 1 {
            mesh.add_triangle(a + k, b + k, a + k + 1);
            mesh.add_triangle(a + k + 1, b + k, b + k + 1);
        }
    }
}

/// A thin line of light between two parts of the interface, fading at both ends.
pub fn divide(painter: &Painter, p: &Palette, x: egui::Rangef, y: f32) {
    let r = Rect::from_x_y_ranges(x, y - 0.6..=y + 0.6);
    let stops = [(0.0, 0.10), (0.35, 0.75), (0.6, 0.55), (1.0, 0.0)];
    horizontal_gradient(painter, r, p.water, &stops);
}

// ---------------------------------------------------------------------------------------
// Text.

/// Where the first line's capitals stand, from the text's top.
fn baseline(galley: &Galley) -> Option<f32> {
    let row = galley.rows.first()?;
    row.glyphs.first().map(|g| row.pos.y + g.pos.y)
}

/// One line of text with the middle of its capitals at `at.y`, cut with "…" at `max_w`. `align`
/// says which of its ends is at `at.x`. Returns its rect.
pub fn text(
    painter: &Painter,
    at: Pos2,
    s: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
    align: Align,
) -> Rect {
    let size = font.size;
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(10.0));
    let galley = painter.layout_job(job);
    let base = baseline(&galley).unwrap_or(size * 0.8);
    let w = galley.size().x;
    let x = match align {
        Align::Min => at.x,
        Align::Center => at.x - w / 2.0,
        Align::Max => at.x - w,
    };
    let rect = Rect::from_min_size(pos2(x, at.y + size * CAP / 2.0 - base), galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// The same, as long as it is. Returns the width.
pub fn label_at(painter: &Painter, x: f32, cy: f32, s: &str, font: FontId, color: Color32) -> f32 {
    text(painter, pos2(x, cy), s, font, color, f32::INFINITY, Align::Min).width()
}

/// Lines of text in `width`, the top of the first one's capitals at `at`, where they start (or
/// end, as `align` says). Returns their rect.
pub fn paragraph(painter: &Painter, at: Pos2, s: &str, font: FontId, color: Color32, width: f32, align: Align) -> Rect {
    let size = font.size;
    let mut job = LayoutJob::simple(s.to_owned(), font.clone(), color, width);
    job.halign = align;
    if let Some(section) = job.sections.first_mut() {
        section.format.line_height = Some(size * 1.38);
    }
    let galley = painter.layout_job(job);
    let base = baseline(&galley).unwrap_or(size * 0.8);
    let corner = pos2(at.x, at.y + size * CAP - base);
    let rect = galley.rect.translate(corner.to_vec2());
    painter.galley(corner, galley, color);
    rect
}

/// Draws an icon with the center of the drawing (the glyph's "ink") at `center`: Segoe Fluent
/// puts each icon at a different height in its line.
pub fn icon_at(painter: &Painter, center: Pos2, c: char, size: f32, color: Color32) {
    let galley = painter.layout_no_wrap(c.to_string(), theme::icon_font(size), color);
    let ink = galley.rows.first().and_then(|r| {
        r.glyphs.first().map(|g| {
            Rect::from_min_size(r.pos + g.pos.to_vec2() + g.uv_rect.offset, g.uv_rect.size)
        })
    });
    let corner = match ink {
        Some(t) if t.width() > 0.5 => center - t.center().to_vec2(),
        _ => center - galley.size() / 2.0,
    };
    painter.galley(corner, galley, color);
}

pub fn text_width(painter: &Painter, s: &str, font: FontId) -> f32 {
    painter
        .layout_no_wrap(s.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

/// Leaning letters, for what matters most on the screen. Each line leans around its baseline:
/// egui's italics lean every letter around its own foot, which pushes a "g" to the right.
fn leaning(painter: &Painter, s: &str, size: f32, color: Color32, width: f32) -> Galley {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    job.append(
        s,
        0.0,
        TextFormat {
            font_id: theme::title(size),
            color,
            line_height: Some(size * 1.08),
            ..TextFormat::default()
        },
    );
    let mut galley = Galley::clone(&painter.layout_job(job));
    for placed in &mut galley.rows {
        let row = Arc::make_mut(&mut placed.row);
        let Some(base) = row.glyphs.first().map(|g| g.pos.y) else {
            continue;
        };
        for v in &mut row.visuals.mesh.vertices[row.visuals.glyph_vertex_range.clone()] {
            v.pos.x += LEAN * (base - v.pos.y);
        }
        row.visuals.mesh_bounds = row.visuals.mesh.calc_bounds();
    }
    galley
}

/// A big leaning line, or two, with the top of the first one's capitals at `at`. Returns its rect.
pub fn headline(painter: &Painter, at: Pos2, s: &str, size: f32, color: Color32, width: f32) -> Rect {
    let galley = leaning(painter, s, size, color, width);
    let base = baseline(&galley).unwrap_or(size * 0.8);
    let rect = Rect::from_min_size(pos2(at.x, at.y + size * CAP - base), galley.size());
    painter.galley(rect.min, Arc::new(galley), color);
    rect
}

/// The water inside a full number, in facets like painted water: light ones and dark ones, over a
/// blue that gets deeper below, and thin glints of light. They wander with `t`. `x` and `y` in
/// hundredths of the letters' size, `y` down from the top of the capitals.
fn painted_water(x: f32, y: f32, t: f32) -> Color32 {
    let cut = |wave: f32, from: f32, to: f32| ((0.5 + 0.5 * wave.sin() - from) / (to - from)).clamp(0.0, 1.0);
    let bend = (y * 0.060 + t * 0.8).sin() * 0.9 + (x * 0.050 - t * 0.5).sin() * 0.8;
    let one = x * 0.060 + y * 0.105 + bend + t * 0.45;
    let two = x * 0.090 - y * 0.065 - bend * 1.2 - t * 0.35;
    let c = mix(mix(SHALLOW, FOAM, 0.30), DEEP, (y / 71.0).clamp(0.0, 1.0));
    let c = mix(c, ABYSS, 0.55 * cut(two, 0.62, 0.80));
    let c = mix(c, SHALLOW, 0.75 * cut(one, 0.52, 0.64));
    mix(c, FOAM, cut(one, 0.84, 0.94).max(0.8 * cut(two + 2.6, 0.93, 0.99)))
}

/// A big leaning number with water inside, up to `level` (0..1 of its height), in `r`: as tall as
/// it, or as wide, whichever comes first, and standing on its bottom.
pub fn water_number(painter: &Painter, r: Rect, s: &str, level: f32, t: f32) {
    let fit = |size: f32| leaning(painter, s, size, Color32::WHITE, f32::INFINITY);
    let mut size = r.height() / CAP;
    let mut galley = fit(size);
    // (What leans out on the right counts too.)
    let width = galley.size().x + size * CAP * LEAN * 0.6;
    if width > r.width() {
        size = (size * r.width() / width).floor();
        galley = fit(size);
    }
    let Some(base) = baseline(&galley) else {
        return;
    };
    // (The first digit's foot on the left border, and not the empty space before it.)
    let foot = galley.rows.first().and_then(|row| {
        let first = row.visuals.glyph_vertex_range.start;
        row.visuals.mesh.vertices.get(first + 2).map(|v| v.pos.x)
    });
    let corner = pos2(r.left() - foot.unwrap_or(0.0), r.bottom() - base);
    let cap = size * CAP;
    let surface = r.bottom() - cap * level;
    let ripple = (size * 0.016).max(0.8);
    // Half a pixel: the colors meet without steps.
    let soft = 0.5 / painter.pixels_per_point();
    // Two sheets of water, the farther one a little higher.
    let front = |x: f32| surface + ((x * 0.060 - t * 2.6).sin() + 0.5 * (x * 0.13 + t * 1.7).sin()) * ripple;
    let back = |x: f32| surface - ripple * 2.2 + ((x * 0.050 + t * 1.9 + 2.0).sin() + 0.4 * (x * 0.11 - t * 2.2).sin()) * ripple;

    for placed in &mut galley.rows {
        let offset = corner.to_vec2() + placed.pos.to_vec2();
        let row = Arc::make_mut(&mut placed.row);
        let quads = row.visuals.mesh.vertices[row.visuals.glyph_vertex_range.clone()].to_vec();
        let mut mesh = Mesh::with_texture(row.visuals.mesh.texture_id);
        // Each glyph is a quad: top left, top right, bottom left, bottom right.
        for q in quads.chunks_exact(4) {
            let columns = ((q[1].pos.x - q[0].pos.x) / 5.0).ceil().max(1.0) as usize;
            let first = mesh.vertices.len() as u32;
            if level >= 1.0 {
                const ROWS: u32 = 44;
                let columns = columns * 3;
                for i in 0..=columns {
                    let a = i as f32 / columns as f32;
                    let (top, foot) = (between(&q[0], &q[1], a), between(&q[2], &q[3], a));
                    for j in 0..=ROWS {
                        let v = between(&top, &foot, j as f32 / ROWS as f32);
                        let (x, y) = (v.pos.x * 100.0 / size, (v.pos.y + offset.y - r.bottom() + cap) * 100.0 / size);
                        mesh.vertices.push(Vertex { color: painted_water(x, y, t), ..v });
                    }
                }
                join_columns(&mut mesh, first, ROWS + 1, columns + 1);
                continue;
            }
            for i in 0..=columns {
                let a = i as f32 / columns as f32;
                let (top, foot) = (between(&q[0], &q[1], a), between(&q[2], &q[3], a));
                let height = (foot.pos.y - top.pos.y).max(0.1);
                let down = |y: f32| ((y - offset.y - top.pos.y) / height).clamp(0.0, 1.0);
                let x = lerp(top.pos.x..=foot.pos.x, down(surface)) + offset.x;
                let near = front(x);
                let far = back(x).min(near - 2.0 * soft);
                let shades = [
                    (0.0, Color32::WHITE),
                    (down(far - soft), Color32::from_rgb(0xe8, 0xf1, 0xfb)),
                    (down(far + soft), Color32::from_rgb(0xa9, 0xe4, 0xf6)),
                    (down(near - soft), Color32::from_rgb(0x93, 0xdd, 0xf4)),
                    (down(near + soft), FOAM),
                    (down(near + soft + size * 0.02), SHALLOW),
                    (1.0, DEEP),
                ];
                for (k, color) in shades {
                    mesh.vertices.push(Vertex { color, ..between(&top, &foot, k) });
                }
            }
            join_columns(&mut mesh, first, 7, columns + 1);
        }
        row.visuals.glyph_vertex_range = 0..mesh.vertices.len();
        row.visuals.glyph_index_start = 0;
        row.visuals.mesh = mesh;
    }
    painter.galley(corner, Arc::new(galley), Color32::WHITE);
}

fn between(a: &Vertex, b: &Vertex, t: f32) -> Vertex {
    Vertex {
        pos: a.pos.lerp(b.pos, t),
        uv: a.uv.lerp(b.uv, t),
        color: a.color,
    }
}

/// A small heading over a group in a popup.
pub fn heading(ui: &mut Ui, p: &Palette, s: &str) {
    ui.add_space(7.0);
    ui.label(RichText::new(s).font(theme::semi(13.0)).color(p.link));
    ui.add_space(1.0);
}

// ---------------------------------------------------------------------------------------
// Surfaces.

/// The outline of a slanted piece inside `r`, its corners rounded, clockwise from the top left.
pub fn slant(r: Rect, radius: f32) -> Vec<Pos2> {
    let lean = LEAN * r.height();
    let corners = [
        pos2(r.left() + lean, r.top()),
        r.right_top(),
        pos2(r.right() - lean, r.bottom()),
        r.left_bottom(),
    ];
    let radius = radius.min(r.height() / 2.0).min((r.width() - lean) / 2.0);
    let mut out = Vec::with_capacity(20);
    for i in 0..4 {
        let c = corners[i];
        let from = c + (corners[(i + 3) % 4] - c).normalized() * radius;
        let to = c + (corners[(i + 1) % 4] - c).normalized() * radius;
        for k in 0..=4 {
            let t = k as f32 / 4.0;
            out.push(from.lerp(c, t).lerp(c.lerp(to, t), t));
        }
    }
    out
}

/// A slanted piece.
pub fn plate(painter: &Painter, r: Rect, radius: f32, fill: Color32, stroke: Stroke) {
    painter.add(Shape::convex_polygon(slant(r, radius), fill, stroke));
}

/// Light around a slanted piece, `size` points out.
pub fn halo(painter: &Painter, r: Rect, radius: f32, size: f32, color: Color32, k: f32) {
    const RINGS: [(f32, f32); 5] = [(0.0, 1.0), (0.2, 0.52), (0.45, 0.22), (0.72, 0.06), (1.0, 0.0)];
    let mut mesh = Mesh::default();
    let mut n = 0;
    for (d, a) in RINGS {
        let ring = slant(r.expand(size * d), radius + size * d);
        n = ring.len() as u32;
        for pt in ring {
            mesh.colored_vertex(pt, light(color, k * a));
        }
    }
    join_rings(&mut mesh, 0, n, RINGS.len() as u32);
    painter.add(mesh);
}

/// Water in a slanted piece: from its left border to `head` (0..1 across), up to `level` (0..1 of
/// its height), with waves `swell` points tall (none once it is full).
#[allow(clippy::too_many_arguments)]
fn pool(painter: &Painter, r: Rect, radius: f32, head: f32, level: f32, swell: f32, t: f32, strength: f32) {
    let lean = LEAN * r.height();
    let width = r.width() - lean;
    let end = width * head.clamp(0.0, 1.0);
    if end < 1.0 || level <= 0.0 {
        return;
    }
    let swell = if level < 1.0 { swell } else { 0.0 };
    // Where its foot stands: every few points, and closer together around the corners.
    let mut feet: Vec<f32> = (0..4).map(|i| radius * i as f32 / 4.0).collect();
    let steps = ((width - 2.0 * radius) / 4.0).ceil().max(1.0) as usize;
    feet.extend((0..=steps).map(|i| radius + (width - 2.0 * radius) * i as f32 / steps as f32));
    feet.extend((1..=4).map(|i| width - radius * (1.0 - i as f32 / 4.0)));
    feet.retain(|x| *x < end);
    feet.push(end);

    // How far the round corners pull the border in there.
    let inset = |x: f32| {
        let dx = (radius - x.min(width - x)).clamp(0.0, radius);
        radius - (radius * radius - dx * dx).max(0.0).sqrt()
    };
    let place = |x: f32, up: f32| pos2(r.left() + x + LEAN * up, r.bottom() - up);
    let mut mesh = Mesh::default();
    let mut surface = Vec::with_capacity(feet.len());
    for &x in &feet {
        let d = inset(x);
        let at = r.left() + x;
        let wave = ((at * 0.16 - t * 3.0).sin() + 0.55 * (at * 0.075 + t * 2.1).sin()) * swell;
        let top = (r.height() * level + wave).clamp(d, r.height() - d);
        let deep = (top - r.height() * 0.45).max(d);
        mesh.colored_vertex(place(x, top), SHALLOW.gamma_multiply(strength));
        mesh.colored_vertex(place(x, deep), mix(SHALLOW, DEEP, 0.75).gamma_multiply(strength));
        mesh.colored_vertex(place(x, d), DEEP.gamma_multiply(strength));
        surface.push(place(x, top));
    }
    join_columns(&mut mesh, 0, 3, feet.len());
    painter.add(mesh);
    if level < 1.0 {
        painter.add(Shape::line(surface, Stroke::new(1.4, FOAM.gamma_multiply(strength))));
    }
}

/// The frame of the popups.
pub fn menu_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(18))
        .shadow(Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: p.shadow,
        })
}

/// A thin line across a `Ui`.
pub fn divider(ui: &mut Ui, p: &Palette) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    divide(ui.painter(), p, r.x_range(), r.center().y);
}

// ---------------------------------------------------------------------------------------
// Buttons.

/// An icon-only button centered on `center`.
pub fn icon_button(
    ui: &mut Ui,
    p: &Palette,
    center: Pos2,
    c: char,
    size: f32,
    hint: &str,
    id: impl Hash + std::fmt::Debug,
) -> Response {
    let side = size + 18.0;
    let rect = Rect::from_center_size(center, vec2(side, side));
    let resp = ui
        .interact(rect, Id::unique(("icon-button", id)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), p.highlight);
    }
    let color = if resp.hovered() { p.title } else { p.text };
    icon_at(painter, center, c, size, color);
    resp.on_hover_text(hint)
}

/// A title-bar button: minimize and close.
pub fn window_button(ui: &mut Ui, p: &Palette, r: Rect, c: char, close: bool, id: &str) -> Response {
    let resp = ui.interact(r, Id::unique(("window-button", id)), Sense::click());
    let mut color = p.text;
    if resp.hovered() {
        let fill = if close {
            Color32::from_rgb(0xc4, 0x2b, 0x1c)
        } else {
            p.highlight
        };
        ui.painter().rect_filled(r, CornerRadius::same(8), fill);
        if close {
            color = Color32::WHITE;
        }
    }
    icon_at(ui.painter(), r.center(), c, 12.0, color);
    resp
}

const BUTTON_FONT: f32 = 15.0;

pub fn accent_width(painter: &Painter, label: &str) -> f32 {
    text_width(painter, label, theme::semi(BUTTON_FONT)) + 48.0
}

/// The primary button: a slanted plate in the accent color.
pub fn accent_button(ui: &mut Ui, p: &Palette, r: Rect, label: &str, id: &str) -> Response {
    let resp = ui
        .interact(r, Id::unique(("accent", id)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    accent_plate(painter, p, r, resp.hovered());
    text(painter, r.center(), label, theme::semi(BUTTON_FONT), p.accent_text, r.width(), Align::Center);
    resp
}

fn accent_plate(painter: &Painter, p: &Palette, r: Rect, hovered: bool) {
    let (k, fill) = if hovered {
        (0.55, mix(p.accent, Color32::WHITE, 0.30))
    } else {
        (0.30, p.accent)
    };
    halo(painter, r, 5.0, 11.0, p.accent, k);
    plate(painter, r, 5.0, fill, Stroke::NONE);
}

pub fn soft_width(painter: &Painter, label: &str) -> f32 {
    text_width(painter, label, theme::semi(14.5)) + 62.0
}

fn soft_plate(painter: &Painter, p: &Palette, r: Rect, hovered: bool) {
    let (fill, stroke) = if hovered {
        (p.selected, p.accent.gamma_multiply(0.7))
    } else {
        (p.glass, p.border_strong)
    };
    plate(painter, r, 5.0, fill, Stroke::new(1.2, stroke));
}

fn paint_soft(painter: &Painter, p: &Palette, r: Rect, hovered: bool, c: char, label: &str) {
    soft_plate(painter, p, r, hovered);
    let cy = r.center().y;
    let x = r.left() + LEAN * r.height() / 2.0;
    icon_at(painter, pos2(x + 20.0, cy), c, 14.0, p.text);
    label_at(painter, x + 35.0, cy, label, theme::semi(14.5), p.text);
}

/// A quiet button with an icon and a label, taking its place in a `Ui`.
pub fn soft_flow(ui: &mut Ui, p: &Palette, c: char, label: &str) -> Response {
    let w = soft_width(ui.painter(), label);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    paint_soft(ui.painter(), p, r, resp.hovered(), c, label);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// The same in a rect.
pub fn soft_button(ui: &mut Ui, p: &Palette, r: Rect, c: char, label: &str, id: &str) -> Response {
    let resp = ui
        .interact(r, Id::unique(("soft", id)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint_soft(ui.painter(), p, r, resp.hovered(), c, label);
    resp
}

/// A step of a short list: its number (a check mark once done), what to do, and the button that
/// does it, if there is one. The step to take `now` stands out. Returns the button, and the text
/// to tell more about it.
#[allow(clippy::too_many_arguments)]
pub fn step_row(
    ui: &mut Ui,
    p: &Palette,
    row: Rect,
    n: usize,
    (done, now): (bool, bool),
    label: &str,
    action: Option<&str>,
    size: f32,
) -> (Option<Response>, Response) {
    let painter = ui.painter().clone();
    let cy = row.center().y;
    let mark = Rect::from_min_size(pos2(row.left(), cy - 10.0), vec2(26.0, 20.0));
    step_mark(&painter, p, mark, n, (done, now));

    let mut right = row.right();
    let button = action.map(|action| {
        let w = step_button_width(&painter, action, size);
        let r = Rect::from_min_size(pos2(right - w, cy - 13.0), vec2(w, 26.0));
        right = r.left() - 6.0;
        step_button(ui, p, r, n, now, action, size)
    });

    let x = mark.right() + 9.0;
    let color = if done { p.muted } else { p.text };
    let r = text(&painter, pos2(x, cy), label, theme::body(size), color, right - x, Align::Min);
    (button, ui.interact(r, Id::unique(("step-text", n)), Sense::hover()))
}

/// The same in a narrow column, with its top left corner at `at`: what to do in as many lines as
/// it takes, and the button under them. Returns where it ends too.
#[allow(clippy::too_many_arguments)]
pub fn step_block(
    ui: &mut Ui,
    p: &Palette,
    at: Pos2,
    width: f32,
    n: usize,
    (done, now): (bool, bool),
    label: &str,
    action: Option<&str>,
    size: f32,
) -> (f32, Option<Response>, Response) {
    let painter = ui.painter().clone();
    let mark = Rect::from_min_size(at, vec2(26.0, 20.0));
    step_mark(&painter, p, mark, n, (done, now));
    let x = mark.right() + 9.0;
    let color = if done { p.muted } else { p.text };
    let first = pos2(x, mark.center().y - size * CAP / 2.0);
    let r = paragraph(&painter, first, label, theme::body(size), color, at.x + width - x, Align::Min);
    let mut bottom = r.bottom().max(mark.bottom());
    let button = action.map(|action| {
        let place = Rect::from_min_size(pos2(x, bottom + 5.0), vec2(step_button_width(&painter, action, size), 26.0));
        bottom = place.bottom();
        step_button(ui, p, place, n, now, action, size)
    });
    (bottom, button, ui.interact(r, Id::unique(("step-text", n)), Sense::hover()))
}

fn step_mark(painter: &Painter, p: &Palette, r: Rect, n: usize, (done, now): (bool, bool)) {
    if done {
        plate(painter, r, 3.5, p.water.gamma_multiply(0.20), Stroke::new(1.0, p.water.gamma_multiply(0.45)));
        icon_at(painter, r.center(), theme::ic::CHECK, 11.0, p.water);
        return;
    }
    let color = if now {
        plate(painter, r, 3.5, p.accent, Stroke::NONE);
        p.accent_text
    } else {
        plate(painter, r, 3.5, p.glass, Stroke::new(1.0, p.border_strong));
        p.muted
    };
    text(painter, r.center(), &n.to_string(), theme::semi(12.5), color, 20.0, Align::Center);
}

/// (The buttons of a list are equally wide.)
fn step_button_width(painter: &Painter, action: &str, size: f32) -> f32 {
    (text_width(painter, action, theme::semi(size - 0.5)) + 30.0).max(78.0)
}

fn step_button(ui: &mut Ui, p: &Palette, r: Rect, n: usize, now: bool, action: &str, size: f32) -> Response {
    let resp = ui
        .interact(r, Id::unique(("step", n)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    let color = if now {
        accent_plate(painter, p, r, resp.hovered());
        p.accent_text
    } else {
        soft_plate(painter, p, r, resp.hovered());
        p.text
    };
    text(painter, r.center(), action, theme::semi(size - 0.5), color, r.width(), Align::Center);
    resp
}

/// A selector: one slanted plate per option, the chosen one in the accent color. Returns the
/// clicked option, if it was another one.
pub fn selector(ui: &mut Ui, p: &Palette, w: f32, id: &str, choices: &[(bool, &str)]) -> Option<usize> {
    let h = 32.0;
    let (bbox, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let mut clicked = None;
    for (k, &(sel, name)) in choices.iter().enumerate() {
        let r = slot(bbox, k, choices.len(), 5.0);
        let resp = ui
            .interact(r, Id::unique(("selector", id, k)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let painter = ui.painter();
        if sel {
            plate(painter, r, 4.0, p.accent, Stroke::NONE);
        } else {
            soft_plate(painter, p, r, resp.hovered());
        }
        let color = if sel { p.accent_text } else { p.text };
        text(painter, r.center(), name, theme::semi(13.5), color, r.width() - 14.0, Align::Center);
        if resp.clicked() && !sel {
            clicked = Some(k);
        }
    }
    clicked
}

/// The place of the `k`-th of `n` slanted pieces side by side in `r`, `gap` points apart.
fn slot(r: Rect, k: usize, n: usize, gap: f32) -> Rect {
    let lean = LEAN * r.height();
    let pitch = (r.width() - lean + gap) / n as f32;
    let x = r.left() + pitch * k as f32;
    Rect::from_min_size(pos2(x, r.top()), vec2(pitch - gap + lean, r.height()))
}

pub const SWITCH: Vec2 = vec2(38.0, 20.0);

/// An on/off switch with a sliding knob (drawing only).
pub fn toggle_switch(ui: &Ui, p: &Palette, center: Pos2, on: bool, id: Id) {
    let t = ui.ctx().animate_bool(id, on);
    let r = Rect::from_center_size(center, SWITCH);
    let half = r.height() / 2.0;
    let painter = ui.painter();
    if t > 0.0 {
        let glow = Shadow {
            offset: [0, 0],
            blur: 12,
            spread: 0,
            color: p.accent.gamma_multiply(0.45 * t),
        };
        painter.add(glow.as_shape(r, CornerRadius::same(half as u8)));
    }
    painter.rect(
        r,
        CornerRadius::same(half as u8),
        mix(p.glass, mix(p.accent, DEEP, 0.35), t),
        Stroke::new(1.2, mix(p.border_strong, p.accent, t)),
        StrokeKind::Inside,
    );
    let x = r.left() + half + (r.width() - r.height()) * t;
    let knob = mix(p.muted, Color32::WHITE, t);
    painter.circle_filled(pos2(x, center.y), half - 3.0, knob);
}

/// A settings row: a name with a hint under it and a switch on the right; the whole row is
/// the button. Returns whether it was clicked.
pub fn switch_row(ui: &mut Ui, p: &Palette, title: &str, hint: &str, on: bool, id: &str) -> bool {
    let w = ui.available_width();
    let (row, resp) = ui.allocate_exact_size(vec2(w, 44.0), Sense::click());
    let painter = ui.painter();
    let cy = row.center().y;
    let text_w = w - 60.0;
    let name = if resp.hovered() { Color32::WHITE } else { p.title };
    text(painter, pos2(row.left(), cy - 9.0), title, theme::semi(14.5), name, text_w, Align::Min);
    text(painter, pos2(row.left(), cy + 10.0), hint, theme::body(12.5), p.dim, text_w, Align::Min);
    let at = pos2(row.right() - SWITCH.x / 2.0 - 1.0, cy);
    toggle_switch(ui, p, at, on, Id::unique(("switch", id)));
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

// ---------------------------------------------------------------------------------------
// Progress.

/// The slanted channel of a progress: the stream in it ends in a splash, until it gets to the end.
/// `t`: the clock, while things move.
pub fn channel(painter: &Painter, p: &Palette, scene: &Scene, r: Rect, frac: f32, t: Option<f32>) {
    const RADIUS: f32 = 3.5;
    let frac = frac.clamp(0.0, 1.0);
    track(painter, p, r, RADIUS);
    let clock = t.unwrap_or(0.0);
    // (The splash needs a little room to start with.)
    let width = r.width() - LEAN * r.height();
    let head = if frac >= 1.0 { 1.0 } else { frac.max(r.height() * 0.9 / width) };
    let wet = Rect::from_min_size(r.min, vec2(width * head + LEAN * r.height(), r.height()));
    halo(painter, wet, RADIUS, r.height() * 0.8, p.water, 0.28);
    let level = if frac >= 1.0 { 1.0 } else { 0.84 };
    pool(painter, r, RADIUS, head, level, r.height() * 0.05, clock, 1.0);
    outline(painter, p, r, RADIUS, 0.0);
    if frac < 1.0 {
        let foot = pos2(r.left() + width * head + r.height() * 0.55, r.bottom() - 0.5);
        // (Nothing of it comes out of the channel's other end.)
        let inside = painter.clip_rect().with_min_x(r.left() + 2.0);
        scene.foam(&painter.with_clip_rect(inside), foot, r.height() * 3.3, clock);
    }
}

/// A channel whose end isn't known yet: shallow water rolling from side to side.
pub fn channel_busy(painter: &Painter, p: &Palette, r: Rect, t: Option<f32>) {
    track(painter, p, r, 3.5);
    let t = t.unwrap_or(0.0);
    let level = 0.42 + 0.10 * (t * 1.4).sin();
    pool(painter, r, 3.5, 1.0, level, r.height() * 0.13, t * 1.6, 0.9);
    outline(painter, p, r, 3.5, 0.0);
}

fn track(painter: &Painter, p: &Palette, r: Rect, radius: f32) {
    plate(painter, r, radius, p.glass.gamma_multiply(0.55), Stroke::NONE);
    plate(painter, r, radius, Color32::from_white_alpha(14), Stroke::NONE);
}

/// The border of a piece that holds water, `lit` or not (0..1).
fn outline(painter: &Painter, p: &Palette, r: Rect, radius: f32, lit: f32) {
    let calm = mix(p.border_strong, p.water.gamma_multiply(0.6), 0.5);
    let color = mix(calm, mix(p.water, Color32::WHITE, 0.25), lit);
    let mut points = slant(r, radius);
    points.dedup();
    painter.add(Shape::closed_line(points, Stroke::new(1.2 + 0.6 * lit, color)));
}

// ---------------------------------------------------------------------------------------
// The phases.

const TILE_RADIUS: f32 = 5.0;

/// One tile per phase, side by side: downloading (filling with water up to its progress), done
/// (full) and waiting (empty), each with its number in letters of this `size`. Hovering a tile
/// tells its numbers.
#[allow(clippy::too_many_arguments)]
pub fn phase_tiles(ui: &mut Ui, p: &Palette, scene: &Scene, r: Rect, size: f32, phases: &[PhaseView], t: f32) {
    let k = r.height() / 46.0;
    for (i, ph) in phases.iter().enumerate() {
        let cell = tile(r, i, phases.len());
        let resp = ui.interact(cell, Id::unique(("phase-tile", i)), Sense::hover());
        let painter = ui.painter();
        let number = |off: Vec2, size: f32, color: Color32| {
            let room = cell.width() - LEAN * cell.height();
            let label = ph.n.to_string();
            text(painter, cell.center() + off, &label, theme::semi(size), color, room, Align::Center);
        };
        match ph.state {
            PhaseState::Done => {
                pool(painter, cell, TILE_RADIUS * k, 1.0, 1.0, 0.0, 0.0, 0.88);
                outline(painter, p, cell, TILE_RADIUS * k, 0.45);
                number(Vec2::ZERO, size, p.accent_text);
            }
            PhaseState::Active => {
                let frac = if ph.files > 0 {
                    ph.files_done as f32 / ph.files as f32
                } else {
                    0.0
                };
                let level = 0.16 + 0.72 * frac;
                halo(painter, cell, TILE_RADIUS * k, 13.0 * k, p.water, 0.55);
                plate(painter, cell, TILE_RADIUS * k, p.glass, Stroke::NONE);
                pool(painter, cell, TILE_RADIUS * k, 1.0, level, 1.3 * k, t, 0.95);
                outline(painter, p, cell, TILE_RADIUS * k, 1.0);
                // Where the water meets the far side.
                let up = cell.height() * level - 5.0 * k;
                let foot = pos2(cell.right() - LEAN * (cell.height() - up) + 2.0 * k, cell.bottom() - up);
                scene.foam(painter, foot, 34.0 * k, t);
                // Outlined, the number can be read over the water, the foam and the dark above them.
                for i in 0..8 {
                    let off = Vec2::angled(i as f32 * TAU / 8.0) * 1.3;
                    number(off, size * 1.05, p.accent_text.gamma_multiply(0.6));
                }
                number(Vec2::ZERO, size * 1.05, p.title);
            }
            PhaseState::Waiting => {
                waiting_tile(painter, p, cell);
                number(Vec2::ZERO, size, p.dim);
            }
        }
        if resp.hovered() {
            plate(ui.painter(), cell, TILE_RADIUS * k, p.highlight, Stroke::new(1.2, p.border_strong));
            resp.on_hover_text(phase_tip(ph));
        }
    }
}

/// The place of the `i`-th of `n` tiles in `r`.
fn tile(r: Rect, i: usize, n: usize) -> Rect {
    // (A handful of phases don't stretch over the whole window.)
    let part = (n as f32 / 10.0).min(1.0);
    let r = r.with_max_x(r.left() + r.width() * part);
    slot(r, i, n.max(1), 12.5 * r.height() / 46.0)
}

/// A phase still in line.
fn waiting_tile(painter: &Painter, p: &Palette, cell: Rect) {
    let radius = TILE_RADIUS * cell.height() / 46.0;
    plate(painter, cell, radius, p.glass, Stroke::new(1.2, p.border_strong.gamma_multiply(0.85)));
}

fn phase_tip(p: &PhaseView) -> String {
    let state = match p.state {
        PhaseState::Done => tr!("concluída", "done"),
        PhaseState::Active => tr!("baixando", "downloading"),
        PhaseState::Waiting => tr!("na fila", "waiting"),
    };
    let mut s = trf!("Fase {} — {}", "Phase {} — {}", p.n, state);
    if p.known {
        s += &trf!(
            "\n{} / {} arquivos · {}",
            "\n{} / {} files · {}",
            fmt::int(p.files_done as u64),
            fmt::int(p.files as u64),
            fmt::bytes_of(p.bytes_done, p.bytes)
        );
    }
    s
}

// ---------------------------------------------------------------------------------------
// The charts.

/// What a chart stands on, before there is anything to show.
fn ground(painter: &Painter, p: &Palette, r: Rect) {
    painter.hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.border));
}

/// The game's last requests to its server, a bar each, as tall as the time it took: in the
/// boost's color where a connection was ready. Newest on the right, with room for `capacity`.
/// Returns what the full height stands for, in seconds.
pub fn request_bars(painter: &Painter, p: &Palette, r: Rect, requests: &[Request], capacity: usize) -> f32 {
    ground(painter, p, r);
    // (Up to 5 s: one that got stuck shouldn't flatten the others.)
    let shown = &requests[requests.len().saturating_sub(capacity)..];
    let slowest = shown.iter().map(|q| q.ms).fold(0.0, f32::max) / 1000.0;
    let top = slowest.clamp(0.5, 5.0);
    let gap = r.width() / capacity as f32 * 0.38;
    let slot = (r.width() + gap) / capacity as f32;
    for (k, q) in shown.iter().rev().enumerate() {
        let right = r.right() - k as f32 * slot;
        let height = r.height() * (q.ms / 1000.0 / top).clamp(0.05, 1.0);
        let bar = Rect::from_min_max(pos2(right - slot + gap, r.bottom() - height), pos2(right, r.bottom()));
        let round = ((slot - gap) * 0.4).min(2.0) as u8;
        let corners = CornerRadius {
            nw: round,
            ne: round,
            sw: 0,
            se: 0,
        };
        painter.rect_filled(bar, corners, if q.ready { p.boost } else { p.water });
    }
    top
}

/// The game's speed over the last minutes: a line with a soft area under it, in the boost's color
/// while it was warming. Room for `capacity` samples, newest on the right; until there are that
/// many, the samples there are spread over the width (at least 12 slots). Returns what the full
/// height stands for, in files per second.
pub fn sparkline(
    painter: &Painter,
    p: &Palette,
    r: Rect,
    values: &[f32],
    boosted: &[bool],
    capacity: usize,
) -> f32 {
    ground(painter, p, r);
    let top = values.iter().copied().fold(0.0f32, f32::max).max(4.0) * 1.06;
    if values.len() < 2 {
        return top;
    }
    // At most one point every 4 points of the screen, each the mean of the samples around it.
    let n = values.len();
    let slots = n.clamp(12, capacity.max(12));
    let dx = r.width() / (slots - 1) as f32;
    let reach = (4.0 / dx).ceil().max(1.0) as usize;
    let mut knots: Vec<(Pos2, bool)> = Vec::new();
    let mut i = n;
    while i > 0 {
        let from = i.saturating_sub(reach);
        let mean = values[from..i].iter().sum::<f32>() / (i - from) as f32;
        let warm = boosted.get(i - 1).copied().unwrap_or(false);
        let x = r.right() - (n - i) as f32 * dx;
        knots.push((pos2(x.max(r.left()), r.bottom() - r.height() * (mean / top).clamp(0.0, 1.0)), warm));
        i = from;
    }
    knots.reverse();

    let color = |warm: bool| if warm { p.boost } else { p.water };
    let curve = smooth_line(&knots);
    let mut area = Mesh::default();
    for &(pt, warm) in &curve {
        let c = color(warm);
        area.colored_vertex(pt, c.gamma_multiply(0.46));
        area.colored_vertex(pos2(pt.x, r.bottom()), c.gamma_multiply(0.08));
    }
    join_columns(&mut area, 0, 2, curve.len());
    painter.add(area);
    // One line per stretch of the same color.
    let mut start = 0;
    for i in 1..=curve.len() {
        if i == curve.len() || curve[i].1 != curve[start].1 {
            let end = (i + 1).min(curve.len());
            let points: Vec<Pos2> = curve[start..end].iter().map(|k| k.0).collect();
            painter.add(Shape::line(points, Stroke::new(1.8, color(curve[start].1))));
            start = i;
        }
    }
    top
}

/// A curve through the knots that never goes past them (a monotone cubic).
fn smooth_line(knots: &[(Pos2, bool)]) -> Vec<(Pos2, bool)> {
    let n = knots.len();
    if n < 3 {
        return knots.to_vec();
    }
    let slope = |i: usize| {
        let (a, b) = (knots[i].0, knots[i + 1].0);
        (b.y - a.y) / (b.x - a.x).max(0.01)
    };
    let tangent = |i: usize| {
        if i == 0 {
            return slope(0);
        }
        if i == n - 1 {
            return slope(n - 2);
        }
        let (a, b) = (slope(i - 1), slope(i));
        if a * b <= 0.0 {
            0.0
        } else {
            2.0 * a * b / (a + b)
        }
    };
    let mut out = Vec::with_capacity(n * 4);
    for i in 0..n - 1 {
        let ((a, _), (b, warm)) = (knots[i], knots[i + 1]);
        let (ma, mb, w) = (tangent(i), tangent(i + 1), b.x - a.x);
        for k in 0..4 {
            let t = k as f32 / 4.0;
            let (t2, t3) = (t * t, t * t * t);
            let y = (2.0 * t3 - 3.0 * t2 + 1.0) * a.y
                + (t3 - 2.0 * t2 + t) * w * ma
                + (3.0 * t2 - 2.0 * t3) * b.y
                + (t3 - t2) * w * mb;
            out.push((pos2(a.x + w * t, y), warm));
        }
    }
    out.push(knots[n - 1]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_fill_the_row() {
        let r = Rect::from_min_size(pos2(33.0, 720.0), vec2(1133.0, 46.0));
        for n in [16, 22] {
            assert!((tile(r, 0, n).left() - r.left()).abs() < 0.01);
            assert!((tile(r, n - 1, n).right() - r.right()).abs() < 0.01);
            let gap = tile(r, 1, n).left() - (tile(r, 0, n).right() - LEAN * r.height());
            assert!((gap - 12.5).abs() < 0.01, "{gap}");
        }
        // A short list keeps its tiles together.
        assert!(tile(r, 2, 3).right() < 500.0);
    }

    #[test]
    fn the_curve_stays_between_its_knots() {
        let ys = [10.0, 10.0, 40.0, 38.0, 5.0, 5.0, 60.0];
        let knots: Vec<_> = ys.iter().enumerate().map(|(i, y)| (pos2(i as f32 * 4.0, *y), false)).collect();
        for (pt, _) in smooth_line(&knots) {
            assert!((4.99..=60.01).contains(&pt.y), "{pt:?}");
            let i = ((pt.x / 4.0) as usize).min(ys.len() - 2);
            let (a, b) = (ys[i].min(ys[i + 1]), ys[i].max(ys[i + 1]));
            assert!(pt.y >= a - 0.01 && pt.y <= b + 0.01, "{pt:?} is outside {a}..{b}");
        }
    }

    #[test]
    fn a_slanted_outline_stays_in_its_rect() {
        let r = Rect::from_min_size(pos2(10.0, 20.0), vec2(70.0, 46.0));
        let points = slant(r, 5.0);
        assert_eq!(points.len(), 20);
        assert!(points.iter().all(|pt| r.expand(0.01).contains(*pt)));
    }
}
