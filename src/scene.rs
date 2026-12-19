//! The scenery behind the interface. There are two, and each makes its own room for the interface:
//! both characters with a sea in front of them (`pair`), and Dewey AS beside a breaking wave
//! (`solo`).
//!
//! The pictures come from `assets/make_art.py`. Each is drawn through a grid of vertices that
//! pulls at it, so that the water ripples while whoever is in it stays as painted. Light runs
//! through the water, stars twinkle on its highlights, drops fly off the crests, and the layers
//! follow the mouse by a few points. With the animations off, they stand still.

pub mod pair;
pub mod solo;

use std::f32::consts::{PI, TAU};

use eframe::egui::{
    self, epaint::Vertex, lerp, pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, TextureHandle,
    TextureId, TextureOptions, Vec2,
};

use crate::settings::Look;
use crate::theme::Palette;
use crate::widgets::{glow, light};

const WATER_LIGHT: Color32 = Color32::from_rgb(205, 242, 255);

/// Stable pseudorandom number in 0..1 for an index (the same every frame).
pub fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x & 0xFFFF) as f32 / 65535.0
}

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How the scenery sits in a window.
#[derive(Clone, Copy, Debug)]
pub enum Stage {
    Pair(pair::Stage),
    Solo(solo::Stage),
}

impl Stage {
    fn look(&self) -> Look {
        match self {
            Stage::Pair(_) => Look::Pair,
            Stage::Solo(_) => Look::Solo,
        }
    }

    fn screen(&self) -> Rect {
        match self {
            Stage::Pair(s) => s.screen,
            Stage::Solo(s) => s.screen,
        }
    }
}

/// One of the colors (red, green or blue) of a small picture, read between its pixels.
struct Mask {
    size: [usize; 2],
    pixels: Vec<u8>,
}

impl Mask {
    fn load(bytes: &[u8], color: usize) -> Option<Self> {
        let img = image::load_from_memory(bytes).ok()?.to_rgb8();
        Some(Self {
            size: [img.width() as usize, img.height() as usize],
            pixels: img.pixels().map(|px| px.0[color]).collect(),
        })
    }

    fn at(&self, u: f32, v: f32) -> f32 {
        let [w, h] = self.size;
        let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let get = |x: usize, y: usize| self.pixels[y.min(h - 1) * w + x.min(w - 1)] as f32;
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let top = lerp(get(x0, y0)..=get(x0 + 1, y0), fx);
        let bottom = lerp(get(x0, y0 + 1)..=get(x0 + 1, y0 + 1), fx);
        lerp(top..=bottom, fy) / 255.0
    }
}

/// A picture, on the GPU. `None` when the program was built without it.
fn texture(ctx: &egui::Context, name: &str, bytes: &[u8], options: TextureOptions) -> Option<TextureHandle> {
    let mut img = image::load_from_memory(bytes).ok()?.to_rgba8();
    // (An old card may not take one this big.)
    let (most, side) = (ctx.input(|i| i.max_texture_side) as u32, img.width().max(img.height()));
    if side > most {
        let fit = |length: u32| (length as u64 * most as u64 / side as u64).max(1) as u32;
        img = image::imageops::thumbnail(&img, fit(img.width()), fit(img.height()));
    }
    let size = [img.width() as usize, img.height() as usize];
    let img = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture(name, img, options))
}

enum Art {
    Pair(pair::Art),
    Solo(solo::Art),
}

#[derive(Default)]
pub struct Scene {
    /// Only the one on screen.
    art: Option<Art>,
    foam: Option<TextureHandle>,
    /// Where the mouse pulls the layers, -1..1 on each axis.
    pull: Vec2,
}

impl Scene {
    fn load(&mut self, ctx: &egui::Context, look: Look) {
        if self.art.is_none() {
            self.foam = texture(ctx, "foam", crate::art::FOAM, TextureOptions::LINEAR);
        }
        match (&self.art, look) {
            (Some(Art::Pair(_)), Look::Pair) | (Some(Art::Solo(_)), Look::Solo) => {}
            (_, Look::Pair) => self.art = Some(Art::Pair(pair::Art::load(ctx))),
            (_, Look::Solo) => self.art = Some(Art::Solo(solo::Art::load(ctx))),
        }
    }

    /// Follows the mouse, unhurried.
    fn follow(&mut self, ctx: &egui::Context, screen: Rect, animated: bool) {
        if !animated {
            self.pull = Vec2::ZERO;
            return;
        }
        let target = ctx.pointer_hover_pos().map_or(Vec2::ZERO, |at| {
            ((at - screen.center()) / screen.size() * 2.0).clamp(vec2(-1.0, -1.0), vec2(1.0, 1.0))
        });
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        self.pull += (target - self.pull) * (1.0 - (-3.0 * dt).exp());
    }

    /// Paints the whole scenery. `t` is the animation clock in seconds.
    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        painter: &Painter,
        stage: &Stage,
        p: &Palette,
        t: f32,
        animated: bool,
    ) {
        let screen = stage.screen();
        painter.rect_filled(screen, 0.0, p.background);
        self.load(ctx, stage.look());
        self.follow(ctx, screen, animated);
        let t = animated.then_some(t);
        match (&self.art, stage) {
            (Some(Art::Pair(art)), Stage::Pair(stage)) => art.paint(painter, stage, p, self.pull, t),
            (Some(Art::Solo(art)), Stage::Solo(stage)) => art.paint(painter, stage, p, self.pull, t),
            _ => {}
        }
    }

    /// The splash where a stream ends, drawn `width` across, with its front foot at `at`.
    pub fn foam(&self, painter: &Painter, at: Pos2, width: f32, t: f32) {
        let Some(tex) = &self.foam else {
            return;
        };
        // Twelve frames, four to a row, one at a time like in hand-drawn animation.
        let n = (t * 11.0) as usize % 12;
        let (col, row) = ((n % 4) as f32, (n / 4) as f32);
        let frame = tex.size_vec2() / vec2(4.0, 3.0);
        // (Half a pixel in, so that the next frame doesn't show at the border.)
        let inset = vec2(0.5, 0.5) / tex.size_vec2();
        let uv = Rect::from_min_max(
            pos2(col / 4.0, row / 3.0) + inset,
            pos2((col + 1.0) / 4.0, (row + 1.0) / 3.0) - inset,
        );
        let size = vec2(width, width * frame.y / frame.x);
        let r = Rect::from_min_size(at - size * vec2(0.84, 0.94), size);
        painter.image(tex.id(), r, uv, Color32::WHITE);
    }
}

/// A picture through a grid of vertices: `f` gives each one's place on the screen and how far the
/// picture is pulled there (in its own 0..1), from where it is in the picture.
fn cloth(tex: TextureId, across: &[f32], rows: usize, f: impl Fn(f32, f32) -> (Pos2, Vec2)) -> Mesh {
    let mut mesh = Mesh::with_texture(tex);
    for j in 0..=rows {
        let v = j as f32 / rows as f32;
        for &u in across {
            let (pos, pull) = f(u, v);
            mesh.vertices.push(Vertex {
                pos,
                uv: pos2(u, v) + pull,
                color: Color32::WHITE,
            });
        }
    }
    let row = across.len() as u32;
    for j in 0..rows as u32 {
        for i in 0..row - 1 {
            let a = j * row + i;
            mesh.add_triangle(a, a + 1, a + row);
            mesh.add_triangle(a + 1, a + row + 1, a + row);
        }
    }
    mesh
}

/// A four-pointed star of light.
fn star(painter: &Painter, c: Pos2, r: f32, color: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color);
    for k in 0..8 {
        let a = k as f32 * PI / 4.0 - PI / 2.0;
        let (len, col) = if k % 2 == 0 {
            (r, Color32::TRANSPARENT)
        } else {
            (r * 0.14, color.gamma_multiply(0.5))
        };
        mesh.colored_vertex(c + vec2(a.cos(), a.sin()) * len, col);
    }
    for k in 0..8u32 {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % 8);
    }
    painter.add(mesh);
}

/// A star on one of the water's highlights, now and then.
fn twinkle(painter: &Painter, screen: Rect, scale: f32, c: Pos2, i: u32, t: f32) {
    let period = 4.5 + 4.0 * hash(i * 7 + 1);
    let phase = (t / period + hash(i * 13 + 2)) % 1.0;
    // A quick one at the start of each cycle.
    if phase > 0.16 || !screen.contains(c) {
        return;
    }
    let k = (phase / 0.16 * PI).sin().powf(1.5);
    let r = (13.0 + 11.0 * hash(i * 17 + 3)) * scale * k;
    glow(painter, c, r * 0.9, WATER_LIGHT, 0.5 * k);
    star(painter, c, r, light(Color32::WHITE, k));
    star(painter, c, r * 0.45, light(Color32::WHITE, 0.6 * k));
}

/// One of the drops that are thrown over and over: how far it is in its flight (0..1), and a
/// number for the `hash` of everything about it, another one for each throw.
fn throw(i: u32, t: f32) -> (f32, u32) {
    let life = 1.3 + 1.2 * hash(i * 31 + 5);
    let clock = t / life + hash(i * 37 + 6);
    (clock.fract(), i * 4099 + clock as u32 * 13)
}

/// A drop flying off the water `from` somewhere around there, and falling back.
fn drop(painter: &Painter, screen: Rect, s: f32, from: Pos2, angle: f32, phase: f32, seed: u32) {
    let jitter = vec2(hash(seed + 1) - 0.5, hash(seed + 2) - 0.5) * 16.0 * s;
    let speed = (50.0 + 85.0 * hash(seed + 4)) * s;
    let fall = vec2(0.0, 110.0 * s * phase * phase);
    let c = from + jitter + Vec2::angled(angle) * speed * phase + fall;
    if !screen.contains(c) {
        return;
    }
    let k = (phase * 7.0).min((1.0 - phase) * 2.5).min(1.0);
    let r = (0.9 + 1.5 * hash(seed + 5)) * s * (1.0 - 0.35 * phase);
    painter.circle_filled(c, r, Color32::from_rgb(150, 205, 232).gamma_multiply(0.9 * k));
    let shine = c - vec2(r, r) * 0.3;
    painter.circle_filled(shine, r * 0.5, Color32::WHITE.gamma_multiply(k));
}

/// Motes of light rising through `r`.
fn motes(painter: &Painter, r: Rect, color: Color32, n: u32, t: f32) {
    for i in 0..n {
        let dur = 15.0 + 12.0 * hash(i * 89 + 19);
        let phase = (t / dur + hash(i * 97 + 20)) % 1.0;
        let drift = (phase * TAU * 1.3 + i as f32).sin() * 22.0;
        let x = r.left() + r.width() * hash(i * 101 + 21) + drift;
        let y = r.bottom() - r.height() * (0.10 + 0.82 * phase);
        let k = (phase * PI).sin() * (0.5 + 0.5 * (t * 1.7 + i as f32 * 2.3).sin().abs());
        let size = 0.8 + 1.1 * hash(i * 103 + 22);
        painter.circle_filled(pos2(x, y), size, light(color, k * 0.7));
        glow(painter, pos2(x, y), size * 5.0, color, 0.22 * k);
    }
}
