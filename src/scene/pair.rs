//! Both characters of the first painting, back to back, with a sea running in front of them. The
//! interface has a dark column on each side, bordered by a slanted line of light, and the deep
//! water below.
//!
//! The water and the mist around them ripple and the cloth flutters, while the two
//! (`assets/pair_still.png`) stay as they were painted.

use std::f32::consts::{PI, TAU};

use eframe::egui::{
    self, lerp, pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, Stroke, TextureHandle, TextureId,
    TextureOptions, Vec2,
};

use super::{cloth, drop, hash, smooth, texture, throw, twinkle, Mask, WATER_LIGHT};
use crate::theme::Palette;
use crate::widgets::{glow, light, radial};

/// The width of the characters' picture over its height.
const RATIO: f32 = 1.5;
/// In that picture (0..1): the tip of the pointing hand and the tip of the other one's nose, the
/// top of the hair that can hide behind the title bar, and where the sea gets to.
const HAND: f32 = 0.100;
const NOSE: f32 = 0.795;
const HAIR: f32 = 0.070;
const SHORE: f32 = 0.79;

/// The sea's picture: its width, where it starts again, over its height, and how far down in it
/// (0..1) the lowest foam gets. (The crests, at 0.10, are the highest.)
const SEA: f32 = 4096.0 / 768.0;
const FOAM: f32 = 0.455;

/// How far the borders of the columns lean: to the right, that much of their height.
const LEAN: f32 = 0.086;

/// The highlights on the water around them, and on the sea, in their pictures (0..1). Printed by
/// `assets/make_art.py`.
const PAIR_LIGHTS: [(f32, f32); 27] = [
    (0.151, 0.933), (0.290, 0.656), (0.161, 0.620), (0.143, 0.201), (0.201, 0.133),
    (0.486, 0.875), (0.385, 0.070), (0.236, 0.214), (0.344, 0.728), (0.389, 0.740),
    (0.139, 0.261), (0.144, 0.141), (0.437, 0.203), (0.293, 0.874), (0.252, 0.587),
    (0.332, 0.084), (0.292, 0.173), (0.612, 0.859), (0.105, 0.595), (0.193, 0.721),
    (0.181, 0.974), (0.211, 0.273), (0.097, 0.655), (0.703, 0.900), (0.436, 0.774),
    (0.125, 0.859), (0.530, 0.283),
];
const SEA_LIGHTS: [(f32, f32); 24] = [
    (0.640, 0.191), (0.144, 0.189), (0.693, 0.134), (0.293, 0.337), (0.195, 0.128),
    (0.715, 0.178), (0.660, 0.178), (0.622, 0.238), (0.164, 0.172), (0.125, 0.237),
    (0.783, 0.285), (0.229, 0.229), (0.210, 0.198), (0.535, 0.346), (0.519, 0.406),
    (0.603, 0.268), (0.224, 0.057), (0.151, 0.310), (0.312, 0.366), (0.496, 0.398),
    (0.014, 0.393), (0.719, 0.072), (0.106, 0.266), (0.734, 0.217),
];
/// Where drops fly off the sea: its two crests.
const SPRAY: [(f32, f32); 8] = [
    (0.162, 0.155), (0.186, 0.112), (0.205, 0.108), (0.214, 0.118),
    (0.655, 0.155), (0.678, 0.112), (0.694, 0.108), (0.706, 0.120),
];

/// How it sits in a window.
#[derive(Clone, Copy, Debug)]
pub struct Stage {
    pub screen: Rect,
    /// The size of the sea: 1 in a window 800 points tall.
    pub scale: f32,
    /// How wide the columns are, halfway down.
    pub left: f32,
    pub right: f32,
    /// How far down the window the characters start, and the deep water, under all foam.
    pub top: f32,
    pub deep: f32,
    /// From the interface's window (0) to the scenery alone (1).
    pub open: f32,
    /// From texts in the deep water (0) to none (1).
    pub bare: f32,
}

impl Stage {
    pub fn new(screen: Rect, [left, right]: [f32; 2], [top, deep]: [f32; 2], open: f32) -> Self {
        Self {
            screen,
            scale: screen.height() / 800.0,
            left,
            right,
            top,
            deep,
            open,
            bare: 0.0,
        }
    }

    /// Where the characters' picture goes: between the columns or, with the interface away, all
    /// of it as big as the window allows.
    fn art(&self) -> Rect {
        let size = self.screen.size();
        // (Without a column on the right, the window's border is there.)
        let room = size.x - self.left - self.right.max(34.0 * self.scale);
        let shore = self.sea_top(0.0) + 0.21 * self.sea().y;
        let tall = (shore - self.top) / (SHORE - HAIR);
        let w = (room / (NOSE - HAND)).min(tall * RATIO);
        // (They stand in the sea: in a tall window the dark is above them.)
        let h = w / RATIO;
        let top = shore - SHORE * h;
        // The columns lean: between them, at the height of the hand and the nose.
        let left = self.left + self.lean(top + 0.445 * h);
        let between = Rect::from_min_size(
            pos2(left + (room - (NOSE - HAND) * w) / 2.0 - HAND * w, top),
            vec2(w, h),
        );
        let w = size.x.min(size.y * RATIO);
        let alone = Rect::from_min_size(pos2((size.x - w) / 2.0, size.y - w / RATIO), vec2(w, w / RATIO));
        let at = Rect::from_min_max(
            between.min.lerp(alone.min, self.open),
            between.max.lerp(alone.max, self.open),
        );
        at.translate(self.screen.min.to_vec2())
    }

    /// The size of the sea's picture.
    fn sea(&self) -> Vec2 {
        let w = 1500.0 * self.scale;
        vec2(w, w / SEA)
    }

    /// Where the sea's picture starts, down the window.
    fn sea_top(&self, open: f32) -> f32 {
        // (With the interface away there is nothing in the deep: most of the sea goes down.)
        let low = self.screen.height() - 0.30 * self.sea().y;
        lerp(self.deep - FOAM * self.sea().y..=low, open)
    }

    /// How far down the window the sea's crests are.
    #[cfg(test)]
    pub fn crests(&self) -> f32 {
        self.sea_top(self.open) + 0.10 * self.sea().y
    }

    /// How far to the right the borders of the columns lean, at a height of the window.
    fn lean(&self, y: f32) -> f32 {
        // (In a tall window they lean less: they go as far across as in one of 3 by 2.)
        let tall = self.deep - self.top;
        let lean = LEAN * (0.503 * self.screen.width() / tall).min(1.0);
        lean * ((self.top + self.deep) / 2.0 - y)
    }

    /// Where the columns end, at a height of the window.
    pub fn borders(&self, y: f32) -> [f32; 2] {
        let lean = self.lean(y);
        // (Opening takes them past the window's borders.)
        let away = self.open * 1.6;
        [
            self.left * (1.0 - away) + lean,
            self.screen.width() - self.right * (1.0 - away) + lean,
        ]
    }
}

/// The pictures, on the GPU.
pub struct Art {
    pair: Option<TextureHandle>,
    still: Option<Mask>,
    lit: Option<Mask>,
    sea: Option<TextureHandle>,
}

impl Art {
    pub fn load(ctx: &egui::Context) -> Self {
        let (pair, sea) = std::thread::scope(|s| {
            let pair = s.spawn(|| texture(ctx, "pair", crate::art::PAIR, TextureOptions::LINEAR));
            let sea = texture(ctx, "sea", crate::art::SEA, TextureOptions::LINEAR_REPEAT);
            (pair.join().ok().flatten(), sea)
        });
        Self {
            pair,
            still: Mask::load(crate::art::PAIR_STILL, 0),
            lit: Mask::load(crate::art::PAIR_STILL, 1),
            sea,
        }
    }

    /// `pull` is where the mouse pulls the layers, and `t` the clock while things move.
    pub fn paint(&self, painter: &Painter, stage: &Stage, p: &Palette, pull: Vec2, t: Option<f32>) {
        let clock = t.unwrap_or(0.0);
        depth(painter, stage, clock);
        if let Some(tex) = &self.sea {
            // The sea behind them: farther, darker, and running the other way.
            let far = Water {
                width: -0.82,
                rise: 15.0,
                run: 0.6,
                pull: -pull * 2.0,
                tint: Color32::from_rgb(88, 118, 160),
            };
            painter.add(far.mesh(tex.id(), stage, t));
        }
        // (Behind them: a speck of light on a face looks like a mark.)
        if let Some(t) = t {
            motes(painter, stage, t);
        }

        if let Some(tex) = &self.pair {
            let sway = vec2(0.0, 3.0 * (clock * TAU / 7.0).sin()) * stage.scale;
            let at = stage.art().translate(sway - pull * 5.0);
            let free = |u: f32, v: f32| 1.0 - self.still.as_ref().map_or(1.0, |m| m.at(u, v));
            let mut art = pair(tex.id(), tex.size_vec2(), at, free, t);
            // In a tall window the picture ends before the sea does: they fade into the deep.
            let short = smooth(0.0, 0.05, (stage.screen.bottom() - at.bottom()) / at.height());
            let there = |y: f32| 1.0 - short * smooth(0.80, 0.98, (y - at.top()) / at.height());
            for v in &mut art.vertices {
                v.color = Color32::WHITE.gamma_multiply(there(v.pos.y));
            }
            painter.add(art.clone());
            if let Some(t) = t {
                let mut lit = art;
                for v in &mut lit.vertices {
                    let k = self.lit.as_ref().map_or(0.0, |m| m.at(v.uv.x, v.uv.y));
                    v.color = light(WATER_LIGHT, k * shimmer(v.uv.x, v.uv.y, t) * there(v.pos.y));
                }
                painter.add(lit);
                // The light in the cylinder, breathing.
                let core = at.min + at.size() * vec2(0.592, 0.612);
                let k = 0.5 + 0.5 * (t * 1.9).sin() * (t * 0.7).cos();
                glow(painter, core, at.width() * 0.075, Color32::from_rgb(40, 190, 255), 0.16 + 0.26 * k);
                for (i, &(u, v)) in PAIR_LIGHTS.iter().enumerate() {
                    twinkle(painter, stage.screen, stage.scale, at.min + at.size() * vec2(u, v), i as u32, t);
                }
            }
        }
        columns(painter, stage, p);

        if let Some(tex) = &self.sea {
            let near = Water {
                width: 1.0,
                rise: 0.0,
                run: 1.0,
                pull: -pull * 10.0,
                tint: Color32::WHITE,
            };
            let body = near.mesh(tex.id(), stage, t);
            painter.add(body.clone());
            shade(painter, stage, p);
            if let Some(t) = t {
                let mut lit = body;
                for v in &mut lit.vertices {
                    v.color = light(WATER_LIGHT, run(v.pos.x / stage.scale, v.uv.y, t));
                }
                painter.add(lit);
                for (i, &(u, v)) in SEA_LIGHTS.iter().enumerate() {
                    for c in near.places(stage, u, v, t) {
                        twinkle(painter, stage.screen, stage.scale, c, 100 + i as u32, t);
                    }
                }
                for i in 0..32u32 {
                    let (phase, seed) = throw(i, t);
                    let (u, v) = SPRAY[i as usize % SPRAY.len()];
                    let angle = -PI * (0.18 + 0.60 * hash(seed + 3));
                    // (From where the crest was when the drop left it.)
                    let life = 1.3 + 1.2 * hash(i * 31 + 5);
                    for c in near.places(stage, u, v, t - phase * life) {
                        drop(painter, stage.screen, stage.scale, c, angle, phase, seed);
                    }
                }
            }
        }
    }
}

/// The light in the dark behind them: the water's on the left, the mist's on the right.
fn depth(painter: &Painter, stage: &Stage, t: f32) {
    let breath = 0.8 + 0.2 * (t * TAU / 11.0).sin();
    let art = stage.art();
    let at = |x: f32, y: f32| art.min + art.size() * vec2(x, y);
    let teal = Color32::from_rgb(30, 120, 190);
    let violet = Color32::from_rgb(125, 70, 190);
    radial(painter, at(0.30, 0.34), art.size() * vec2(0.40, 0.56), light(teal, 0.34 * breath));
    radial(painter, at(0.84, 0.50), art.size() * vec2(0.30, 0.56), light(violet, 0.34 * breath));
}

/// The characters' picture: ripples where it is `free`, and a flutter in the cloth on the left.
fn pair(tex: TextureId, size: Vec2, at: Rect, free: impl Fn(f32, f32) -> f32, t: Option<f32>) -> Mesh {
    let (columns, rows) = if t.is_some() { (72, 48) } else { (1, 48) };
    let across: Vec<f32> = (0..=columns).map(|i| i as f32 / columns as f32).collect();
    cloth(tex, &across, rows, |u, v| {
        let pos = at.min + at.size() * vec2(u, v);
        let Some(t) = t else {
            return (pos, Vec2::ZERO);
        };
        let side = (v * 30.0 + u * 14.0 + t * 1.7).sin() * 0.6 + (v * 57.0 - u * 9.0 + t * 2.6).sin() * 0.4;
        let up = (u * 36.0 + v * 10.0 + t * 1.9).sin() * 0.6 + (u * 63.0 - t * 1.4).sin() * 0.4;
        // (The farther from his neck, the more the cloth moves.)
        let loose = smooth(0.20, 0.02, u) * smooth(0.22, 0.34, v);
        let flag = (u * 44.0 + v * 7.0 + t * 2.4).sin() * 15.0 * loose;
        let pull = vec2(side * 6.0, up * 5.0 * (1.0 - loose) + flag);
        (pos, pull * free(u, v) / size)
    })
}

/// The light in the water and the mist: wide bands that climb from the sea.
fn shimmer(u: f32, v: f32, t: f32) -> f32 {
    let band = (v * 7.0 + u * 5.0 + t * 0.9).cos().max(0.0).powi(8);
    let thin = (v * 15.0 - u * 7.0 + t * 1.6).cos().max(0.0).powi(18);
    0.02 + 0.30 * band + 0.20 * thin
}

/// The dark columns under the interface, each with its line of light.
fn columns(painter: &Painter, stage: &Stage, p: &Palette) {
    if stage.open >= 1.0 {
        return;
    }
    let s = stage.screen;
    let (top, foot) = (0.0, stage.deep);
    let (at_top, at_foot) = (stage.borders(top), stage.borders(foot));
    for (k, (width, color)) in [(stage.left, p.water), (stage.right, p.boost)].into_iter().enumerate() {
        if width <= 0.0 {
            continue;
        }
        let outer = if k == 0 { 0.0 } else { s.width() };
        let mut veil = Mesh::default();
        // (Denser under the texts than by the line.)
        for (d, a) in [(0.0, 0.94), (0.72, 0.92), (1.0, 0.80)] {
            let c = p.background.gamma_multiply(a);
            veil.colored_vertex(s.min + vec2(lerp(outer..=at_top[k], d), top), c);
            veil.colored_vertex(s.min + vec2(lerp(outer..=at_foot[k], d), foot), c);
        }
        for a in [0u32, 2] {
            veil.add_triangle(a, a + 1, a + 2);
            veil.add_triangle(a + 1, a + 2, a + 3);
        }
        painter.add(veil);

        let line = [s.min + vec2(at_top[k], top), s.min + vec2(at_foot[k], foot)];
        let mut shine = Mesh::default();
        for (x, a) in [(-9.0, 0.0), (0.0, 0.20), (9.0, 0.0)] {
            shine.colored_vertex(line[0] + vec2(x, 0.0), light(color, a));
            shine.colored_vertex(line[1] + vec2(x, 0.0), light(color, a));
        }
        for a in [0u32, 2] {
            shine.add_triangle(a, a + 1, a + 2);
            shine.add_triangle(a + 1, a + 2, a + 3);
        }
        painter.add(shine);
        painter.line_segment(line, Stroke::new(1.6, color.gamma_multiply(0.9)));
    }
}

/// The deep water gets darker under the texts, so that what is in it doesn't show through them:
/// most of all on the left, where the small ones are.
fn shade(painter: &Painter, stage: &Stage, p: &Palette) {
    let k = (1.0 - stage.open) * (1.0 - stage.bare);
    if k <= 0.0 {
        return;
    }
    let s = stage.screen;
    let rows = [(stage.deep - 26.0 * stage.scale, 0.0), (stage.deep + 16.0 * stage.scale, 1.0), (s.height(), 1.0)];
    let mut mesh = Mesh::default();
    for (x, a) in [(0.0, 0.62), (0.27, 0.62), (0.40, 0.30), (1.0, 0.30)] {
        for (y, b) in rows {
            let at = s.min + vec2(s.width() * x, y);
            mesh.colored_vertex(at, p.background.gamma_multiply(a * b * k));
        }
    }
    for column in 0..3u32 {
        for row in 0..2u32 {
            let a = column * 3 + row;
            mesh.add_triangle(a, a + 3, a + 1);
            mesh.add_triangle(a + 1, a + 3, a + 4);
        }
    }
    painter.add(mesh);
}

/// One of the two sheets of the sea.
struct Water {
    /// Its width, for the sea's. Less than zero: mirrored.
    width: f32,
    /// How much higher it stands, in a window 800 points tall.
    rise: f32,
    run: f32,
    pull: Vec2,
    tint: Color32,
}

impl Water {
    /// How far it has run, in pictures.
    fn shift(&self, t: f32) -> f32 {
        // (It opens with a crest by the left column and the other one on the right.)
        0.135 - self.run * t * 0.0125
    }

    fn top(&self, stage: &Stage) -> f32 {
        stage.sea_top(stage.open) - self.rise * stage.scale + self.pull.y * 0.4
    }

    /// The swell that lifts all of it, at `x` (in a window 800 points tall).
    fn swell(x: f32, t: f32) -> f32 {
        3.2 * (x * 0.0075 - t * 0.75).sin() + 1.8 * (x * 0.017 + t * 0.55).sin()
    }

    fn mesh(&self, tex: TextureId, stage: &Stage, t: Option<f32>) -> Mesh {
        let (screen, size) = (stage.screen, stage.sea());
        let period = size.x * self.width;
        let clock = t.unwrap_or(0.0);
        let shift = self.shift(clock) - self.pull.x / period;
        let top = screen.top() + self.top(stage);
        let columns = 56;
        let across: Vec<f32> = (0..=columns).map(|i| i as f32 / columns as f32).collect();
        let mut mesh = cloth(tex, &across, 22, |across, down| {
            // (The picture's first and last rows are left out: it starts again at its ends.)
            let v = lerp(0.008..=0.984, down);
            let x = screen.left() + across * screen.width();
            let mut y = top + v * size.y;
            if down >= 1.0 {
                y = y.max(screen.bottom());
            }
            let u = (x - screen.left()) / period + shift;
            let near = 1.0 - smooth(0.45, 0.80, v);
            let mut pull = Vec2::ZERO;
            if let Some(t) = t {
                y += Self::swell((x - screen.left()) / stage.scale, t) * stage.scale * near;
                let side = (u * 88.0 - t * 1.3).sin() * 0.6 + (u * 151.0 + v * 20.0 + t * 2.0).sin() * 0.4;
                let up = (u * 101.0 + t * 1.6).sin() * 0.6 + (u * 170.0 - t * 2.3).sin() * 0.4;
                pull = vec2(side * 0.0012, up * 0.0060) * near;
            }
            (pos2(x, y), vec2(u - across, v - down) + pull)
        });
        for v in &mut mesh.vertices {
            v.color = self.tint;
        }
        mesh
    }

    /// Where a point of the picture is in the window (it can be there more than once).
    fn places<'a>(&self, stage: &'a Stage, u: f32, v: f32, t: f32) -> impl Iterator<Item = Pos2> + 'a {
        let size = stage.sea();
        let period = size.x * self.width;
        let first = (u - self.shift(t)).rem_euclid(1.0) * period + self.pull.x;
        let top = self.top(stage);
        (-1..3).map(move |k| first + k as f32 * period).map(move |x| {
            let y = top + v * size.y + Self::swell(x / stage.scale, t) * stage.scale;
            stage.screen.min + vec2(x, y)
        })
    }
}

/// The light that runs along the sea with the swell.
fn run(x: f32, v: f32, t: f32) -> f32 {
    let band = (x * 0.011 - t * 0.8).cos().max(0.0).powi(10);
    0.34 * band * (1.0 - smooth(0.38, 0.62, v))
}

/// Motes of light: the water's on the left, and the mist's embers on the right.
fn motes(painter: &Painter, stage: &Stage, t: f32) {
    let art = stage.art().intersect(stage.screen);
    let half = art.center().x;
    super::motes(painter, art.with_max_x(half), Color32::from_rgb(150, 215, 255), 12, t);
    super::motes(painter, art.with_min_x(half), Color32::from_rgb(255, 165, 225), 12, t + 50.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows of every shape, with the columns the interface has in them, and with the deep water
    /// where it is with a download in it and without one.
    fn stages(open: f32) -> Vec<Stage> {
        [(1200.0, 800.0), (1060.0, 720.0), (1920.0, 1032.0), (2560.0, 1400.0), (1060.0, 1300.0)]
            .into_iter()
            .flat_map(|size| [(size, 0.81), (size, 0.89)])
            .map(|((w, h), deep): ((f32, f32), f32)| {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
                let side = 200.0 * (h / 800.0).min(w / 1150.0).clamp(1.0, 1.6);
                Stage::new(screen, [side, side], [44.0, deep * h], open)
            })
            .collect()
    }

    #[test]
    fn the_hand_and_both_faces_are_in_sight() {
        for s in stages(0.0) {
            let at = |u: f32, v: f32| {
                let art = s.art();
                art.min + art.size() * vec2(u, v)
            };
            let size = s.screen.size();
            // The fingertips, the thumb and the knuckles; the eyes and the mouth of the one in
            // front; the other's eye and nose.
            let points = [
                (0.112, 0.45), (0.28, 0.41), (0.14, 0.70), (0.385, 0.44), (0.46, 0.47), (0.41, 0.55),
                (0.76, 0.37), (0.79, 0.44),
            ];
            for (u, v) in points {
                let c = at(u, v);
                let [left, right] = s.borders(c.y);
                assert!(c.x > left && c.x < right, "{size:?}: ({u}, {v}) is at {c:?}, outside {left}..{right}");
                let crest = s.crests();
                assert!(c.y > s.top + 20.0 && c.y < crest, "{size:?}: ({u}, {v}) is at {c:?}, crest {crest}");
            }
        }
    }

    #[test]
    fn the_sea_reaches_the_borders() {
        for open in [0.0, 1.0] {
            for s in stages(open) {
                let near = Water { width: 1.0, rise: 0.0, run: 1.0, pull: Vec2::ZERO, tint: Color32::WHITE };
                for t in [None, Some(0.0), Some(77.7)] {
                    let area = near.mesh(TextureId::default(), &s, t).calc_bounds();
                    assert!(area.left() <= 0.0 && area.right() >= s.screen.right() - 0.01);
                    assert!(area.bottom() >= s.screen.bottom() - 0.01);
                }
                // The characters' picture ends under it.
                let deep = s.sea_top(open) + FOAM * s.sea().y;
                assert!(s.art().bottom() >= deep.min(s.screen.bottom()) - 6.0 * s.scale, "{:?}", s.screen);
            }
        }
    }

    #[test]
    fn with_the_interface_away_nothing_of_them_is_cut() {
        for s in stages(1.0) {
            assert!(s.screen.expand(0.01).contains_rect(s.art()), "{:?}: {:?}", s.screen, s.art());
            let [left, right] = s.borders(0.0);
            assert!(left < 0.0 && right > s.screen.width(), "{left} {right}");
        }
    }

    #[test]
    fn they_stay_still_and_the_water_moves() {
        let mask = Mask::load(crate::art::PAIR_STILL, 0).unwrap();
        // The finger, both faces and the coat; then the splash, the mist and the cloth.
        for (u, v) in [(0.15, 0.46), (0.43, 0.50), (0.74, 0.45), (0.50, 0.72), (0.65, 0.20)] {
            assert!(mask.at(u, v) > 0.98, "({u}, {v}): {}", mask.at(u, v));
        }
        for (u, v) in [(0.20, 0.14), (0.93, 0.50), (0.05, 0.60), (0.0, 0.0), (0.97, 0.75)] {
            assert!(mask.at(u, v) < 0.05, "({u}, {v}): {}", mask.at(u, v));
        }
    }
}
