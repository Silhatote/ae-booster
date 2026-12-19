//! Colors, fonts and icons: a night sea led by the water's cyan, with the lavender of the mist
//! around the hero for the boosts, and Windows' Bahnschrift for all the text.

use std::sync::Arc;

use eframe::egui::{
    self, epaint::text::VariationCoords, Color32, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, FontTweak, Margin, Shadow, Stroke, TextStyle,
};

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub text: Color32,
    pub title: Color32,
    pub muted: Color32,
    pub dim: Color32,
    /// Small headings, links and little accents.
    pub link: Color32,
    /// The popups.
    pub panel: Color32,
    /// Tiles and bars with nothing in them.
    pub glass: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    /// Primary buttons, and what is on.
    pub accent: Color32,
    pub accent_text: Color32,
    pub selected: Color32,
    pub highlight: Color32,
    /// The deep water behind everything, and in the left column.
    pub background: Color32,
    /// Something to look at before going on.
    pub amber: Color32,
    /// The game's download.
    pub water: Color32,
    /// What the boosts did.
    pub boost: Color32,
    pub good: Color32,
    pub danger: Color32,
    pub shadow: Color32,
}

/// Color32 stores premultiplied alpha.
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color32 {
    let a8 = (a * 255.0) as u16;
    Color32::from_rgba_premultiplied(
        ((r as u16 * a8) / 255) as u8,
        ((g as u16 * a8) / 255) as u8,
        ((b as u16 * a8) / 255) as u8,
        a8 as u8,
    )
}

pub const PALETTE: Palette = Palette {
    text: Color32::from_rgb(0xdc, 0xe5, 0xf2),
    title: Color32::from_rgb(0xf6, 0xfa, 0xff),
    muted: Color32::from_rgb(0xa3, 0xaf, 0xc6),
    dim: Color32::from_rgb(0x7e, 0x8b, 0xa6),
    link: Color32::from_rgb(0x7c, 0xdb, 0xf7),
    panel: rgba(13, 21, 44, 0.97),
    glass: rgba(14, 22, 44, 0.72),
    border: rgba(190, 225, 255, 0.13),
    border_strong: rgba(190, 225, 255, 0.26),
    accent: Color32::from_rgb(0x62, 0xd4, 0xf4),
    accent_text: Color32::from_rgb(0x05, 0x18, 0x2b),
    selected: rgba(98, 212, 244, 0.22),
    highlight: rgba(120, 200, 240, 0.09),
    background: Color32::from_rgb(0x0b, 0x11, 0x24),
    amber: Color32::from_rgb(0xf3, 0xcf, 0x6a),
    water: Color32::from_rgb(0x62, 0xd4, 0xf4),
    boost: Color32::from_rgb(0xa7, 0x9b, 0xf5),
    good: Color32::from_rgb(0x72, 0xdd, 0xae),
    danger: Color32::from_rgb(0xff, 0x80, 0x76),
    shadow: rgba(0, 0, 0, 0.50),
};

impl Palette {
    /// Adjusts egui's own style (tooltips, scroll bars, text selection) to this palette.
    pub fn apply(&self, ctx: &egui::Context) {
        let p = *self;
        ctx.all_styles_mut(|style| {
            let v = &mut style.visuals;
            *v = egui::Visuals::dark();
            v.override_text_color = Some(p.text);
            v.panel_fill = Color32::TRANSPARENT;
            v.window_fill = p.panel;
            v.window_stroke = Stroke::new(1.0, p.border_strong);
            v.window_corner_radius = CornerRadius::same(10);
            v.menu_corner_radius = CornerRadius::same(10);
            v.extreme_bg_color = p.panel;
            v.faint_bg_color = p.highlight;
            v.hyperlink_color = p.link;
            v.selection.bg_fill = p.accent.gamma_multiply(0.40);
            v.selection.stroke = Stroke::new(1.0, p.title);
            v.popup_shadow = Shadow {
                offset: [0, 8],
                blur: 22,
                spread: 0,
                color: p.shadow,
            };
            v.window_shadow = v.popup_shadow;
            let r = CornerRadius::same(8);
            let w = &mut v.widgets;
            w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
            w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
            w.noninteractive.corner_radius = r;
            w.inactive.bg_fill = p.highlight;
            w.inactive.weak_bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_stroke = Stroke::NONE;
            w.inactive.fg_stroke = Stroke::new(1.5, p.text);
            w.inactive.corner_radius = r;
            w.hovered.bg_fill = p.selected;
            w.hovered.weak_bg_fill = p.highlight;
            w.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
            w.hovered.fg_stroke = Stroke::new(1.5, p.title);
            w.hovered.corner_radius = r;
            w.active = w.hovered;
            w.open = w.hovered;
            style.spacing.scroll.bar_width = 6.0;
            style.spacing.scroll.floating = true;
            // In the popup's margin, not over what it scrolls.
            style.spacing.scroll.bar_outer_margin = -10.0;
            style.spacing.menu_margin = Margin::same(6);
            style.spacing.tooltip_width = 420.0;
            // A popup measures itself once, when it opens, within this size; its scroll area
            // then keeps that height. Tall enough for any of them (the window still limits it).
            style.spacing.default_area_size.y = 2000.0;
            style.interaction.selectable_labels = false;
        });
    }
}

pub const SEMI: &str = "semi";
pub const TITLE: &str = "title";
pub const ICONS: &str = "icons";

fn read(name: &str) -> Option<Vec<u8>> {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::fs::read(std::path::Path::new(&dir).join("Fonts").join(name)).ok()
}

/// Bahnschrift in three weights (it is one variable font, in Windows since 2017), with Segoe UI
/// behind it for what it doesn't have, Consolas for the clock and the Segoe Fluent icons.
/// Japanese comes from the system fonts, on demand.
pub fn fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let mut add = |key: &str, files: &[&str], weight: Option<f32>| -> bool {
        for f in files {
            if let Some(bytes) = read(f) {
                let mut data = FontData::from_owned(bytes);
                // (Only Bahnschrift has the axis: the others ignore it.)
                if let Some(weight) = weight {
                    data = data.tweak(FontTweak {
                        coords: VariationCoords::new([(b"wght", weight)]),
                        ..FontTweak::default()
                    });
                }
                defs.font_data.insert(key.into(), Arc::new(data));
                return true;
            }
        }
        false
    };
    const BAHN: &str = "bahnschrift.ttf";
    let has_segoe = add("segoe", &["segoeui.ttf"], None);
    let has_body = add("body", &[BAHN, "segoeui.ttf"], Some(390.0));
    let has_semi = add("semi", &[BAHN, "seguisb.ttf", "segoeuib.ttf"], Some(600.0));
    let has_title = add("title", &[BAHN, "segoeuib.ttf"], Some(700.0));
    let has_icons = add("fluent", &["SegoeIcons.ttf", "segmdl2.ttf"], None);
    let has_mono = add("consolas", &["consola.ttf"], None);

    let mut prop = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if has_segoe {
        prop.insert(0, "segoe".into());
    }
    let with = |has: bool, first: &str| {
        let mut family = prop.clone();
        if has {
            family.insert(0, first.into());
        }
        family
    };
    let families = [
        (FontFamily::Proportional, with(has_body, "body")),
        (FontFamily::Name(SEMI.into()), with(has_semi, "semi")),
        (FontFamily::Name(TITLE.into()), with(has_title, "title")),
        (FontFamily::Name(ICONS.into()), with(has_icons, "fluent")),
    ];
    defs.families.extend(families);
    if has_mono {
        if let Some(mono) = defs.families.get_mut(&FontFamily::Monospace) {
            mono.insert(0, "consolas".into());
        }
    }
    ctx.set_fonts(defs);
    ctx.all_styles_mut(|s| {
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(12.0));
        s.text_styles.insert(
            TextStyle::Heading,
            FontId::new(22.0, FontFamily::Name(TITLE.into())),
        );
    });
}

pub fn title(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(TITLE.into()))
}

pub fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMI.into()))
}

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

/// Icons from Segoe Fluent Icons / Segoe MDL2 Assets.
pub mod ic {
    pub const SETTINGS: char = '\u{E713}';
    pub const MINIMIZE: char = '\u{E921}';
    pub const CLOSE: char = '\u{E8BB}';
    pub const INFO: char = '\u{E946}';
    pub const FOLDER: char = '\u{E8B7}';
    pub const LIST: char = '\u{E8FD}';
    pub const GAME: char = '\u{E7FC}';
    pub const SCENERY: char = '\u{E91B}';
    pub const COLLAPSE: char = '\u{E73F}';
    pub const CHECK: char = '\u{E73E}';
    pub const REFRESH: char = '\u{E72C}';
    /// Windows' sign for "this takes administrator rights".
    pub const SHIELD: char = '\u{EA18}';
    pub const DOWNLOAD: char = '\u{E896}';
}
