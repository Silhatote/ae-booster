//! The window: the scenery behind everything and, on it, the two boosts (the connection's and the
//! CDN's) and, if there is something to download, how far that got, with a tile for each phase. Where
//! they go depends on the scenery that was chosen: around both characters ([`pair`]) or in a column
//! beside Dewey AS ([`solo`]).
//! Settings, credits and the log open as popups from the title bar, and `C` takes the interface
//! away to show only the scenery.

mod pair;
mod place;
mod solo;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, emath::easing, load::SizedTexture, pos2, vec2, Align, Color32, CursorIcon, Id, Key,
    RawInput, Rect, RectAlign, ResizeDirection, RichText, Sense, Stroke, TextureHandle, Ui,
    ViewportCommand,
};

use crate::engine::game::{self, PhaseState};
use crate::engine::log::app_dir;
use crate::engine::warmer::{Event, Mode, Source, StopReason, HIT_MS};
use crate::engine::{BoostState, Config, Engine, Env, GameState, LogKind, PhaseView, Snapshot};
use crate::fmt;
use crate::i18n::{self, Language};
use crate::install;
use crate::picker;
use crate::play;
use crate::relay::Status;
use crate::scene::{Scene, Stage};
use crate::settings::{Look, Settings};
use crate::sim::{Sim, SimConfig};
use crate::test_mode::{self, Script};
use crate::theme::{self, ic, Palette};
use crate::updater::{self, State, Updater, VERSION};
use crate::widgets as w;

use place::{Place, Shape, Step};

/// Samples the speed chart has room for (the engine keeps 6 minutes, one every 2 s).
const HISTORY_CAP: usize = 180;
/// The last requests the connection's chart shows.
const REQUESTS_CAP: usize = 50;

/// What the command line asked for.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub game_dir: Option<PathBuf>,
    pub concurrency: Option<usize>,
    pub max_size: Option<u64>,
    pub dry_run: bool,
    pub no_pin: bool,
    pub http1: bool,
    pub log: Option<PathBuf>,
    pub simulate: bool,
    pub language: Option<Language>,
    pub look: Option<Look>,
    /// Opened again after an update: the window from before is on its way out.
    pub replace: bool,
    /// Saves a picture of the window after `shot_after` seconds, then closes (for the docs).
    pub screenshot: Option<PathBuf>,
    pub shot_after: f64,
    /// What to show in the picture: `settings`, `credits`, `log`, `scenery`, or the connection
    /// boost before (`setup`) and after (`steps`) the click that sets it up.
    pub shot_view: Option<String>,
    /// The window's size when it opens.
    pub window: Option<[f32; 2]>,
}

/// Command-line choices that win over the saved settings until the user changes that setting.
#[derive(Clone, Debug, Default)]
struct Overrides {
    boost: Option<bool>,
    pin: Option<bool>,
    concurrency: Option<usize>,
    max_size: Option<u64>,
    game_dir: Option<PathBuf>,
    http1: bool,
    language: Option<Language>,
    look: Option<Look>,
}

struct Shot {
    path: PathBuf,
    after: f64,
    start: Option<f64>,
    requested: bool,
    done: Arc<AtomicBool>,
}

/// The connection boost's line for Steam's launch options.
enum Setup {
    /// It was never handed over.
    Never,
    /// It was, at some point.
    Before,
    /// The column tells what to do on Steam.
    Steps {
        /// When the line got to the clipboard (`None`: it didn't).
        copied: Option<f64>,
        /// The game's properties were opened.
        opened: bool,
    },
    Failed(String),
}

/// The color of a log entry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Boost,
    Plain,
}

pub struct App {
    // (The engine stops before the demo's pretend game and CDN go away: fields drop in order.)
    engine: Engine,
    sim: Option<Sim>,
    settings: Settings,
    saved: Settings,
    dirty_since: Option<f64>,
    over: Overrides,
    sent: Config,
    language: Option<Language>,
    scene: Scene,
    icon: Option<TextureHandle>,
    /// egui's own style follows the palette.
    styled: bool,
    /// The window drew something already.
    shown: bool,
    clock: f64,
    last_time: Option<f64>,
    scenery: bool,
    scenery_moved: f64,
    /// A phase was downloading while this window was open.
    watched: bool,
    /// A popup to open for a picture.
    open_view: Option<String>,
    shot: Option<Shot>,
    setup: Setup,
    /// Steam has the line of another program (see [`play::line_is_old`]). `None`: to be looked up.
    old_line: Option<bool>,
    updater: Updater,
    script: Option<Script>,
}

fn config_of(s: &Settings, o: &Overrides, simulated: bool) -> Config {
    Config {
        boost: o.boost.unwrap_or(s.boost),
        concurrency: o.concurrency.unwrap_or(s.concurrency).clamp(1, 64),
        max_size: o
            .max_size
            .unwrap_or(s.max_size_mb as u64 * 1_048_576),
        pin: o.pin.unwrap_or(s.pin),
        warm_next: s.warm_next,
        http1: o.http1 || s.http1,
        game_dir: if simulated {
            None
        } else {
            o.game_dir.clone().or_else(|| s.game_dir.clone())
        },
        mute: s.mute_in_background,
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, options: Options) -> Self {
        let settings = Settings::load();
        theme::fonts(&cc.egui_ctx);
        let sim = if options.simulate {
            match Sim::start(SimConfig::demo()) {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("demo mode unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        let over = Overrides {
            boost: options.dry_run.then_some(false),
            pin: options.no_pin.then_some(false),
            concurrency: options.concurrency,
            max_size: options.max_size,
            game_dir: options.game_dir.clone(),
            http1: options.http1,
            language: options.language,
            look: options.look,
        };
        let mut env = sim.as_ref().map(|s| s.env()).unwrap_or_else(Env::system);
        let view = options.shot_view.as_deref();
        if matches!(view, Some("setup" | "steps")) {
            // The game, opened without the connection boost.
            env.connection = Box::new(|| None);
        }
        let log_file = options
            .log
            .clone()
            .or_else(|| sim.as_ref().map(|_| app_dir().join("demo.log")));
        let config = config_of(&settings, &over, sim.is_some());
        let engine = Engine::start(config.clone(), env, log_file);
        let shot = options.screenshot.clone().map(|path| Shot {
            path,
            after: options.shot_after,
            start: None,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        });
        let scenery = view == Some("scenery");
        if sim.is_none() {
            install::tidy_up();
            play::refresh_copy();
        }
        let setup = match view {
            Some("setup") => Setup::Never,
            Some("steps") => Setup::Steps {
                copied: Some(f64::NEG_INFINITY),
                opened: false,
            },
            _ if play::handed_over() => Setup::Before,
            _ => Setup::Never,
        };
        Self {
            engine,
            sim,
            saved: settings.clone(),
            settings,
            dirty_since: None,
            over,
            sent: config,
            language: None,
            scene: Scene::default(),
            icon: icon_texture(&cc.egui_ctx),
            styled: false,
            shown: false,
            clock: 0.0,
            last_time: None,
            scenery,
            scenery_moved: 0.0,
            watched: false,
            open_view: options.shot_view.clone(),
            shot,
            setup,
            old_line: None,
            updater: Updater::default(),
            script: Script::load("window"),
        }
    }

    fn language(&self) -> Language {
        self.over.language.unwrap_or(self.settings.language)
    }

    fn look(&self) -> Look {
        self.over.look.unwrap_or(self.settings.look)
    }

    fn boost_on(&self) -> bool {
        self.over.boost.unwrap_or(self.settings.boost)
    }

    fn animated(&self) -> bool {
        self.settings.animated
    }

    /// Hands the engine the current choices, applies the language and saves the settings a
    /// second after they last changed.
    fn sync(&mut self, now: f64) {
        let language = self.language();
        if self.language != Some(language) {
            i18n::set_language(language);
            self.language = Some(language);
        }
        let config = config_of(&self.settings, &self.over, self.sim.is_some());
        if config != self.sent {
            self.engine.set_config(config.clone());
            self.sent = config;
        }
        if self.settings != self.saved {
            let since = *self.dirty_since.get_or_insert(now);
            if now - since > 1.0 {
                self.settings.save();
                self.saved = self.settings.clone();
                self.dirty_since = None;
            }
        } else {
            self.dirty_since = None;
        }
    }

    /// The palette, applied to egui's own style on the first frame.
    fn palette(&mut self, ctx: &egui::Context) -> Palette {
        let p = theme::PALETTE;
        if !self.styled {
            p.apply(ctx);
            self.styled = true;
        }
        p
    }

    /// Once a day, unless the user turned it off, asks GitHub for a newer version.
    fn look_for_updates(&mut self, ctx: &egui::Context) {
        if self.sim.is_some() || self.shot.is_some() || !self.settings.check_updates {
            return;
        }
        let now = updater::unix_now();
        if updater::is_due(self.settings.last_update_check, now) {
            self.settings.last_update_check = now;
            self.updater.check(ctx);
        }
    }

    fn toggle_scenery(&mut self, now: f64) {
        self.scenery = !self.scenery;
        self.scenery_moved = now;
    }

    /// From the interface (0) to the scenery alone (1). The window opens on the scenery, and the
    /// water brings the interface in.
    fn opening(&mut self, ctx: &egui::Context) -> f32 {
        let alone = self.scenery || !self.shown;
        self.shown = true;
        if !self.animated() {
            return if self.scenery { 1.0 } else { 0.0 };
        }
        let id = Id::unique("scenery");
        ctx.animate_bool_with_time_and_easing(id, alone, 0.9, easing::cubic_in_out)
    }

    /// From a download to tell about (0) to none (1), when its room goes to the rest.
    fn idle(&mut self, ctx: &egui::Context, snap: &Snapshot) -> f32 {
        self.watched |= snap.active.is_some();
        let idle = nothing_to_tell(snap, self.watched);
        if !self.animated() {
            return if idle { 1.0 } else { 0.0 };
        }
        ctx.animate_bool_with_time_and_easing(Id::unique("idle"), idle, 0.9, easing::cubic_in_out)
    }
}

/// Is there no download to tell about? The end of one that was `watched` is news. What was there
/// already when the window opened isn't.
fn nothing_to_tell(snap: &Snapshot, watched: bool) -> bool {
    !snap.looked() || (snap.all_done && !watched)
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut RawInput) {
        if let Some(script) = &mut self.script {
            script.play(ctx, input);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        draw(self, ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.engine.shutdown();
        self.sim = None;
        if self.settings != self.saved {
            self.settings.save();
        }
    }
}

/// How far down a window each point of the drawing (1200 × 800) goes, and the size of the letters
/// and the small pieces in it, for the drawing's.
fn sizes(screen: Rect) -> (f32, f32) {
    let down = screen.height() / 800.0;
    let size = down.min(screen.width() / 1150.0).clamp(0.9, 1.6);
    // (In steps: each size of letters takes room on the GPU.)
    (down, (size * 20.0).round() / 20.0)
}

/// Where the pieces go.
#[derive(Clone, Copy)]
enum Layout {
    Pair(pair::Layout),
    Solo(solo::Layout),
}

impl Layout {
    /// `open` goes from the interface to the scenery alone, and `idle` from a download to none.
    fn new(look: Look, screen: Rect, open: f32, idle: f32) -> Self {
        match look {
            Look::Pair => Layout::Pair(pair::Layout::new(screen, open, idle)),
            Look::Solo => Layout::Solo(solo::Layout::new(screen, open, idle)),
        }
    }

    fn stage(&self) -> Stage {
        match self {
            Layout::Pair(l) => Stage::Pair(l.stage),
            Layout::Solo(l) => Stage::Solo(l.stage),
        }
    }

    fn connection(&self) -> Place {
        match self {
            Layout::Pair(l) => l.connection(),
            Layout::Solo(l) => l.connection(),
        }
    }

    fn cdn(&self) -> Place {
        match self {
            Layout::Pair(l) => l.cdn(),
            Layout::Solo(l) => l.cdn(),
        }
    }

    /// The row of tiles along the bottom, and the size of their numbers.
    fn tiles(&self) -> (Rect, f32) {
        match self {
            Layout::Pair(l) => l.tiles(),
            Layout::Solo(l) => l.tiles(),
        }
    }
}

fn draw(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let screen = ui.max_rect();
    let (now, focused) = ui.input(|i| (i.time, i.focused));
    let dt = app.last_time.map_or(0.0, |l| (now - l).clamp(0.0, 0.1));
    app.last_time = Some(now);
    // The animations rest while the window is in the background.
    let live = focused || app.shot.is_some();
    if app.animated() && live {
        app.clock += dt;
    }
    let t = app.clock as f32;
    app.look_for_updates(&ctx);
    app.sync(now);
    let p = app.palette(&ctx);
    let snap = app.engine.snapshot();

    let painter = ui.painter().clone();
    let animated = app.animated();
    let open = app.opening(&ctx);
    let idle = app.idle(&ctx, &snap);
    let lay = Layout::new(app.look(), screen, open, idle);
    app.scene.paint(&ctx, &painter, &lay.stage(), &p, t, animated);
    // The window moves by any part of it that isn't a button.
    let background = ui.interact(screen, Id::unique("background"), Sense::click_and_drag());
    if background.drag_started() {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }

    shortcuts(app, ui, now);
    let shown = 1.0 - 2.0 * open;
    if shown > 0.0 {
        ui.scope(|ui| {
            ui.multiply_opacity(shown);
            match &lay {
                Layout::Pair(_) => pair::bar(ui, &p, screen),
                Layout::Solo(lay) => lay.dividers(ui, &p),
            }
            title_bar(app, ui, &p, screen, &snap, &background);
            connection_part(app, ui, &p, &lay.connection(), &snap);
            cdn_part(app, ui, &p, &lay.cdn(), &snap);
            // (Gone before the rest gets to its place.)
            let told = 1.0 - 3.0 * idle;
            if told > 0.0 {
                ui.multiply_opacity(told);
                download_part(app, ui, &p, &lay, &snap, t);
            }
        });
    }
    if app.scenery {
        scenery_mode(app, ui, &p, screen, &snap, now, open);
    } else {
        resize_borders(ui, screen);
    }
    screenshot(app, &ctx, now);

    let ms = if animated && live { 33 } else { 250 };
    ctx.request_repaint_after(Duration::from_millis(ms));
}

fn shortcuts(app: &mut App, ui: &Ui, now: f64) {
    let (c, esc) = ui.input(|i| {
        (
            i.key_pressed(Key::C) && i.modifiers.is_none(),
            i.key_pressed(Key::Escape),
        )
    });
    if c || (esc && app.scenery) {
        app.toggle_scenery(now);
    }
}

/// The open-on-start popup for a picture (`--shot-view`), once.
fn open_for_picture(app: &mut App, ctx: &egui::Context, view: &str, resp: &egui::Response) {
    if app.open_view.as_deref() == Some(view) {
        app.open_view = None;
        egui::Popup::open_id(ctx, egui::Popup::default_response_id(resp));
    }
}

// ---------------------------------------------------------------------------------------
// Title bar.

/// The name's letters, where the program's icon is 36 points tall.
pub const NAME: f32 = 20.5;

/// The program's icon and name, in letters of this size, on the left of a title bar. Returns where
/// the name ends.
pub fn name_plate(ui: &Ui, p: &Palette, icon: Option<&TextureHandle>, left: f32, cy: f32, size: f32) -> f32 {
    let mut x = left;
    if let Some(icon) = icon {
        let side = (36.0 * size / NAME).round();
        let r = Rect::from_center_size(pos2(x + side / 2.0, cy), vec2(side, side));
        egui::Image::new(SizedTexture::new(icon.id(), r.size()))
            .corner_radius((side * 0.22) as u8)
            .paint_at(ui, r);
        x = r.right() + side / 3.0;
    }
    x + w::label_at(ui.painter(), x, cy, install::APP_NAME, theme::semi(size), p.title)
}

/// Minimize and close, at the right end of a title bar. Returns where they start.
pub fn window_buttons(ui: &mut Ui, p: &Palette, right: f32, cy: f32, can_close: bool) -> f32 {
    let ctx = ui.ctx().clone();
    let size = vec2(44.0, 36.0);
    let close = Rect::from_center_size(pos2(right - 33.0, cy), size);
    ui.add_enabled_ui(can_close, |ui| {
        if w::window_button(ui, p, close, ic::CLOSE, true, "close").clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    });
    let min = close.translate(vec2(-size.x, 0.0));
    if w::window_button(ui, p, min, ic::MINIMIZE, false, "minimize").clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    min.left()
}

fn title_bar(
    app: &mut App,
    ui: &mut Ui,
    p: &Palette,
    screen: Rect,
    snap: &Snapshot,
    background: &egui::Response,
) {
    let ctx = ui.ctx().clone();
    let (height, middle, name) = match app.look() {
        Look::Pair => (pair::BAR_H, pair::BAR_H / 2.0, 17.0),
        Look::Solo => (72.0, 37.0, NAME),
    };
    let on_bar = |at: egui::Pos2| at.y < screen.top() + height;
    if background.double_clicked() && background.interact_pointer_pos().is_some_and(on_bar) {
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    let cy = screen.top() + middle;
    let end = name_plate(ui, p, app.icon.as_ref(), screen.left() + 18.0, cy, name);
    if app.sim.is_some() {
        // On the name's baseline.
        let size = 14.0;
        let cy = cy + (name - size) * w::CAP / 2.0;
        w::label_at(ui.painter(), end + 12.0, cy, tr!("demonstração", "demo"), theme::body(size), p.dim);
    }

    // Window buttons, then the others.
    let buttons = window_buttons(ui, p, screen.right(), cy, true);
    if app.look() == Look::Pair {
        ui.painter().vline(buttons, cy - 9.0..=cy + 9.0, Stroke::new(1.0, p.border_strong));
    }
    let mut cx = buttons - 34.0;
    let gear = w::icon_button(ui, p, pos2(cx, cy), ic::SETTINGS, 18.0, tr!("Configurações", "Settings"), "settings");
    open_for_picture(app, &ctx, "settings", &gear);
    settings_popup(app, p, &gear, snap);
    cx -= 43.0;
    let info = w::icon_button(ui, p, pos2(cx, cy), ic::INFO, 18.0, tr!("Créditos", "Credits"), "credits");
    open_for_picture(app, &ctx, "credits", &info);
    credits_popup(app, p, &info);
    cx -= 43.0;
    let log = w::icon_button(ui, p, pos2(cx, cy), ic::LIST, 18.0, tr!("Registro", "Log"), "log");
    open_for_picture(app, &ctx, "log", &log);
    log_popup(p, &log, snap);
    cx -= 43.0;
    let scenery = w::icon_button(
        ui,
        p,
        pos2(cx, cy),
        ic::SCENERY,
        18.0,
        tr!("Só o cenário (C)", "Scenery only (C)"),
        "scenery",
    );
    if scenery.clicked() {
        let now = ui.input(|i| i.time);
        app.toggle_scenery(now);
    }
    update_button(app, ui, p, pos2(cx - 32.0, cy));
}

/// A newer version: the button that puts it in this one's place, ending at `right`.
fn update_button(app: &App, ui: &mut Ui, p: &Palette, right: egui::Pos2) {
    let painter = ui.painter().clone();
    let say = |x: f32, s: &str, color: Color32| {
        w::text(&painter, pos2(x, right.y), s, theme::body(14.0), color, 420.0, Align::Max);
    };
    let (label, hint) = match app.updater.state() {
        State::Available(r) => (trf!("Atualizar para a {}", "Update to {}", r.version), r.notes),
        State::NotUpdated(_, e) => (tr!("Tentar de novo", "Try again").into(), e),
        State::Downloading(r, part) => {
            return say(right.x, &downloading(&r.version, part), p.muted);
        }
        _ => return,
    };
    let size = vec2(w::accent_width(&painter, &label), 32.0);
    let r = Rect::from_min_size(pos2(right.x - size.x, right.y - size.y / 2.0), size);
    let mut button = w::accent_button(ui, p, r, &label, "update");
    if !hint.is_empty() {
        button = button.on_hover_text(hint);
    }
    if button.clicked() {
        app.updater.update(ui.ctx());
    }
    if matches!(app.updater.state(), State::NotUpdated(..)) {
        say(r.left() - 12.0, tr!("A atualização não deu certo", "The update didn't work"), p.amber);
    }
}

fn downloading(version: &str, part: f32) -> String {
    let percent = (part * 100.0).floor() as u32;
    trf!("Baixando a {}: {}%", "Downloading {}: {}%", version, percent)
}

/// The state in a few words, when there is no phase to tell about (scenery mode).
fn status(snap: &Snapshot) -> &'static str {
    match snap.game {
        GameState::NotFound => tr!("Jogo não encontrado", "Game not found"),
        _ if snap.all_done => tr!("Tudo baixado", "All downloaded"),
        GameState::Installed => tr!("Esperando o jogo", "Waiting for the game"),
        GameState::Running => tr!("Jogo aberto", "Game running"),
    }
}

// ---------------------------------------------------------------------------------------
// The two boosts.

/// The connection boost: the game's requests to its server once it runs through the relay, and
/// until then how to get there.
fn connection_part(app: &mut App, ui: &mut Ui, p: &Palette, place: &Place, snap: &Snapshot) {
    let on = app.settings.connection;
    let running = snap.connection.as_ref();
    let game_open = snap.game == GameState::Running;
    if let Setup::Steps { copied, opened } = app.setup {
        if running.is_none() {
            connection_steps(app, ui, p, place, (copied, opened), game_open);
            return;
        }
        // The game opened with the line: that was the last step.
        app.setup = Setup::Before;
    }
    if running.is_some() {
        // (Once the game closes, it may be another line.)
        app.old_line = None;
        if app.sim.is_none() {
            app.settings.connection_seen = true;
        }
    }
    let set_up = running.is_some() || app.settings.connection_seen;
    let state = match running {
        _ if !set_up => (tr!("Não configurado", "Not set up"), p.dim),
        _ if !on => (tr!("Desligado", "Off"), p.dim),
        Some(c) if c.bad_route() => (tr!("Rota ruim", "Bad route"), p.amber),
        Some(_) => (tr!("Ativo", "Active"), p.water),
        None => (tr!("Em espera", "Standing by"), p.muted),
    };
    let title = tr!("Boost da conexão", "Connection boost");
    let (clicked, line) = place.name(ui, p, "connection", title, state, set_up.then_some(on));
    if clicked {
        app.settings.connection = !on;
    }
    if line.hovered() {
        line.on_hover_text(connection_tip(running));
    }
    let Some(c) = running else {
        connection_setup(app, ui, p, place, game_open);
        return;
    };

    let per_request = c.typical_ms(on).or(c.typical_ms(!on));
    let numbers = [
        (tr!("Pedidos", "Requests"), fmt::int(c.requests), p.title),
        (tr!("Por pedido", "Per request"), seconds(per_request), p.title),
        (
            tr!("Ida e volta", "Round trip"),
            c.trip_ms.map_or("—".into(), |ms| format!("{} ms", fmt::dec(ms as f64, 0))),
            p.title,
        ),
        (
            tr!("Poupado", "Saved"),
            saved(c.saved_ms / 1000.0),
            p.title,
        ),
    ];
    let chart = place.figures(ui, p, numbers);
    let top = w::request_bars(ui.painter(), p, chart, &c.last, REQUESTS_CAP);
    let resp = ui.interact(chart, Id::unique("request-chart"), Sense::hover());
    if resp.hovered() && !c.last.is_empty() {
        resp.on_hover_text(trf!(
            "O tempo dos últimos pedidos do jogo ao servidor, de 0 a {} s. Em lilás, os que acharam uma conexão pronta.",
            "How long the game's last requests to its server took, from 0 to {} s. Lilac where a connection was ready.",
            fmt::dec(top as f64, 1)
        ));
    }
}

fn seconds(ms: Option<f32>) -> String {
    ms.map_or("—".into(), |ms| format!("{} s", fmt::dec(ms as f64 / 1000.0, 2)))
}

/// A time that adds up, in seconds at first.
fn saved(s: f64) -> String {
    if s < 100.0 {
        format!("{} s", fmt::dec(s, 1))
    } else if s < 3600.0 {
        format!("{} min", fmt::dec(s / 60.0, 0))
    } else {
        format!("{} h", fmt::dec(s / 3600.0, 1))
    }
}

/// What is missing for the game to run through the relay, and the button that helps with it.
fn connection_setup(app: &mut App, ui: &mut Ui, p: &Palette, place: &Place, game_open: bool) {
    let real = app.sim.is_none();
    let old_line = *app.old_line.get_or_insert_with(|| real && play::line_is_old());
    let text = match &app.setup {
        Setup::Failed(e) => trf!("Não deu certo: {}", "That didn't work: {}", e),
        _ if app.settings.connection_seen && game_open => tr!(
            "O jogo abriu sem o boost. Feche e abra de novo pela Steam.",
            "The game opened without the boost. Close it and open it again on Steam."
        )
        .into(),
        _ if old_line => tr!(
            "A linha na Steam ainda é a antiga. Troque pela nova.",
            "The line on Steam is still the old one. Replace it with the new one."
        )
        .into(),
        _ if app.settings.connection_seen => tr!(
            "Começa quando a Steam abrir o jogo.",
            "Starts when Steam opens the game."
        )
        .into(),
        Setup::Before => tr!(
            "Falta colar a linha nas Opções de inicialização do jogo na Steam.",
            "The line still has to go into the game's Launch Options on Steam."
        )
        .into(),
        _ => tr!(
            "O jogo abre uma conexão nova a cada pedido ao servidor. Com o boost, ela já está pronta.",
            "The game opens a new connection for every request to its server. With the boost, it's ready already."
        )
        .to_string(),
    };
    let top = place.message(ui, p, &text);
    let clicked = if app.settings.connection_seen && !old_line {
        let label = set_up_on_steam(place);
        let r = place.button(top, w::soft_width(ui.painter(), label));
        w::soft_button(ui, p, r, ic::GAME, label, "connection-setup").clicked()
    } else {
        let label = tr!("Configurar na Steam", "Set up on Steam");
        let r = place.button(top, w::accent_width(ui.painter(), label));
        w::accent_button(ui, p, r, label, "connection-setup").clicked()
    };
    if clicked {
        app.setup = match play::prepare() {
            Ok(()) => Setup::Steps {
                copied: copy_line(ui),
                opened: false,
            },
            Err(e) => Setup::Failed(e.to_string()),
        };
    }
}

fn set_up_on_steam(place: &Place) -> &'static str {
    if place.shape == Shape::Wide {
        tr!("Configurar na Steam", "Set up on Steam")
    } else {
        // (There is no room for more beside an icon.)
        tr!("Configurar", "Set up")
    }
}

/// Puts the line for Steam in the clipboard. Returns when, if it got there.
fn copy_line(ui: &Ui) -> Option<f64> {
    picker::copy(&play::launch_line()).then(|| ui.input(|i| i.time))
}

/// What to do on Steam, in place of the numbers, until the game opens with the line. The first
/// step is done already: the click that brought the steps copied the line.
fn connection_steps(
    app: &mut App,
    ui: &mut Ui,
    p: &Palette,
    place: &Place,
    (copied, opened): (Option<f64>, bool),
    game_open: bool,
) {
    place.name(ui, p, "connection", set_up_on_steam(place), ("", p.dim), None);
    if place.close(ui, p, tr!("Voltar", "Back"), "steps-back") {
        app.setup = Setup::Before;
        app.old_line = None;
    }

    let now = ui.input(|i| i.time);
    let steps = [
        Step {
            done: copied.is_some(),
            label: tr!("Copie a linha", "Copy the line"),
            action: Some(if copied.is_some_and(|at| now - at < 2.0) {
                tr!("Copiada", "Copied")
            } else {
                tr!("Copiar", "Copy")
            }),
        },
        Step {
            done: opened,
            label: tr!("Abra as propriedades do jogo", "Open the game's properties"),
            action: Some(tr!("Abrir", "Open")),
        },
        Step {
            done: false,
            label: if app.old_line == Some(true) {
                tr!("Troque em Geral › Opções de inicialização", "Replace it in General › Launch Options")
            } else {
                tr!("Cole em Geral › Opções de inicialização", "Paste it into General › Launch Options")
            },
            action: None,
        },
        Step {
            done: false,
            label: if game_open {
                tr!("Feche o jogo e abra de novo pela Steam", "Close the game and open it again on Steam")
            } else {
                tr!("Abra o jogo pela Steam", "Open the game on Steam")
            },
            action: None,
        },
    ];
    let (clicked, first) = place.steps(ui, p, &steps);
    if let Some(text) = first.filter(|text| text.hovered()) {
        text.on_hover_text(RichText::new(play::launch_line()).font(theme::mono(11.5)));
    }
    match clicked {
        Some(0) => app.setup = Setup::Steps { copied: copy_line(ui), opened },
        Some(_) => {
            picker::open_steam(game::STEAM_PROPERTIES);
            app.setup = Setup::Steps { copied, opened: true };
        }
        None => {}
    }
}

/// What the connection boost does, and what it did so far.
fn connection_tip(status: Option<&Status>) -> String {
    let mut tip = tr!(
        "O jogo abre uma conexão nova para cada pedido ao servidor. O booster já deixa algumas abertas, pelos melhores caminhos da rede, e cada pedido espera uma ida e volta a menos.",
        "The game opens a new connection for every request to its server. The booster has some open already, over the network's best paths, so each request waits one round trip less."
    )
    .to_string();
    if let Some(s) = status.filter(|s| s.bad_route()) {
        tip += &trf!(
            "\n\nA rota até o servidor está ruim: {} de cada 10 conexões novas se perdem. O booster usa as que passam.",
            "\n\nThe route to the server is bad: {} in 10 new connections get lost. The booster uses those that get through.",
            fmt::dec(10.0 * s.lost as f64, 0)
        );
    }
    if let Some(s) = status.filter(|s| s.requests > 0) {
        tip += &trf!(
            "\n\n{} de {} pedidos acharam uma conexão pronta.",
            "\n\n{} of {} requests found a connection ready.",
            fmt::int(s.ready),
            fmt::int(s.requests)
        );
        if let (Some(with), Some(without)) = (s.typical_ms(true), s.typical_ms(false)) {
            tip += &trf!(
                "\nCom ela: {} por pedido. Sem ela: {}.",
                "\nWith it: {} per request. Without it: {}.",
                seconds(Some(with)),
                seconds(Some(without))
            );
        }
    }
    tip
}

fn cdn_part(app: &mut App, ui: &mut Ui, p: &Palette, place: &Place, snap: &Snapshot) {
    let on = app.boost_on();
    let title = tr!("Boost da CDN", "CDN boost");
    let (clicked, line) = place.name(ui, p, "cdn", title, boost_label(snap, p), Some(on));
    if clicked {
        app.settings.boost = !on;
        app.over.boost = None;
    }
    // What the state means, and where the warmer is connected.
    if line.hovered() {
        line.on_hover_text(boost_tip(snap, app.sent.pin));
    }
    if let BoostState::Stopped(reason) = snap.boost {
        let top = place.message(ui, p, stop_text(reason));
        let label = tr!("Tentar de novo", "Try again");
        let r = place.button(top, w::accent_width(ui.painter(), label));
        if w::accent_button(ui, p, r, label, "resume").clicked() {
            app.engine.resume();
        }
        return;
    }

    let wv = &snap.warmer;
    let ttfb = wv.ttfb_ms;
    let numbers = [
        (tr!("Aquecidos", "Warmed"), fmt::int(wv.ok), p.title),
        (
            tr!("Resposta", "Response"),
            ttfb.map_or("—".into(), |ms| format!("{} ms", fmt::dec(ms as f64, 0))),
            // (Quick: the files were in the CDN's cache.)
            if ttfb.is_some_and(|ms| ms < HIT_MS) { p.good } else { p.title },
        ),
        (tr!("Pedidos/s", "Requests/s"), fmt::dec(wv.rate as f64, 0), p.title),
        (
            tr!("Erros", "Errors"),
            fmt::int(wv.errors),
            if wv.errors > 0 { p.danger } else { p.title },
        ),
    ];
    let chart = place.figures(ui, p, numbers);
    let top = w::sparkline(ui.painter(), p, chart, &snap.history, &snap.history_boosted, HISTORY_CAP);
    let resp = ui.interact(chart, Id::unique("speed-chart"), Sense::hover());
    if resp.hovered() && snap.history.len() > 1 {
        resp.on_hover_text(trf!(
            "A velocidade do jogo nos últimos minutos, de 0 a {} arq/s. Em lilás, enquanto o boost aquecia a CDN.",
            "The game's speed over the last few minutes, from 0 to {} files/s. Lilac while the boost was warming the CDN.",
            fmt::dec(top as f64, 0)
        ));
    }
}

fn boost_label(snap: &Snapshot, p: &Palette) -> (&'static str, Color32) {
    match snap.boost {
        BoostState::Off => (tr!("Desligado", "Off"), p.dim),
        BoostState::Standby => (tr!("Em espera", "Standing by"), p.muted),
        BoostState::Searching => (tr!("Procurando", "Searching"), p.water),
        BoostState::Checking => (tr!("Medindo", "Checking"), p.water),
        BoostState::Warming => (tr!("Aquecendo", "Warming"), p.boost),
        BoostState::AlreadyWarm => (tr!("Já quente", "Already warm"), p.good),
        BoostState::CaughtUp => (tr!("Em dia", "Caught up"), p.good),
        BoostState::Stopped(_) => (tr!("Parado", "Stopped"), p.danger),
        BoostState::Done => (tr!("Concluído", "Done"), p.good),
    }
}

// ---------------------------------------------------------------------------------------
// The download: the real progress of the phase being downloaded, and a tile for each phase.

fn active_phase(snap: &Snapshot) -> Option<&PhaseView> {
    snap.active.and_then(|n| snap.phases.get(n as usize - 1))
}

fn files_frac(ph: &PhaseView) -> f32 {
    if ph.files > 0 {
        ph.files_done as f32 / ph.files as f32
    } else {
        0.0
    }
}

/// How far the download got.
enum Progress {
    /// The phase being downloaded: the part that is there already (0..1) in the big number, the
    /// name and the time left over the bar, the files and the speed under it.
    Part {
        part: f32,
        title: String,
        eta: String,
        files: String,
        speed: String,
        /// `files` at the end of the phase, when it is longest.
        longest: String,
    },
    /// The phase's file list is being read: its end isn't known yet.
    Reading(String),
    /// Nothing is being downloaded: the state in big letters, and what to do about it.
    State(&'static str, String),
}

fn files_of(done: usize, all: usize) -> String {
    trf!("{} de {} arquivos", "{} of {} files", fmt::int(done as u64), fmt::int(all as u64))
}

fn progress_of(snap: &Snapshot) -> Progress {
    match (active_phase(snap), snap.game) {
        _ if snap.all_done => Progress::Part {
            part: 1.0,
            title: tr!("Tudo baixado", "All downloaded").into(),
            eta: String::new(),
            files: String::new(),
            speed: String::new(),
            longest: String::new(),
        },
        (_, GameState::NotFound) => Progress::State(
            tr!("Jogo não\nencontrado", "Game not\nfound"),
            tr!(
                "Ele não está nas bibliotecas da Steam.",
                "It isn't in any Steam library."
            )
            .into(),
        ),
        (Some(ph), _) if ph.known => Progress::Part {
            part: files_frac(ph),
            title: trf!("Fase {} de {}", "Phase {} of {}", ph.n, snap.phases.len()),
            eta: snap
                .eta_secs
                .map(|e| trf!("faltam {}", "{} left", fmt::eta(e)))
                .unwrap_or_default(),
            files: files_of(ph.files_done, ph.files),
            speed: trf!("{} arq/s", "{} files/s", fmt::dec(snap.files_rate as f64, 1)),
            longest: files_of(ph.files, ph.files),
        },
        (Some(ph), _) => Progress::Reading(trf!(
            "Lendo a lista\nda fase {}",
            "Reading the list\nof phase {}",
            ph.n
        )),
        (None, GameState::Installed) => {
            // A phase left half done when the game closed.
            let stopped = snap
                .phases
                .iter()
                .find(|ph| ph.state == PhaseState::Active)
                .map(|ph| ph.n);
            Progress::State(
                tr!("Esperando\no jogo", "Waiting for\nthe game"),
                match stopped {
                    Some(n) => trf!(
                        "O download parou na fase {}. Abra o Another Eden pela Steam para continuar.",
                        "The download stopped in phase {}. Open Another Eden on Steam to go on.",
                        n
                    ),
                    None if snap.boost == BoostState::Off => tr!(
                        "Abra o Another Eden pela Steam.",
                        "Open Another Eden on Steam."
                    )
                    .into(),
                    None => tr!(
                        "Abra o Another Eden pela Steam. O boost começa sozinho.",
                        "Open Another Eden on Steam. The boost starts by itself."
                    )
                    .into(),
                },
            )
        }
        (None, _) => Progress::State(
            tr!("Jogo\naberto", "Game\nrunning"),
            tr!("Ele não está baixando agora.", "It isn't downloading right now.").into(),
        ),
    }
}

fn download_part(app: &mut App, ui: &mut Ui, p: &Palette, lay: &Layout, snap: &Snapshot, t: f32) {
    let area = match lay {
        Layout::Pair(l) => pair::download(app, ui, p, l, snap, t),
        Layout::Solo(l) => solo::download(app, ui, p, l, snap, t),
    };
    // What the numbers mean, on hover.
    let resp = ui.interact(area, Id::unique("download-progress"), Sense::hover());
    if resp.hovered() {
        resp.on_hover_text(progress_tip(snap));
    }
    let (row, size) = lay.tiles();
    w::phase_tiles(ui, p, &app.scene, row, size, &snap.phases, t);
}

fn percent(part: f32) -> String {
    format!("{}%", (part * 100.0).floor() as u32)
}

/// The part that is there already, on its way to what it is now. (The end is the end at once.)
fn moving(ui: &Ui, part: f32) -> f32 {
    let shown = ui.ctx().animate_value_with_time(Id::unique("part"), part, 0.6);
    if part >= 1.0 { 1.0 } else { shown }
}

/// The button that shows where the game is, with its top left corner at `at`.
fn choose_folder(app: &mut App, ui: &mut Ui, p: &Palette, at: egui::Pos2) {
    let label = tr!("Escolher pasta…", "Choose folder…");
    let r = Rect::from_min_size(at, vec2(w::accent_width(ui.painter(), label), 34.0));
    if w::accent_button(ui, p, r, label, "choose-folder").clicked() {
        choose_game_dir(app);
    }
}

/// Where the numbers come from, and why they differ from the game's own percentage.
fn progress_tip(snap: &Snapshot) -> String {
    let mut tip = String::new();
    if let Some(ph) = active_phase(snap).filter(|ph| ph.known) {
        tip += &format!("{} · {}\n\n", fmt::bytes_of(ph.bytes_done, ph.bytes), fmt::speed(snap.bytes_rate));
    }
    tip += tr!(
        "Progresso real, contado nos arquivos em disco. A porcentagem na tela do jogo conta bytes de tudo e pode ficar parada (0,00%, 3,63%) enquanto ele baixa.",
        "Real progress, counted from the files on disk. The game's own percentage counts bytes of everything and can sit still (0.00%, 3.63%) while it downloads."
    );
    if let Some(ph) = active_phase(snap).filter(|ph| ph.known) {
        tip += "\n\n";
        tip += &if ph.update {
            trf!(
                "Atualização: {} arquivos da fase mudaram desde a versão anterior.",
                "Update: {} of the phase's files changed since the previous version.",
                fmt::int(ph.files as u64)
            )
        } else {
            trf!(
                "A fase tem {} arquivos; {} já vieram com a instalação da Steam e o jogo baixa só estes {}.",
                "The phase has {} files; {} came with the Steam install and the game downloads only these {}.",
                fmt::int(ph.remote_files as u64),
                fmt::int(ph.remote_files.saturating_sub(ph.files) as u64),
                fmt::int(ph.files as u64)
            )
        };
    }
    if let Some(region) = &snap.region {
        tip += &trf!("\n\nRegião: {}", "\n\nRegion: {}", region.to_uppercase());
    }
    if let Some(dir) = &snap.dir {
        tip += &trf!("\n\nPasta: {}", "\n\nFolder: {}", shown_path(dir));
    }
    tip
}

// ---------------------------------------------------------------------------------------
// Scenery mode: only the characters and the water, with a caption about the download that fades away.

fn scenery_mode(app: &mut App, ui: &mut Ui, p: &Palette, screen: Rect, snap: &Snapshot, now: f64, open: f32) {
    let ctx = ui.ctx().clone();
    let moved = ui.input(|i| {
        i.pointer.delta() != egui::Vec2::ZERO
            || i.pointer.any_pressed()
            || i.smooth_scroll_delta != egui::Vec2::ZERO
    });
    if moved {
        app.scenery_moved = now;
    }
    // Fades out after 2.5 s of stillness (not in a picture).
    let still = if app.shot.is_some() {
        1.0
    } else {
        1.0 - (((now - app.scenery_moved) as f32 - 2.5) / 0.5).clamp(0.0, 1.0)
    };
    if still <= 0.01 {
        ctx.set_cursor_icon(CursorIcon::None);
        return;
    }
    ui.scope(|ui| {
        ui.multiply_opacity(still * (2.0 * open - 1.0).clamp(0.0, 1.0));
        let painter = ui.painter().clone();
        // "Back", in the top corner.
        let label = tr!("Voltar (Esc)", "Back (Esc)");
        let size = vec2(w::soft_width(&painter, label), 36.0);
        let b = Rect::from_min_size(pos2(screen.right() - 20.0 - size.x, screen.top() + 19.0), size);
        if w::soft_button(ui, p, b, ic::COLLAPSE, label, "scenery-back").clicked() {
            app.toggle_scenery(now);
        }

        // The download, at the bottom.
        if nothing_to_tell(snap, app.watched) {
            return;
        }
        let text = match active_phase(snap).filter(|ph| ph.known) {
            Some(ph) => trf!(
                "Fase {} de {} · {} · {} arq/s",
                "Phase {} of {} · {} · {} files/s",
                ph.n,
                snap.phases.len(),
                fmt::pct(files_frac(ph) as f64),
                fmt::dec(snap.files_rate as f64, 1)
            ),
            None => status(snap).into(),
        };
        let font = theme::semi(16.0);
        let plate = Rect::from_center_size(
            pos2(screen.center().x, screen.bottom() - 46.0),
            vec2(w::text_width(&painter, &text, font.clone()) + 52.0, 42.0),
        );
        w::plate(&painter, plate, 5.0, p.panel.gamma_multiply(0.8), Stroke::new(1.2, p.border_strong));
        w::text(&painter, plate.center(), &text, font, p.title, plate.width(), Align::Center);
    });
}

// ---------------------------------------------------------------------------------------
// Popups.

fn popup_title(ui: &mut Ui, p: &Palette, title: &str) {
    ui.label(RichText::new(title).font(theme::title(20.0)).color(p.title));
}

fn note(ui: &mut Ui, p: &Palette, s: &str) {
    ui.label(RichText::new(s).size(12.5).color(p.dim));
}

fn settings_popup(app: &mut App, p: &Palette, resp: &egui::Response, snap: &Snapshot) {
    egui::Popup::from_toggle_button_response(resp)
        .frame(w::menu_frame(p))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(RectAlign::BOTTOM_END)
        .gap(6.0)
        .width(700.0)
        .show(|ui| settings_panel(app, ui, p, snap));
}

/// What the boosts do on the left, the choices on the right.
fn settings_panel(app: &mut App, ui: &mut Ui, p: &Palette, snap: &Snapshot) {
    ui.spacing_mut().item_spacing.y = 6.0;
    popup_title(ui, p, tr!("Configurações", "Settings"));
    w::divider(ui, p);
    ui.spacing_mut().item_spacing.x = 34.0;
    ui.columns(2, |sides| {
        for (k, side) in sides.iter_mut().enumerate() {
            side.spacing_mut().item_spacing.x = 8.0;
            side.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                if k == 0 {
                    switches(app, ui, p);
                    updates(app, ui, p);
                } else {
                    choices(app, ui, p, snap);
                }
            });
        }
    });
}

fn switches(app: &mut App, ui: &mut Ui, p: &Palette) {
    let mute = app.settings.mute_in_background;
    if w::switch_row(
        ui,
        p,
        tr!("Silenciar em segundo plano", "Mute in the background"),
        tr!("Sem som com outra janela na frente", "No sound with another window in front"),
        mute,
        "mute",
    ) {
        app.settings.mute_in_background = !mute;
    }
    let on = app.boost_on();
    if w::switch_row(
        ui,
        p,
        tr!("Boost da CDN", "CDN boost"),
        tr!("Aquece a CDN antes do jogo pedir", "Warms the CDN before the game asks"),
        on,
        "boost",
    ) {
        app.settings.boost = !on;
        app.over.boost = None;
    }
    let pin = app.sent.pin;
    if w::switch_row(
        ui,
        p,
        tr!("Usar os servidores do jogo", "Use the game's servers"),
        tr!("Desligado: o DNS do sistema escolhe", "Off: the system's DNS picks"),
        pin,
        "pin",
    ) {
        app.settings.pin = !pin;
        app.over.pin = None;
    }
    let next = app.settings.warm_next;
    if w::switch_row(
        ui,
        p,
        tr!("Aquecer o próximo grupo", "Warm the next group"),
        tr!("Para onde o DNS aponta agora", "Where DNS points now"),
        next,
        "warm-next",
    ) {
        app.settings.warm_next = !next;
    }
}

fn choices(app: &mut App, ui: &mut Ui, p: &Palette, snap: &Snapshot) {
    let width = ui.available_width();
    w::heading(ui, p, tr!("Pedidos ao mesmo tempo", "Requests at once"));
    let counts = [16usize, 32, 48, 64];
    let labels: Vec<String> = counts.iter().map(|n| n.to_string()).collect();
    let now = app.sent.concurrency;
    let choices: Vec<_> = counts
        .iter()
        .zip(&labels)
        .map(|(n, label)| (*n == now, label.as_str()))
        .collect();
    if let Some(k) = w::selector(ui, p, width, "concurrency", &choices) {
        app.settings.concurrency = counts[k];
        app.over.concurrency = None;
    }

    w::heading(ui, p, tr!("Não aquecer arquivos maiores que", "Skip files larger than"));
    let sizes = [1u32, 2, 4, 8, 0];
    let names = ["1 MB", "2 MB", "4 MB", "8 MB", tr!("Todos", "Any")];
    let now = app.sent.max_size;
    let choices: Vec<_> = sizes
        .iter()
        .zip(names)
        .map(|(s, name)| (*s as u64 * 1_048_576 == now, name))
        .collect();
    if let Some(k) = w::selector(ui, p, width, "max-size", &choices) {
        app.settings.max_size_mb = sizes[k];
        app.over.max_size = None;
    }

    w::heading(ui, p, tr!("Cenário", "Scenery"));
    let look = app.look();
    let choices = [
        (look == Look::Pair, tr!("Dupla", "The pair")),
        (look == Look::Solo, "Dewey AS"),
    ];
    if let Some(k) = w::selector(ui, p, width, "look", &choices) {
        app.settings.look = [Look::Pair, Look::Solo][k];
        app.over.look = None;
    }
    let choices = [
        (app.settings.animated, tr!("Animado", "Animated")),
        (!app.settings.animated, tr!("Parado", "Still")),
    ];
    if let Some(k) = w::selector(ui, p, width, "scenery", &choices) {
        app.settings.animated = k == 0;
    }

    w::heading(ui, p, tr!("Idioma", "Language"));
    let language = app.language();
    let choices = [
        (language == Language::En, "English"),
        (language == Language::Pt, "Português"),
    ];
    if let Some(k) = w::selector(ui, p, width, "language", &choices) {
        app.settings.language = [Language::En, Language::Pt][k];
        app.over.language = None;
    }

    w::heading(ui, p, tr!("Pasta do jogo", "Game folder"));
    let chosen = app.sent.game_dir.is_some() && app.sim.is_none();
    let path = snap
        .dir
        .as_deref()
        .map(shown_path)
        .unwrap_or_else(|| tr!("não encontrada", "not found").into());
    ui.label(
        RichText::new(path)
            .size(12.5)
            .color(if snap.dir.is_some() { p.text } else { p.danger }),
    );
    ui.horizontal(|ui| {
        if w::soft_flow(ui, p, ic::FOLDER, tr!("Escolher…", "Choose…")).clicked() {
            choose_game_dir(app);
        }
        if chosen && w::soft_flow(ui, p, ic::REFRESH, tr!("Automática", "Automatic")).clicked() {
            app.settings.game_dir = None;
            app.over.game_dir = None;
        }
    });
}

/// This version, and whether there is a newer one.
fn updates(app: &mut App, ui: &mut Ui, p: &Palette) {
    w::heading(ui, p, tr!("Atualizações", "Updates"));
    let on = app.settings.check_updates;
    if w::switch_row(
        ui,
        p,
        tr!("Procurar atualizações", "Look for updates"),
        tr!("Uma vez por dia", "Once a day"),
        on,
        "updates",
    ) {
        app.settings.check_updates = !on;
    }
    let state = app.updater.state();
    let this = |about: &str| trf!("Versão {}{}", "Version {}{}", VERSION, about);
    let (text, color) = match &state {
        State::Idle => (this(""), p.text),
        State::Checking => (this(tr!(" · procurando…", " · checking…")), p.text),
        State::UpToDate => (this(tr!(" · é a mais nova", " · the latest")), p.text),
        State::Unpublished => (this(tr!(" · nenhuma outra publicada", " · no other published")), p.text),
        State::Available(r) => (this(&trf!(" · a {} já saiu", " · {} is out", r.version)), p.text),
        State::Downloading(r, part) => (downloading(&r.version, *part), p.text),
        State::Failed(e) | State::NotUpdated(_, e) => (e.clone(), p.amber),
    };
    let label = |text: String, color| egui::Label::new(RichText::new(text).size(13.5).color(color)).wrap();
    ui.add(label(text, color));
    match state {
        State::Checking | State::Downloading(..) => {}
        State::Available(r) | State::NotUpdated(r, _) => {
            if !r.notes.is_empty() {
                ui.add(label(r.notes, p.muted));
            }
            let update = trf!("Atualizar para a {}", "Update to {}", r.version);
            if w::soft_flow(ui, p, ic::DOWNLOAD, &update).clicked() {
                app.updater.update(ui.ctx());
            }
        }
        _ => {
            if w::soft_flow(ui, p, ic::REFRESH, tr!("Procurar agora", "Check now")).clicked() {
                app.updater.check(ui.ctx());
            }
        }
    }
}

fn open_log_folder(snap: &Snapshot) {
    let dir = snap
        .log_path
        .as_ref()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(app_dir);
    picker::open_folder(&dir);
}

fn credits_popup(app: &mut App, p: &Palette, resp: &egui::Response) {
    egui::Popup::from_toggle_button_response(resp)
        .frame(w::menu_frame(p))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(RectAlign::BOTTOM_END)
        .gap(6.0)
        .width(380.0)
        .show(|ui| {
            let max_h = (ui.ctx().content_rect().height() - 90.0).max(200.0);
            egui::ScrollArea::vertical()
                .max_height(max_h)
                .show(ui, |ui| credits_panel(app, ui, p));
        });
}

fn credits_panel(app: &App, ui: &mut Ui, p: &Palette) {
    ui.spacing_mut().item_spacing.y = 6.0;
    ui.horizontal(|ui| {
        if let Some(icon) = &app.icon {
            ui.add(
                egui::Image::new(SizedTexture::new(icon.id(), vec2(44.0, 44.0))).corner_radius(10),
            );
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(install::APP_NAME)
                        .font(theme::title(20.0))
                        .color(p.title),
                );
                ui.label(RichText::new(VERSION).size(12.5).color(p.dim));
            });
            note(
                ui,
                p,
                tr!("Para Another Eden na Steam", "For Another Eden on Steam"),
            );
        });
    });
    w::divider(ui, p);
    let sections = [
        (tr!("Criado por", "Created by"), "Oz Vessalius (@Silhatote)"),
        (
            tr!("Arte", "Artwork"),
            tr!(
                "Ícone e personagens: arte de Another Eden, ampliada e completada com IA. Todos os direitos pertencem à WFS e aos artistas. As ondas foram geradas por IA.",
                "Icon and characters: Another Eden artwork, enlarged and completed with AI. All rights belong to WFS and the artists. The waves were generated with AI."
            ),
        ),
        (
            tr!("Boost da CDN", "CDN boost"),
            tr!(
                "Pede à CDN do jogo, antes dele, os arquivos que ele ainda vai baixar, nos mesmos servidores que ele usa, e descarta as respostas.",
                "Asks the game's CDN, ahead of the game, for the files it is about to download, on the same servers it uses, and throws the answers away."
            ),
        ),
        (
            tr!("Boost da conexão", "Connection boost"),
            tr!(
                "Repassa os pedidos do jogo ao servidor por conexões já abertas. Eles seguem cifrados de ponta a ponta: o booster não consegue ler.",
                "Passes the game's requests to its server over connections that are already open. They stay encrypted end to end: the booster can't read them."
            ),
        ),
        (tr!("Feito com", "Built with"), "Rust · egui · reqwest · rustls · tokio"),
    ];
    for (label, text) in sections {
        w::heading(ui, p, label);
        ui.add(egui::Label::new(RichText::new(text).size(13.5).color(p.text)).wrap());
    }
    w::divider(ui, p);
    ui.add(
        egui::Label::new(
            RichText::new(tr!(
                "Ferramenta não oficial, sem afiliação com a WFS nem aprovação dela. Another Eden é marca da WFS. Não modifica o jogo, seus arquivos nem a rede do PC, e não lê os dados da sua conta.",
                "Unofficial tool, not affiliated with or endorsed by WFS. Another Eden is a trademark of WFS. It doesn't modify the game, its files or the PC's network settings, and doesn't read your account data."
            ))
            .size(12.5)
            .color(p.dim),
        )
        .wrap(),
    );
}

fn log_popup(p: &Palette, resp: &egui::Response, snap: &Snapshot) {
    egui::Popup::from_toggle_button_response(resp)
        .frame(w::menu_frame(p))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(RectAlign::BOTTOM_END)
        .gap(6.0)
        .width(470.0)
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr!("Registro", "Log"))
                        .font(theme::title(20.0))
                        .color(p.title),
                );
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if w::soft_flow(ui, p, ic::FOLDER, tr!("Abrir a pasta", "Open the folder")).clicked() {
                        open_log_folder(snap);
                    }
                });
            });
            w::divider(ui, p);
            // A fixed height: the list grows while the popup is open.
            let max_h = (ui.ctx().content_rect().height() * 0.42).clamp(160.0, 320.0);
            egui::ScrollArea::vertical()
                .max_height(max_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for e in &snap.log {
                        let (text, tone) = describe(&e.kind);
                        let color = tone_color(tone, p);
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new(&e.clock).font(theme::mono(11.0)).color(p.dim));
                            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
                            ui.painter().circle_filled(pos2(dot.center().x, dot.top() + 8.0), 2.5, color);
                            ui.add(egui::Label::new(RichText::new(text).size(13.5).color(p.text)).wrap());
                        });
                    }
                });
        });
}

// ---------------------------------------------------------------------------------------
// The texts.

fn tone_color(tone: Tone, p: &Palette) -> Color32 {
    match tone {
        Tone::Good => p.good,
        Tone::Bad => p.danger,
        Tone::Boost => p.boost,
        Tone::Plain => p.link,
    }
}

/// What the CDN boost is doing, in a sentence.
fn boost_meaning(snap: &Snapshot) -> &'static str {
    match snap.boost {
        BoostState::Off => tr!(
            "Desligado: só o progresso real aparece.",
            "Off: only the real progress is shown."
        ),
        BoostState::Standby => tr!(
            "Começa sozinho quando o jogo baixar e para quando ele terminar.",
            "Starts by itself when the game downloads, and stops when it's done."
        ),
        BoostState::Searching => tr!(
            "Procurando os servidores da CDN em que o jogo está conectado.",
            "Looking up the CDN servers the game is connected to."
        ),
        BoostState::Checking => tr!(
            "Pedindo alguns arquivos para ver se a CDN já os tem em cache.",
            "Asking for a few files to see whether the CDN already has them cached."
        ),
        BoostState::Warming => tr!(
            "Pedindo à CDN, antes do jogo, os arquivos que ele vai baixar, nos mesmos servidores que ele usa.",
            "Asking the CDN, ahead of the game, for the files it is about to download, on the servers it uses."
        ),
        BoostState::AlreadyWarm => tr!(
            "A CDN já tem os arquivos em cache: o limite é o próprio jogo.",
            "The CDN already has the files cached: the game itself is the limit."
        ),
        BoostState::CaughtUp => tr!(
            "Tudo o que falta já está em cache na CDN.",
            "Everything still to come is already cached on the CDN."
        ),
        BoostState::Stopped(reason) => stop_text(reason),
        BoostState::Done => tr!("Nada mais para baixar.", "Nothing left to download."),
    }
}

fn stop_text(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Forbidden => tr!(
            "A CDN respondeu 403 (proibido) e o boost parou.",
            "The CDN answered 403 (forbidden), so the boost stopped."
        ),
        StopReason::TooManyRequests => tr!(
            "A CDN respondeu 429 (pedidos demais) e o boost parou.",
            "The CDN answered 429 (too many requests), so the boost stopped."
        ),
        StopReason::Errors => tr!(
            "Mais de 1% das respostas foram erros e o boost parou.",
            "More than 1% of the answers were errors, so the boost stopped."
        ),
    }
}

/// The CDN boost's state on hover: what it means, where the game and the warmer are connected, and
/// every server group with its numbers.
fn boost_tip(snap: &Snapshot, pin: bool) -> String {
    format!(
        "{}\n\n{}\n\n{}",
        boost_meaning(snap),
        cdn_line(snap, pin),
        groups_tip(snap)
    )
}

/// Every server group the warmer knows, with its numbers.
fn groups_tip(snap: &Snapshot) -> String {
    let w = &snap.warmer;
    let mut lines: Vec<String> = Vec::new();
    if w.groups.is_empty() {
        lines.push(tr!("Nenhum grupo de servidores ainda.", "No server groups yet.").into());
    }
    for g in &w.groups {
        let at = g
            .ip
            .map_or_else(|| tr!("DNS do sistema", "system DNS").to_string(), |i| i.to_string());
        let source = match g.source {
            Some(Source::Game) => trf!(
                "conectado ao jogo ({})",
                "the game's ({} connections)",
                g.game_conns
            ),
            Some(Source::Dns) => tr!("para onde o DNS aponta", "where DNS points").into(),
            Some(Source::System) | None => tr!("DNS do sistema", "system DNS").into(),
        };
        let mode = match g.mode {
            Some(Mode::Probing) => tr!("testando", "probing"),
            Some(Mode::Checking) => tr!("medindo o cache", "checking the cache"),
            Some(Mode::Warming) => tr!("aquecendo", "warming"),
            Some(Mode::AlreadyWarm) => tr!("já estava quente", "already warm"),
            Some(Mode::CaughtUp) => tr!("em dia", "caught up"),
            Some(Mode::Backoff) => tr!("esperando (erros)", "waiting (errors)"),
            Some(Mode::Invalid) => tr!("não serve", "not usable"),
            None => "—",
        };
        let idle = if g.active {
            ""
        } else {
            tr!(" · fora da lista agora", " · not in use now")
        };
        let answers = g.hits + g.misses;
        let cached = if answers > 0 {
            fmt::pct(g.hits as f64 / answers as f64)
        } else {
            "—".into()
        };
        let ttfb = g
            .ttfb_ms
            .map_or("—".into(), |ms| format!("{} ms", fmt::dec(ms as f64, 0)));
        lines.push(format!("{} · {at}", g.key));
        lines.push(format!("{source} · {mode}{idle}"));
        lines.push(trf!(
            "{} aquecidos · faltam {} · {} erros",
            "{} warmed · {} to go · {} errors",
            fmt::int(g.warmed as u64),
            fmt::int(g.pending as u64),
            fmt::int(g.errors)
        ));
        lines.push(trf!(
            "já em cache: {} · resposta: {}",
            "already cached: {} · response: {}",
            cached,
            ttfb
        ));
        lines.push(String::new());
    }
    lines.push(trf!(
        "Fila: {} arquivos · {} em andamento",
        "Queue: {} files · {} in flight",
        fmt::int(w.queue as u64),
        w.in_flight
    ));
    lines.push(trf!(
        "{} pedidos · {} recebidos e descartados",
        "{} requests · {} received and discarded",
        fmt::int(w.requests),
        fmt::bytes(w.bytes)
    ));
    if !w.enabled {
        lines.push(tr!("Pausado.", "Paused.").into());
    }
    lines.join("\n")
}

/// Where the game and the warmer are connected.
fn cdn_line(snap: &Snapshot, pin: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(host) = &snap.cdn_host {
        parts.push(format!("CDN {host}"));
    }
    let conns: u32 = snap.game_servers.iter().map(|(_, n)| n).sum();
    if let Some((ip, _)) = snap.game_servers.first() {
        parts.push(trf!(
            "jogo em {} ({} conexões)",
            "game on {} ({} connections)",
            ip,
            conns
        ));
    }
    if !pin {
        parts.push(tr!("sem fixar IP (DNS do sistema)", "not pinned (system DNS)").into());
    } else {
        let game_groups: Vec<String> = snap
            .game_servers
            .iter()
            .map(|(ip, _)| crate::engine::group_of(*ip))
            .collect();
        for g in snap.warmer.groups.iter().filter(|g| {
            g.active && g.source == Some(Source::Dns) && !game_groups.contains(&g.key)
        }) {
            if let Some(ip) = g.ip {
                parts.push(trf!("DNS agora {}", "DNS now {}", ip));
            }
        }
    }
    if parts.is_empty() {
        tr!(
            "Nenhuma conexão com a CDN ainda.",
            "No connection to the CDN yet."
        )
        .into()
    } else {
        parts.join("  ·  ")
    }
}

fn describe(kind: &LogKind) -> (String, Tone) {
    match kind {
        LogKind::Started => (
            tr!("AE Booster iniciado.", "AE Booster started.").into(),
            Tone::Plain,
        ),
        LogKind::GameFolder(p) => (
            trf!("Pasta do jogo: {}", "Game folder: {}", shown_path(p)),
            Tone::Plain,
        ),
        LogKind::NoGameFolder => (
            tr!("Pasta do jogo não encontrada.", "Game folder not found.").into(),
            Tone::Bad,
        ),
        LogKind::GameOpened(pid) => (
            trf!("Jogo aberto (PID {}).", "Game running (PID {}).", pid),
            Tone::Good,
        ),
        LogKind::GameClosed => (tr!("Jogo fechado.", "Game closed.").into(), Tone::Plain),
        LogKind::SteamList { files } => (
            trf!(
                "Lista da instalação da Steam: {} arquivos.",
                "Steam install list: {} files.",
                fmt::int(*files as u64)
            ),
            Tone::Plain,
        ),
        LogKind::PhasePlan {
            phase,
            files,
            bytes,
            from_steam,
            update,
        } => (
            if *update {
                trf!(
                    "Fase {} (atualização): {} arquivos mudaram ({}).",
                    "Phase {} (update): {} files changed ({}).",
                    phase,
                    fmt::int(*files as u64),
                    fmt::bytes(*bytes)
                )
            } else {
                trf!(
                    "Fase {}: o jogo vai baixar {} arquivos ({}); {} vieram com a Steam.",
                    "Phase {}: the game downloads {} files ({}); {} came with Steam.",
                    phase,
                    fmt::int(*files as u64),
                    fmt::bytes(*bytes),
                    fmt::int(*from_steam as u64)
                )
            },
            Tone::Plain,
        ),
        LogKind::PhaseDone(n) => (trf!("Fase {} concluída.", "Phase {} done.", n), Tone::Good),
        LogKind::AllDone => (
            tr!("Todas as fases baixadas.", "All phases downloaded.").into(),
            Tone::Good,
        ),
        LogKind::Error(e) => (trf!("Erro: {}", "Error: {}", e), Tone::Bad),
        LogKind::Server(e) => match e {
            Event::Found { key, ip, source } => {
                let at = ip.map_or(key.clone(), |i| i.to_string());
                (
                    match source {
                        Source::Game => trf!(
                            "Servidor da CDN do jogo: {}.",
                            "The game's CDN server: {}.",
                            at
                        ),
                        Source::Dns => trf!(
                            "Servidor para onde o DNS aponta: {}.",
                            "Server DNS points to: {}.",
                            at
                        ),
                        Source::System => tr!(
                            "Usando o DNS do sistema (sem fixar IP).",
                            "Using the system's DNS (not pinned)."
                        )
                        .into(),
                    },
                    Tone::Plain,
                )
            }
            Event::Invalid { key, ip, error } => (
                trf!(
                    "Servidor {} não serve: {}",
                    "Server {} not usable: {}",
                    ip.map_or(key.clone(), |i| i.to_string()),
                    error
                ),
                Tone::Bad,
            ),
            Event::AlreadyWarm { key } => (
                trf!(
                    "Grupo {}: cache já quente; poupando banda.",
                    "Group {}: cache already warm; saving bandwidth.",
                    key
                ),
                Tone::Good,
            ),
            Event::Warming { key } => (
                trf!(
                    "Grupo {}: cache frio; aquecendo.",
                    "Group {}: cache cold; warming.",
                    key
                ),
                Tone::Boost,
            ),
            Event::CaughtUp { key } => (
                trf!(
                    "Grupo {}: tudo o que falta está quente.",
                    "Group {}: everything still to come is warm.",
                    key
                ),
                Tone::Good,
            ),
            Event::Backoff { key, secs } => (
                trf!(
                    "Grupo {}: erros; esperando {} s.",
                    "Group {}: errors; waiting {} s.",
                    key,
                    secs
                ),
                Tone::Bad,
            ),
            Event::Stopped(r) => (
                match r {
                    StopReason::Forbidden => tr!(
                        "Parado: a CDN respondeu 403.",
                        "Stopped: the CDN answered 403."
                    ),
                    StopReason::TooManyRequests => tr!(
                        "Parado: a CDN respondeu 429.",
                        "Stopped: the CDN answered 429."
                    ),
                    StopReason::Errors => tr!(
                        "Parado: mais de 1% de erros.",
                        "Stopped: more than 1% errors."
                    ),
                }
                .into(),
                Tone::Bad,
            ),
        },
        LogKind::BoostOn => (tr!("Boost ligado.", "Boost on.").into(), Tone::Boost),
        LogKind::BoostOff => (tr!("Boost desligado.", "Boost off.").into(), Tone::Plain),
        LogKind::Resumed => (tr!("Tentando de novo.", "Trying again.").into(), Tone::Plain),
        LogKind::Connection(true) => (
            tr!(
                "O jogo está aberto com o boost da conexão.",
                "The game is open with the connection boost."
            )
            .into(),
            Tone::Boost,
        ),
        LogKind::Connection(false) => (
            tr!("Boost da conexão encerrado.", "Connection boost ended.").into(),
            Tone::Plain,
        ),
    }
}

/// A folder as shown on screen (the demo's pretend install lives in a temporary folder).
fn shown_path(p: &std::path::Path) -> String {
    if crate::sim::is_sim_dir(p) {
        tr!("pasta de demonstração (temporária)", "demo folder (temporary)").into()
    } else {
        p.display().to_string()
    }
}

fn choose_game_dir(app: &mut App) {
    let title = tr!("Escolha a pasta do Another Eden", "Choose the Another Eden folder");
    let Some(mut dir) = picker::pick_folder(title) else {
        return;
    };
    // A Steam library or its "common" folder: look inside.
    for sub in [
        PathBuf::from(game::FOLDER),
        PathBuf::from("common").join(game::FOLDER),
        PathBuf::from("steamapps").join("common").join(game::FOLDER),
    ] {
        if !game::is_game_dir(&dir) && game::is_game_dir(&dir.join(&sub)) {
            dir = dir.join(sub);
        }
    }
    app.settings.game_dir = Some(dir);
    app.over.game_dir = None;
}

// ---------------------------------------------------------------------------------------
// The frameless window's borders.

fn resize_borders(ui: &Ui, screen: Rect) {
    let ctx = ui.ctx();
    let m = 6.0;
    let c = 14.0;
    let (l, r, t, b) = (screen.left(), screen.right(), screen.top(), screen.bottom());
    let zones = [
        (Rect::from_min_max(pos2(l, t), pos2(l + c, t + c)), ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
        (Rect::from_min_max(pos2(r - c, t), pos2(r, t + c)), ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
        (Rect::from_min_max(pos2(l, b - c), pos2(l + c, b)), ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
        (Rect::from_min_max(pos2(r - c, b - c), pos2(r, b)), ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
        (Rect::from_min_max(pos2(l + c, t), pos2(r - c, t + m)), ResizeDirection::North, CursorIcon::ResizeVertical),
        (Rect::from_min_max(pos2(l + c, b - m), pos2(r - c, b)), ResizeDirection::South, CursorIcon::ResizeVertical),
        (Rect::from_min_max(pos2(l, t + c), pos2(l + m, b - c)), ResizeDirection::West, CursorIcon::ResizeHorizontal),
        (Rect::from_min_max(pos2(r - m, t + c), pos2(r, b - c)), ResizeDirection::East, CursorIcon::ResizeHorizontal),
    ];
    for (k, (zone, dir, cursor)) in zones.into_iter().enumerate() {
        let resp = ui.interact(zone, Id::unique(("border", k)), Sense::drag());
        if resp.hovered() || resp.dragged() {
            ctx.set_cursor_icon(cursor);
        }
        if resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

// ---------------------------------------------------------------------------------------
// Screenshots for the README (`--screenshot <file.png>`).

fn screenshot(app: &mut App, ctx: &egui::Context, now: f64) {
    let Some(shot) = &mut app.shot else {
        return;
    };
    if shot.done.load(Ordering::Relaxed) {
        ctx.send_viewport_cmd(ViewportCommand::Close);
        return;
    }
    let start = *shot.start.get_or_insert(now);
    if !shot.requested && now - start >= shot.after {
        shot.requested = true;
        test_mode::save_picture(ctx, shot.path.clone(), shot.done.clone());
    }
}

/// The window icon (the same picture as the executable's icon).
pub fn icon_image() -> egui::IconData {
    eframe::icon_data::from_png_bytes(crate::art::ICON).unwrap_or_default()
}

/// The same picture, to draw in the window.
pub fn icon_texture(ctx: &egui::Context) -> Option<TextureHandle> {
    let img = image::load_from_memory(crate::art::ICON).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("icon", color, egui::TextureOptions::LINEAR))
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::c_void;
    use std::path::Path;
    use std::process::Command;
    use std::ptr::null;

    use eframe::egui::{epaint::ClippedShape, Event, Modifiers, PointerButton, RawInput, Shape as Drawn};

    use super::*;
    use crate::engine::game::PhaseState;
    use crate::engine::warmer::WarmerView;
    use crate::relay::Request;

    const LOOKS: [Look; 2] = [Look::Pair, Look::Solo];
    const USUAL: egui::Vec2 = vec2(1200.0, 800.0);

    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowStationW(
            name: *const u16,
            flags: u32,
            access: u32,
            security: *const c_void,
        ) -> *mut c_void;
        fn SetProcessWindowStation(station: *mut c_void) -> i32;
    }

    /// Moves this process away from the user's window station, to the one Windows has for
    /// programs without a screen. Each station has a clipboard, so the user's stays as it is.
    fn move_away(with_clipboard: bool) {
        const ALL_ACCESS: u32 = 0x37f;
        const CLIPBOARD: u32 = 0x4;
        let access = if with_clipboard { ALL_ACCESS } else { ALL_ACCESS & !CLIPBOARD };
        // SAFETY: null pointers only; the station lives until this process ends.
        let moved = unsafe {
            let station = CreateWindowStationW(null(), 0, access, null());
            !station.is_null() && SetProcessWindowStation(station) != 0
        };
        assert!(moved, "{}", std::io::Error::last_os_error());
    }

    /// The window without a screen: drawn on demand, with a mouse.
    struct Window {
        ctx: egui::Context,
        app: App,
        time: f64,
    }

    impl Window {
        fn open(view: &str, look: Look) -> Self {
            let ctx = egui::Context::default();
            let options = Options {
                simulate: true,
                shot_view: Some(view.into()),
                look: Some(look),
                ..Options::default()
            };
            let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), options);
            let mut w = Self { ctx, app, time: 0.0 };
            // (The water brings the interface in.)
            for _ in 0..12 {
                w.frame(Vec::new());
            }
            w
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.frame_of(events, USUAL, draw);
        }

        /// Draws only a part of it. Returns what was drawn.
        fn frame_of(
            &mut self,
            events: Vec<Event>,
            size: egui::Vec2,
            what: impl Fn(&mut App, &mut Ui),
        ) -> Vec<ClippedShape> {
            self.time += 0.1;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
                time: Some(self.time),
                events,
                ..RawInput::default()
            };
            let mut out = self.ctx.run_ui(input, |ui| what(&mut self.app, ui));
            // (No screen to send the textures to.)
            out.textures_delta.clear();
            out.shapes
        }

        fn click(&mut self, id: Id) {
            let button = self.ctx.read_response(id).expect("the button is on screen");
            let pos = button.rect.center();
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            self.frame(Vec::new());
        }
    }

    const ALONE: &str = "AE_BOOSTER_TEST_ALONE";

    /// Runs one of the ignored tests below in a process of its own, with its own folder for what
    /// the program keeps. `check` looks at that folder afterwards.
    fn alone(test: &str, check: impl Fn(&Path)) {
        let dir = std::env::temp_dir().join(format!("ae-booster-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("ui::tests::{test}"), "--ignored", "--nocapture"])
            .env(ALONE, "1")
            // (Whatever is installed on this computer.)
            .env("AE_BOOSTER_TEST", &dir)
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&child.stderr).into_owned();
        if child.status.success() {
            check(&dir.join("data"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(child.status.success(), "{told}");
    }

    /// From the click to the clipboard.
    #[test]
    fn setting_up_on_steam_copies_the_line_and_shows_the_steps() {
        alone("setting_up_alone", |dir| {
            assert!(dir.join("ae-booster.exe").is_file(), "the program that the line runs");
        });
    }

    #[test]
    #[ignore = "started by the test above"]
    fn setting_up_alone() {
        if std::env::var_os(ALONE).is_none() {
            return;
        }
        move_away(true);
        let clipboard = || arboard::Clipboard::new().unwrap().get_text().ok();
        // (The station may outlive this process: what a test leaves there, the next one finds.)
        let clear = || arboard::Clipboard::new().unwrap().clear().unwrap();

        let set_up = Id::unique(("accent", "connection-setup"));
        let copy = Id::unique(("step", 1usize));
        for look in LOOKS {
            clear();
            assert_eq!(clipboard(), None);
            let mut w = Window::open("setup", look);
            w.click(set_up);
            assert!(matches!(w.app.setup, Setup::Steps { copied: Some(_), opened: false }));
            let line = clipboard().expect("the line is in the clipboard");
            assert_eq!(line, play::launch_line());
            assert!(line.starts_with('"') && line.ends_with("ae-booster.exe\" --play %command%"), "{line}");

            // Something else was copied since: the step's button brings the line back.
            assert!(picker::copy("something else"));
            w.click(copy);
            assert_eq!(clipboard().as_ref(), Some(&line));

            // Back, and again with the clipboard out of reach: the step is still to do.
            w.click(Id::unique(("icon-button", "steps-back")));
            assert!(matches!(w.app.setup, Setup::Before));
            move_away(false);
            w.click(set_up);
            assert!(matches!(w.app.setup, Setup::Steps { copied: None, opened: false }));
            move_away(true);
            w.click(copy);
            assert!(matches!(w.app.setup, Setup::Steps { copied: Some(_), opened: false }));
            assert_eq!(clipboard().as_ref(), Some(&line));
            clear();

            // The game opens with the line: the steps make way for the numbers.
            let snap = Snapshot {
                connection: Some(Status::default()),
                ..Snapshot::default()
            };
            let place = Layout::new(look, Rect::from_min_size(pos2(0.0, 0.0), USUAL), 0.0, 0.0).connection();
            w.frame_of(Vec::new(), USUAL, |app, ui| connection_part(app, ui, &theme::PALETTE, &place, &snap));
            assert!(matches!(w.app.setup, Setup::Before));
        }
    }

    /// The smallest window, the usual one, and those of full HD and 1440p screens; and a tall one.
    const SIZES: [egui::Vec2; 5] = [vec2(1060.0, 720.0), USUAL, vec2(1920.0, 1032.0), vec2(2560.0, 1400.0), vec2(1060.0, 1300.0)];

    #[test]
    fn the_pieces_have_room_in_every_window() {
        for look in LOOKS {
            for (size, idle) in SIZES.into_iter().flat_map(|s| [(s, 0.0), (s, 1.0)]) {
                let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
                let lay = Layout::new(look, screen, 0.0, idle);
                let mut parts = vec![lay.connection().area, lay.cdn().area];
                if idle == 0.0 {
                    parts.push(lay.tiles().0);
                }
                for (i, a) in parts.iter().enumerate() {
                    assert!(screen.shrink(12.0).contains_rect(*a), "{look:?} {size:?} {idle}: {a:?}");
                    for b in &parts[i + 1..] {
                        assert!(!a.expand(8.0).intersects(*b), "{look:?} {size:?} {idle}: {a:?} {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn only_a_download_is_told() {
        let looked = |snap: Snapshot| Snapshot { log_path: Some("booster.log".into()), ..snap };
        let done = || looked(Snapshot { active: None, all_done: true, ..busy() });
        let idle = |game| looked(Snapshot { game, active: None, ..busy() });
        for (snap, watched, told, what) in [
            (Snapshot::default(), false, false, "nothing is known yet"),
            (done(), false, false, "it was all there already"),
            (looked(busy()), true, true, "downloading"),
            (done(), true, true, "just done"),
            (idle(GameState::Installed), false, true, "there is more to come"),
            (idle(GameState::Running), false, true, "the game didn't start it yet"),
            (looked(Snapshot::default()), false, true, "the game isn't found"),
        ] {
            assert_eq!(!nothing_to_tell(&snap, watched), told, "{what}");
        }
    }

    #[test]
    fn times_saved() {
        // (The decimal mark is the language's.)
        let mark = fmt::dec(0.5, 1).replace(['0', '5'], "");
        for (s, said) in [(0.0, "0.0 s"), (8.14, "8.1 s"), (99.9, "99.9 s"), (100.0, "2 min"), (3599.0, "60 min"), (9000.0, "2.5 h")] {
            assert_eq!(saved(s), said.replace('.', &mark));
        }
    }

    #[test]
    fn every_text_fits_where_it_goes() {
        alone("texts_alone", |_| {});
    }

    /// Downloading, with numbers as long as they get.
    fn busy() -> Snapshot {
        let phase = |n: u32| PhaseView {
            n,
            state: match n {
                0..13 => PhaseState::Done,
                13 => PhaseState::Active,
                _ => PhaseState::Waiting,
            },
            known: n <= 13,
            files: 88_888,
            files_done: 88_000,
            bytes: 8_888_888_888,
            bytes_done: 8_800_000_000,
            remote_files: 88_888,
            update: false,
        };
        Snapshot {
            game: GameState::Running,
            phases: (1..=16).map(phase).collect(),
            active: Some(13),
            files_rate: 888.8,
            eta_secs: Some(80_000.0),
            boost: BoostState::Warming,
            warmer: WarmerView {
                ok: 888_888,
                errors: 8_888,
                rate: 888.0,
                ttfb_ms: Some(8_888.0),
                ..WarmerView::default()
            },
            connection: Some(Status {
                requests: 88_888,
                ready: 88_000,
                saved_ms: 8_888_800.0,
                trip_ms: Some(8_888.0),
                lost: 1.0,
                last: vec![Request { ms: 28_880.0, ready: true, ..Request::default() }; 60],
            }),
            ..Snapshot::default()
        }
    }

    /// The texts in there: what each says, where it is, and whether it was cut.
    fn texts(drawn: &[ClippedShape]) -> Vec<(String, Rect, bool)> {
        fn collect(shape: &Drawn, out: &mut Vec<(String, Rect, bool)>) {
            match shape {
                Drawn::Vec(all) => all.iter().for_each(|s| collect(s, out)),
                Drawn::Text(t) => {
                    out.push((t.galley.text().to_owned(), t.visual_bounding_rect(), t.galley.elided));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        drawn.iter().for_each(|s| collect(&s.shape, &mut out));
        out
    }

    #[test]
    #[ignore = "started by the test above"]
    fn texts_alone() {
        if std::env::var_os(ALONE).is_none() {
            return;
        }
        let p = &theme::PALETTE;
        let mut wrong = Vec::new();
        for look in LOOKS {
            let mut w = Window::open("", look);
            let all = [Language::Pt, Language::En].into_iter().flat_map(|l| SIZES.map(|s| (l, s)));
            for (language, size, idle) in all.flat_map(|(l, s)| [(l, s, 0.0), (l, s, 1.0)]) {
                i18n::set_language(language);
                let lay = Layout::new(look, Rect::from_min_size(pos2(0.0, 0.0), size), 0.0, idle);
                // (Beside Dewey AS the steps go on almost to the next line.)
                let below = if look == Look::Pair { 6.0 } else { 17.0 * size.y / 800.0 };
                let mut seen = |what: &str, area: Rect, drawn: Vec<ClippedShape>| {
                    let drawn = texts(&drawn);
                    assert!(!drawn.is_empty(), "{what}");
                    for (text, r, cut) in drawn {
                        let mut out = cut || r.bottom() > area.bottom() + below;
                        // (And off the drawing: the columns lean.)
                        if let Layout::Pair(l) = &lay {
                            if r.bottom() < l.stage.deep {
                                let [left, right] = [r.bottom(), r.top()].map(|y| l.stage.borders(y));
                                out |= r.right() + 3.0 > left[0] && r.left() - 3.0 < right[1];
                            }
                        }
                        if out {
                            wrong.push(format!("{look:?} {language:?} {size:?} {idle} {what}: {text:?} at {r:?}"));
                        }
                    }
                };

                let states = [
                    BoostState::Off,
                    BoostState::Standby,
                    BoostState::Searching,
                    BoostState::Checking,
                    BoostState::Warming,
                    BoostState::AlreadyWarm,
                    BoostState::CaughtUp,
                    BoostState::Stopped(StopReason::Forbidden),
                    BoostState::Stopped(StopReason::TooManyRequests),
                    BoostState::Stopped(StopReason::Errors),
                    BoostState::Done,
                ];
                for boost in states {
                    let snap = Snapshot { boost, ..busy() };
                    let drawn = w.frame_of(Vec::new(), size, |app, ui| cdn_part(app, ui, p, &lay.cdn(), &snap));
                    seen(&format!("{boost:?}"), lay.cdn().area, drawn);
                }

                // The connection: its numbers, then every message and the steps, in its place.
                let steps = |copied| Setup::Steps { copied, opened: false };
                let cases = [
                    (true, true, true, Setup::Never),
                    (false, true, true, Setup::Never),
                    (false, true, false, Setup::Never),
                    (false, false, false, Setup::Never),
                    (false, false, false, Setup::Before),
                    (false, false, true, Setup::Failed("Acesso negado. (os error 5)".into())),
                    (false, false, true, steps(Some(0.0))),
                    (false, false, false, steps(None)),
                ];
                for (active, known, open, setup) in cases {
                    let steps = matches!(setup, Setup::Steps { .. });
                    let mut snap = busy();
                    if !active {
                        snap.connection = None;
                    }
                    if !open {
                        snap.game = GameState::Installed;
                    }
                    w.app.settings.connection_seen = known;
                    w.app.setup = setup;
                    let place = lay.connection();
                    for old_line in [false, true] {
                        w.app.old_line = Some(old_line);
                        let drawn = w.frame_of(Vec::new(), size, |app, ui| connection_part(app, ui, p, &place, &snap));
                        seen(&format!("connection {active} {known} {open} {steps} {old_line}"), place.area, drawn);
                    }
                }

                // The download, until it's over.
                if idle == 1.0 {
                    continue;
                }
                let mut reading = busy();
                reading.phases[12].known = false;
                let idle = |game| Snapshot { game, active: None, ..busy() };
                let downloads = [
                    busy(),
                    reading,
                    Snapshot { all_done: true, ..busy() },
                    idle(GameState::NotFound),
                    idle(GameState::Installed),
                    idle(GameState::Running),
                ];
                for (i, snap) in downloads.iter().enumerate() {
                    let drawn = w.frame_of(Vec::new(), size, |app, ui| download_part(app, ui, p, &lay, snap, 0.0));
                    seen(&format!("download {i}"), lay.tiles().0, drawn);
                }
            }
        }
        assert!(wrong.is_empty(), "{} texts don't fit:\n{}", wrong.len(), wrong.join("\n"));
    }
}
