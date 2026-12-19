//! Dewey AS in his swirl of water and, in front of him, a breaking wave. Its side is calm, dark
//! water, and that is where the interface lives.
//!
//! The water ripples while the hero himself (`assets/still.png`) stays as he was painted. Light
//! runs through the water, stars twinkle on its highlights and drops fly off the crest.

use std::f32::consts::{PI, TAU};

use eframe::egui::{self, lerp, pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, TextureHandle, TextureId, Vec2};

use super::{cloth, drop, hash, smooth, texture, throw, twinkle, Mask, WATER_LIGHT};
use crate::theme::Palette;
use crate::widgets::{glow, light, radial};

/// The wave's picture was painted for a window this big.
const WAVE: Vec2 = Vec2 { x: 1200.0, y: 800.0 };
/// In that picture (0..1 across): from here on it is solid, from here on the water moves, where
/// its foaming edge is closest to the left, and where the side ends and the bottom goes on.
const SOLID: f32 = 0.27;
const MOVES: f32 = 0.18;
const EDGE: f32 = 0.324;
const KNEE: f32 = 0.40;

/// The highlights on the water around the hero, and on the wave, in their pictures (0..1). Printed
/// by `assets/make_art.py`.
const HERO_LIGHTS: [(f32, f32); 34] = [
    (0.904, 0.285), (0.902, 0.659), (0.713, 0.730), (0.812, 0.701), (0.859, 0.680),
    (0.571, 0.911), (0.857, 0.309), (0.773, 0.362), (0.395, 0.785), (0.349, 0.441),
    (0.295, 0.542), (0.832, 0.089), (0.860, 0.192), (0.780, 0.842), (0.675, 0.879),
    (0.617, 0.911), (0.247, 0.717), (0.882, 0.739), (0.946, 0.715), (0.830, 0.771),
    (0.540, 0.280), (0.645, 0.673), (0.733, 0.859), (0.489, 0.182), (0.816, 0.339),
    (0.324, 0.641), (0.695, 0.816), (0.322, 0.838), (0.553, 0.211), (0.270, 0.600),
    (0.763, 0.720), (0.206, 0.478), (0.351, 0.715), (0.290, 0.738),
];
const WAVE_LIGHTS: [(f32, f32); 29] = [
    (0.337, 0.613), (0.342, 0.348), (0.320, 0.133), (0.333, 0.674), (0.358, 0.161),
    (0.373, 0.205), (0.578, 0.882), (0.378, 0.799), (0.382, 0.847), (0.350, 0.117),
    (0.952, 0.875), (0.409, 0.881), (0.293, 0.114), (0.337, 0.810), (0.823, 0.880),
    (0.518, 0.907), (0.339, 0.396), (0.608, 0.880), (0.324, 0.312), (0.338, 0.748),
    (0.753, 0.912), (0.989, 0.873), (0.647, 0.895), (0.477, 0.897), (0.326, 0.567),
    (0.794, 0.895), (0.326, 0.468), (0.918, 0.885), (0.549, 0.895),
];
/// Where drops fly off the wave: most of them where the crest curls over.
const SPRAY: [(f32, f32); 10] = [
    (0.335, 0.085), (0.352, 0.105), (0.366, 0.135), (0.380, 0.170), (0.384, 0.200),
    (0.345, 0.345), (0.347, 0.610), (0.378, 0.800), (0.606, 0.872), (0.955, 0.868),
];

/// How it sits in a window.
#[derive(Clone, Copy, Debug)]
pub struct Stage {
    pub screen: Rect,
    /// The wave's size: 1 in a window 800 points tall.
    pub scale: f32,
    /// How far from the left the wave's foaming edge gets. What is before it is calm and dark.
    pub edge: f32,
    /// From the interface's side of the wave (0) to the hero alone (1).
    pub open: f32,
}

impl Stage {
    pub fn new(screen: Rect, edge: f32, open: f32) -> Self {
        Self {
            screen,
            scale: screen.height() / WAVE.y,
            edge,
            open,
        }
    }

    /// A point of the wave's picture → the screen. The crest keeps its shape; the bottom goes on
    /// to the window's right border, however far that is.
    fn wave(&self, u: f32, v: f32) -> Pos2 {
        let width = WAVE.x * self.scale;
        // (Opening takes the whole crest past the left border.)
        let gone = self.open * (self.edge + (KNEE - EDGE + 0.01) * width);
        let left = self.edge - EDGE * width - gone;
        let knee = left + KNEE * width;
        let x = if u <= KNEE {
            left + u * width
        } else {
            let room = (self.screen.width() - knee) / (1.0 - KNEE);
            knee + (u - KNEE) * room.max(width)
        };
        self.screen.min + vec2(x, v * self.screen.height())
    }

    /// Where the hero's art goes: in the space right of the wave or, with the interface away, in
    /// the middle of the window. `ratio` is its width over its height.
    fn hero(&self, ratio: f32) -> Rect {
        let size = self.screen.size();
        let free = size.x - self.edge;
        // His swirl starts behind the wave: what is left of it, a tenth of the art, isn't seen.
        let w = (free * 1.247).min(size.y * 0.82 * ratio);
        let beside = Rect::from_center_size(
            pos2(self.edge + free * 0.5 - 0.099 * w, size.y * 0.498),
            vec2(w, w / ratio),
        );
        let w = (size.x * 0.96).min(size.y * 0.93 * ratio);
        let alone = Rect::from_center_size(pos2(size.x * 0.5, size.y * 0.485), vec2(w, w / ratio));
        let at = Rect::from_min_max(
            beside.min.lerp(alone.min, self.open),
            beside.max.lerp(alone.max, self.open),
        );
        at.translate(self.screen.min.to_vec2())
    }
}

/// The pictures, on the GPU.
pub struct Art {
    hero: Option<TextureHandle>,
    still: Option<Mask>,
    wave: Option<TextureHandle>,
}

impl Art {
    pub fn load(ctx: &egui::Context) -> Self {
        let clamp = egui::TextureOptions::LINEAR;
        let (hero, wave) = std::thread::scope(|s| {
            let hero = s.spawn(|| texture(ctx, "hero", crate::art::HERO, clamp));
            let wave = texture(ctx, "wave", crate::art::WAVE, clamp);
            (hero.join().ok().flatten(), wave)
        });
        Self {
            hero,
            still: Mask::load(crate::art::STILL, 0),
            wave,
        }
    }

    /// `pull` is where the mouse pulls the layers, and `t` the clock while things move.
    pub fn paint(&self, painter: &Painter, stage: &Stage, p: &Palette, pull: Vec2, t: Option<f32>) {
        let screen = stage.screen;
        depth(painter, stage, t.unwrap_or(0.0));

        if let Some(tex) = &self.hero {
            let size = tex.size_vec2();
            let sway = vec2(0.0, 3.5 * (t.unwrap_or(0.0) * TAU / 7.0).sin()) * stage.scale;
            let at = stage.hero(size.x / size.y).translate(sway - pull * 5.0);
            let free = |u: f32, v: f32| 1.0 - self.still.as_ref().map_or(1.0, |m| m.at(u, v));
            let art = hero(tex.id(), size, at, free, t);
            if let Some(t) = t {
                let mut lit = art.clone();
                for v in &mut lit.vertices {
                    let k = free(v.uv.x, v.uv.y) * shimmer(v.uv.x, v.uv.y, t);
                    v.color = light(WATER_LIGHT, k);
                }
                painter.add(art);
                painter.add(lit);
                blade(painter, at, t);
                for (i, &(u, v)) in HERO_LIGHTS.iter().enumerate() {
                    let c = at.min + at.size() * vec2(u, v);
                    twinkle(painter, screen, stage.scale, c, i as u32, t);
                }
            } else {
                painter.add(art);
            }
        }

        // The calm water, up to where the wave's picture is solid.
        let solid = stage.wave(SOLID, 0.0).x;
        if solid > screen.left() {
            let top = screen.top() + 0.09 * screen.height();
            painter.rect_filled(
                Rect::from_min_max(pos2(screen.left(), top), pos2(solid, screen.bottom())),
                0.0,
                p.background,
            );
        }
        if let Some(tex) = &self.wave {
            let pull = -pull * 10.0;
            let body = wave(tex.id(), stage, pull, t);
            if let Some(t) = t {
                let mut lit = body.clone();
                for v in &mut lit.vertices {
                    v.color = light(WATER_LIGHT, run(v.uv.x, v.uv.y, t));
                }
                painter.add(body);
                painter.add(lit);
                for (i, &(u, v)) in WAVE_LIGHTS.iter().enumerate() {
                    twinkle(painter, screen, stage.scale, stage.wave(u, v) + pull, 100 + i as u32, t);
                }
                spray(painter, stage, pull, t);
            } else {
                painter.add(body);
            }
        }
        if let Some(t) = t {
            motes(painter, stage, t);
        }
    }
}

/// The light in the deep water behind everything.
fn depth(painter: &Painter, stage: &Stage, t: f32) {
    let breath = 0.8 + 0.2 * (t * TAU / 11.0).sin();
    let hero = stage.hero(1.537);
    let at = |x: f32, y: f32| hero.min + hero.size() * vec2(x, y);
    let teal = Color32::from_rgb(40, 130, 190);
    let lavender = Color32::from_rgb(110, 95, 215);
    radial(painter, at(0.68, 0.40), hero.size() * vec2(0.55, 0.62), light(teal, 0.30 * breath));
    radial(painter, at(0.42, 0.72), hero.size() * vec2(0.52, 0.50), light(lavender, 0.22 * breath));
}

/// The hero's art, with ripples that turn with the swirl around him where the water is `free`.
fn hero(tex: TextureId, size: Vec2, at: Rect, free: impl Fn(f32, f32) -> f32, t: Option<f32>) -> Mesh {
    let columns = if t.is_some() { 60 } else { 1 };
    let across: Vec<f32> = (0..=columns).map(|i| i as f32 / columns as f32).collect();
    cloth(tex, &across, if t.is_some() { 40 } else { 1 }, |u, v| {
        let pos = at.min + at.size() * vec2(u, v);
        let Some(t) = t else {
            return (pos, Vec2::ZERO);
        };
        let d = vec2(u - 0.5, (v - 0.52) * size.y / size.x);
        let (r, a) = (d.length(), d.y.atan2(d.x));
        let out = d / r.max(0.02);
        let wave = (7.0 * a + 26.0 * r - 1.7 * t).sin() * 0.6 + (4.0 * a - 40.0 * r + 1.1 * t).sin() * 0.4;
        let along = (5.0 * a + 18.0 * r - 2.3 * t).sin();
        let pull = out * wave * 7.0 + out.rot90() * along * 4.0;
        (pos, pull * free(u, v) / size)
    })
}

/// The light in the water around the hero: wide bands that turn with the swirl.
fn shimmer(u: f32, v: f32, t: f32) -> f32 {
    let d = vec2(u - 0.5, (v - 0.52) * 0.65);
    let (r, a) = (d.length(), d.y.atan2(d.x));
    let band = (2.0 * a + 9.0 * r - 0.8 * t).cos().max(0.0).powi(8);
    let thin = (3.0 * a - 16.0 * r - 1.5 * t).cos().max(0.0).powi(18);
    // (Less on the white water under him, which is bright enough.)
    (0.02 + 0.26 * band + 0.18 * thin) * (1.0 - 0.75 * smooth(0.55, 0.72, v))
}

/// The blade of light, pulsing.
fn blade(painter: &Painter, at: Rect, t: f32) {
    let pulse = 0.5 + 0.5 * (t * 2.4).sin() * (t * 0.9).cos();
    let cyan = Color32::from_rgb(70, 225, 255);
    for (x, y, r, k) in [(0.92, 0.30, 0.10, 0.5), (0.82, 0.36, 0.13, 0.4), (0.69, 0.43, 0.10, 0.4)] {
        let c = at.min + at.size() * vec2(x, y);
        glow(painter, c, at.width() * r, cyan, k * (0.45 + 0.55 * pulse));
    }
}

/// The wave: its side ripples up to the crest, and along the bottom the ripples go right.
fn wave(tex: TextureId, stage: &Stage, pull: Vec2, t: Option<f32>) -> Mesh {
    let side = (0..=14).map(|i| lerp(MOVES - 0.03..=KNEE, i as f32 / 14.0));
    let bottom = (1..=40).map(|i| lerp(KNEE..=1.0, i as f32 / 40.0));
    let across: Vec<f32> = side.chain(bottom).collect();
    cloth(tex, &across, 44, |u, v| {
        let k = smooth(MOVES, EDGE, u);
        let mut pos = stage.wave(u, v) + pull * k;
        // (The borders of the window stay covered.)
        if u >= 1.0 {
            pos.x = pos.x.max(stage.screen.right());
        }
        if v >= 1.0 {
            pos.y = stage.screen.bottom();
        }
        let Some(t) = t else {
            return (pos, Vec2::ZERO);
        };
        let up = (v * 34.0 + t * 1.9).sin() * 0.6 + (v * 63.0 + u * 18.0 + t * 2.9).sin() * 0.4;
        let right = (u * 46.0 - t * 1.5).sin() * 0.6 + (u * 83.0 + v * 9.0 - t * 2.4).sin() * 0.4;
        (pos, vec2(up * 0.0030, right * 0.0036) * k)
    })
}

/// The light in the wave: it climbs the side and follows the bottom.
fn run(u: f32, v: f32, t: f32) -> f32 {
    let k = smooth(0.24, 0.33, u);
    let climb = (v * 9.0 + u * 4.0 + t * 0.9).cos().max(0.0).powi(10);
    let along = (u * 13.0 - t * 0.8).cos().max(0.0).powi(12) * smooth(0.40, 0.48, u);
    k * (0.30 * climb * (1.0 - smooth(0.40, 0.48, u)) + 0.40 * along)
}

/// Drops flying off the wave, up and to the right, and falling back.
fn spray(painter: &Painter, stage: &Stage, pull: Vec2, t: f32) {
    for i in 0..30u32 {
        let (phase, seed) = throw(i, t);
        let (u, v) = SPRAY[i as usize % SPRAY.len()];
        let angle = -PI * (0.10 + 0.55 * hash(seed + 3));
        drop(painter, stage.screen, stage.scale, stage.wave(u, v) + pull, angle, phase, seed);
    }
}

/// Motes of light rising through the deep water on the hero's side.
fn motes(painter: &Painter, stage: &Stage, t: f32) {
    let left = stage.screen.left() + stage.edge * (1.0 - stage.open) + 30.0;
    super::motes(painter, stage.screen.with_min_x(left), Color32::from_rgb(170, 220, 255), 18, t);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(w: f32, h: f32, edge: f32, open: f32) -> Stage {
        Stage::new(Rect::from_min_size(Pos2::ZERO, vec2(w, h)), edge, open)
    }

    #[test]
    fn the_wave_reaches_the_borders() {
        for (w, h, edge) in [(1200.0, 800.0, 389.0), (1060.0, 720.0, 389.0), (2560.0, 1400.0, 680.0), (1060.0, 1300.0, 389.0)] {
            let s = stage(w, h, edge, 0.0);
            assert!((s.wave(EDGE, 0.5).x - edge).abs() < 0.01);
            assert!(s.wave(1.0, 1.0).x >= w - 0.01, "{w}x{h}");
            // Away with it: only the bottom stays.
            let s = stage(w, h, edge, 1.0);
            assert!(s.wave(KNEE, 0.5).x < 0.0, "{w}x{h}");
            assert!(s.wave(1.0, 1.0).x >= w - 0.01, "{w}x{h}");
        }
    }

    #[test]
    fn the_hero_is_in_sight() {
        for (w, h, edge) in [(1200.0, 800.0, 389.0), (1060.0, 720.0, 389.0), (2560.0, 1400.0, 680.0), (1060.0, 1300.0, 389.0)] {
            let art = stage(w, h, edge, 0.0).hero(1.5375);
            let face = art.min + art.size() * vec2(0.45, 0.49);
            assert!(face.x > edge + 90.0, "{w}x{h}: {face:?}");
            assert!(art.right() < w + 8.0 && art.top() > 40.0, "{w}x{h}: {art:?}");
            let alone = stage(w, h, edge, 1.0).hero(1.5375);
            assert!(Rect::from_min_size(Pos2::ZERO, vec2(w, h)).contains_rect(alone), "{w}x{h}");
        }
    }

    #[test]
    fn the_hero_stays_still_and_the_water_moves() {
        let mask = Mask::load(crate::art::STILL, 0).unwrap();
        // His face and chest, then the blade and the swirl.
        for (u, v) in [(0.45, 0.49), (0.47, 0.60)] {
            assert!(mask.at(u, v) > 0.98, "({u}, {v}): {}", mask.at(u, v));
        }
        for (u, v) in [(0.85, 0.33), (0.30, 0.50), (0.70, 0.75), (0.0, 0.0), (1.0, 1.0)] {
            assert!(mask.at(u, v) < 0.05, "({u}, {v}): {}", mask.at(u, v));
        }
    }
}
