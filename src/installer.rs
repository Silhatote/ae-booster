//! The installer's and the uninstaller's window: the booster's scenery and, in a column on its left,
//! the choices, then the progress, then how it ended. The work itself is in [`install`], on a
//! thread; this only shows it. Where it goes isn't a choice: it is always the game's folder.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use eframe::egui::{
    self, pos2, vec2, Align, CursorIcon, Id, Key, Pos2, RawInput, Rect, Sense, Stroke,
    TextureHandle, Ui, Vec2, ViewportCommand,
};

use crate::engine::game;
use crate::i18n::{self, Language};
use crate::install::{self, Step, APP_NAME};
use crate::play::Leftover;
use crate::scene::{pair, solo, Scene, Stage};
use crate::settings::{Look, Settings};
use crate::test_mode::{self, Script};
use crate::theme::{self, ic, Palette};
use crate::updater::VERSION;
use crate::{fmt, picker, single_instance, ui, widgets as w};

const SIZE: Vec2 = vec2(960.0, 580.0);
/// The column's borders, and where the scenery starts.
const LEFT: f32 = 32.0;
const RIGHT: f32 = 404.0;
const EDGE: f32 = 440.0;
const TOP: f32 = 104.0;
/// A step stays on screen for this long at least: most of them take no time at all.
const STEP_SHOWN: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Install,
    Uninstall,
}

/// Opens the window and waits for it to close.
pub fn run(kind: Kind) -> eframe::Result {
    i18n::set_language(Settings::load().language);
    let title = match kind {
        Kind::Install => trf!("Instalar o {}", "Install {}", APP_NAME),
        Kind::Uninstall => trf!("Desinstalar o {}", "Uninstall {}", APP_NAME),
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(&title)
        .with_app_id("ae-booster-setup")
        .with_inner_size(SIZE)
        .with_resizable(false)
        .with_maximize_button(false)
        .with_decorations(false)
        .with_icon(ui::icon_image());
    let testing = test_mode::folder().is_some();
    if testing {
        viewport = test_mode::out_of_the_way(viewport);
    }
    let native = eframe::NativeOptions {
        viewport,
        centered: !testing,
        ..Default::default()
    };
    eframe::run_native(
        &title,
        native,
        Box::new(move |cc| Ok(Box::new(Installer::new(cc, kind)))),
    )
}

enum Phase {
    Ready,
    Working(Step),
    Done,
    Failed(String),
}

enum Event {
    Step(Step),
    End(Result<Leftover, String>),
}

/// What is known about the folder that it goes into.
struct Folder {
    dir: PathBuf,
    needs_admin: bool,
    free: Option<u64>,
}

impl Folder {
    /// `None`: the game wasn't found.
    fn look() -> Option<Self> {
        let dir = install::program_dir()?;
        Some(Self {
            needs_admin: install::needs_admin(&dir),
            free: install::free_space(&dir),
            dir,
        })
    }

    fn no_room(&self) -> bool {
        self.free.is_some_and(|free| free < install::needed_space())
    }
}

struct Installer {
    kind: Kind,
    phase: Phase,
    work: Option<Receiver<Event>>,
    folder: Option<Folder>,
    /// The version that is installed.
    installed: Option<String>,
    desktop: bool,
    delete_settings: bool,
    /// Chosen in this window: the booster opens in it.
    language: Option<Language>,
    /// The folders to uninstall from, and what stayed there.
    dirs: Vec<PathBuf>,
    leftover: Leftover,
    /// When to look again at what is in the way.
    next_look: f64,
    window: Option<isize>,
    look: Look,
    scene: Scene,
    icon: Option<TextureHandle>,
    styled: bool,
    clock: f64,
    last_time: f64,
    script: Option<Script>,
}

impl Installer {
    fn new(cc: &eframe::CreationContext<'_>, kind: Kind) -> Self {
        theme::fonts(&cc.egui_ctx);
        let script = match kind {
            Kind::Install => "installer",
            Kind::Uninstall => "uninstaller",
        };
        let mut app = Self {
            kind,
            phase: Phase::Ready,
            work: None,
            folder: None,
            installed: None,
            desktop: install::on_desktop(),
            delete_settings: false,
            language: None,
            dirs: install::program_dirs(),
            leftover: Leftover::Nothing,
            next_look: 0.0,
            window: single_instance::window_handle(cc),
            look: Settings::load().look,
            scene: Scene::default(),
            icon: ui::icon_texture(&cc.egui_ctx),
            styled: false,
            clock: 0.0,
            last_time: 0.0,
            script: Script::load(script),
        };
        app.look();
        app
    }

    /// What is installed, and what the game's folder allows.
    fn look(&mut self) {
        if self.kind == Kind::Install {
            self.installed = install::installed_version();
            self.folder = Folder::look();
        }
    }

    fn working(&self) -> bool {
        matches!(self.phase, Phase::Working(_))
    }

    /// It can't be installed now: the column tells why.
    fn blocked(&self) -> bool {
        self.kind == Kind::Install && self.folder.as_ref().is_none_or(Folder::no_room)
    }

    fn start(&mut self, ctx: &egui::Context) {
        let (tell, work) = channel();
        self.work = Some(work);
        self.phase = Phase::Working(Step::Closing);
        let (kind, window) = (self.kind, self.window);
        let (desktop, dirs, delete_settings) = (self.desktop, self.dirs.clone(), self.delete_settings);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("setup".into()).spawn(move || {
            let step = |s| {
                let _ = tell.send(Event::Step(s));
                ctx.request_repaint();
                std::thread::sleep(STEP_SHOWN);
            };
            let end = match kind {
                Kind::Install => install::install(Some(desktop), window, step).map(|_| Leftover::Nothing),
                Kind::Uninstall => install::uninstall(&dirs, delete_settings, window, step),
            };
            let _ = tell.send(Event::End(end));
            ctx.request_repaint();
        });
    }

    /// What the thread has to tell, and what changed outside.
    fn listen(&mut self, ctx: &egui::Context, now: f64) {
        while let Some(event) = self.work.as_ref().and_then(|w| w.try_recv().ok()) {
            match event {
                Event::Step(s) => self.phase = Phase::Working(s),
                Event::End(Ok(leftover)) => {
                    self.phase = Phase::Done;
                    self.leftover = leftover;
                    self.next_look = now + 1.0;
                    if let (Kind::Install, Some(language)) = (self.kind, self.language) {
                        Settings { language, ..Settings::load() }.save();
                    }
                }
                Event::End(Err(e)) => self.phase = Phase::Failed(e),
            }
        }
        // The game was installed or opened meanwhile, or there is room now.
        if matches!(self.phase, Phase::Ready) && self.blocked() && now >= self.next_look {
            self.look();
            self.next_look = now + 1.0;
        }
        // The line was cleared on Steam, or the game closed: the rest can go too.
        if self.leftover != Leftover::Nothing && now >= self.next_look {
            self.leftover = install::needed(&self.dirs);
            self.next_look = now + 1.0;
            if self.leftover == Leftover::Nothing {
                self.start(ctx);
            }
        }
    }

    /// The main button.
    fn press(&mut self, ctx: &egui::Context) {
        match (&self.phase, self.kind) {
            (Phase::Working(_), _) => {}
            (Phase::Ready, _) if self.blocked() => {}
            (Phase::Ready | Phase::Failed(_), _) => self.start(ctx),
            (Phase::Done, Kind::Uninstall) => ctx.send_viewport_cmd(ViewportCommand::Close),
            (Phase::Done, Kind::Install) => match install::open_installed() {
                Ok(()) => ctx.send_viewport_cmd(ViewportCommand::Close),
                Err(e) => self.phase = Phase::Failed(e.to_string()),
            },
        }
    }
}

impl eframe::App for Installer {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut RawInput) {
        if let Some(script) = &mut self.script {
            script.play(ctx, input);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        draw(self, ui);
    }
}

fn draw(app: &mut Installer, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let screen = ui.max_rect();
    let p = theme::PALETTE;
    if !app.styled {
        p.apply(&ctx);
        app.styled = true;
    }
    let (now, focused, closing) = ui.input(|i| (i.time, i.focused, i.viewport().close_requested()));
    // The scenery rests while the window is in the background.
    let live = focused || app.working() || test_mode::folder().is_some();
    if live {
        app.clock += (now - app.last_time).clamp(0.0, 0.1);
    }
    app.last_time = now;
    app.listen(&ctx, now);
    if closing && app.working() {
        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
    }

    let painter = ui.painter().clone();
    let stage = match app.look {
        // (The main button is in the deep water.)
        Look::Pair => Stage::Pair(pair::Stage::new(screen, [EDGE, 0.0], [46.0, 492.0], 0.0)),
        Look::Solo => Stage::Solo(solo::Stage::new(screen, EDGE, 0.0)),
    };
    app.scene.paint(&ctx, &painter, &stage, &p, app.clock as f32, true);
    // The window moves by any part of it that isn't a button.
    if ui.interact(screen, Id::unique("drag"), Sense::click_and_drag()).drag_started() {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
    title_bar(app, ui, &p, screen);
    column(app, ui, &p, screen);

    let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if enter {
        app.press(&ctx);
    } else if escape && !app.working() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
    ctx.request_repaint_after(Duration::from_millis(if live { 33 } else { 250 }));
}

fn title_bar(app: &mut Installer, ui: &mut Ui, p: &Palette, screen: Rect) {
    let cy = screen.top() + 37.0;
    ui::name_plate(ui, p, app.icon.as_ref(), screen.left() + 18.0, cy, ui::NAME);
    let mut right = ui::window_buttons(ui, p, screen.right(), cy, !app.working()) - 14.0;

    // The language: the window's own, and the booster's when it opens. (From right to left.)
    for (name, language, chosen) in [
        ("PT", Language::Pt, !i18n::is_english()),
        ("EN", Language::En, i18n::is_english()),
    ] {
        let r = Rect::from_center_size(pos2(right - 21.0, cy), vec2(42.0, 26.0));
        let resp = ui
            .interact(r, Id::unique(("language", name)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let color = match (chosen, resp.hovered()) {
            (true, _) => p.title,
            (false, true) => p.text,
            (false, false) => p.dim,
        };
        if chosen {
            w::plate(ui.painter(), r, 4.0, p.selected, Stroke::new(1.0, p.accent.gamma_multiply(0.5)));
        }
        w::text(ui.painter(), r.center(), name, theme::semi(13.5), color, r.width(), Align::Center);
        if resp.clicked() {
            i18n::set_language(language);
            app.language = Some(language);
        }
        right = r.left() + 2.0;
    }
}

/// The choices, then the progress, then how it ended.
fn column(app: &mut Installer, ui: &mut Ui, p: &Palette, screen: Rect) {
    let inner = Rect::from_min_max(
        screen.min + vec2(LEFT, TOP),
        pos2(screen.left() + RIGHT, screen.bottom() - 36.0),
    );
    match (&app.phase, app.kind) {
        (Phase::Ready, Kind::Install) => install_choices(app, ui, p, inner),
        (Phase::Ready, Kind::Uninstall) => uninstall_choices(app, ui, p, inner),
        (Phase::Working(s), kind) => progress(app, ui, p, inner, kind, *s),
        (Phase::Done, _) => done(app, ui, p, inner),
        (Phase::Failed(e), _) => {
            let (e, title) = (e.clone(), tr!("Não deu certo", "That didn't work"));
            ending(app, ui, p, inner, title, &e, tr!("Tentar de novo", "Try again"));
        }
    }
}

/// The main button, across the column's bottom.
fn main_button(app: &mut Installer, ui: &mut Ui, p: &Palette, inner: Rect, label: &str) {
    let r = inner.with_min_y(inner.bottom() - 44.0);
    let enabled = !matches!(app.phase, Phase::Ready) || !app.blocked();
    ui.add_enabled_ui(enabled, |ui| {
        if w::accent_button(ui, p, r, label, "main").clicked() {
            let ctx = ui.ctx().clone();
            app.press(&ctx);
        }
    });
}

/// A switch with its name beside it.
fn switch(ui: &mut Ui, p: &Palette, at: Pos2, label: &str, on: &mut bool) {
    let x = w::SWITCH.x + 12.0;
    let width = w::text_width(ui.painter(), label, theme::body(15.0)) + x;
    let r = Rect::from_min_size(at - vec2(0.0, 14.0), vec2(width, 28.0));
    let resp = ui
        .interact(r, Id::unique("switch"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    w::toggle_switch(ui, p, at + vec2(w::SWITCH.x / 2.0, 0.0), *on, Id::unique("switch-anim"));
    w::label_at(ui.painter(), at.x + x, at.y, label, theme::body(15.0), p.text);
}

/// What this is about, in big letters, and a few words under it. Returns where they end.
fn heading(ui: &Ui, p: &Palette, inner: Rect, title: &str, about: &str) -> f32 {
    let r = w::headline(ui.painter(), inner.min, title, 46.0, p.title, inner.width());
    let at = pos2(inner.left(), r.bottom() + 8.0);
    w::paragraph(ui.painter(), at, about, theme::body(15.0), p.muted, inner.width(), Align::Min).bottom()
}

fn install_choices(app: &mut Installer, ui: &mut Ui, p: &Palette, inner: Rect) {
    let painter = ui.painter().clone();
    let this = || trf!("Versão {}", "Version {}", VERSION);
    let (title, about) = match &app.installed {
        None => (tr!("Instalar", "Install"), this()),
        Some(version) if version == VERSION => (tr!("Reinstalar", "Reinstall"), this()),
        Some(version) => (
            tr!("Trocar", "Replace"),
            trf!("A versão {} pela {}", "Version {} with {}", version, VERSION),
        ),
    };
    heading(ui, p, inner, title, &about);

    // Where.
    let line = inner.top() + 112.0;
    w::divide(&painter, p, inner.x_range(), line);
    let at = pos2(inner.left() + 26.0, line + 27.0);
    let width = inner.right() - at.x;
    w::icon_at(&painter, pos2(inner.left() + 8.0, at.y), ic::FOLDER, 16.0, p.muted);
    let mut note = at + vec2(0.0, 14.0);
    let (name, about, color) = match &app.folder {
        None => (
            tr!("Another Eden não encontrado", "Another Eden not found").into(),
            tr!(
                "Instale pela Steam. Se já está no PC, abra o jogo.",
                "Install it on Steam or, if it is on this PC already, open it."
            )
            .into(),
            p.amber,
        ),
        Some(folder) => {
            let needed = fmt::bytes(install::needed_space());
            let (about, color) = if folder.no_room() {
                (trf!("Precisa de {} livres.", "It needs {} free.", needed), p.amber)
            } else if folder.needs_admin {
                w::icon_at(&painter, note + vec2(7.0, 5.0), ic::SHIELD, 14.0, p.amber);
                note.x += 22.0;
                let text = tr!(
                    "O Windows vai pedir a permissão de administrador.",
                    "Windows will ask for administrator permission."
                );
                (text.into(), p.muted)
            } else {
                let free = folder.free.map(|f| trf!(" · {} livres", " · {} free", fmt::bytes(f)));
                (needed + &free.unwrap_or_default(), p.dim)
            };
            let fits = |s: &str| w::text_width(&painter, s, theme::body(15.0)) <= width;
            (short(&folder.dir, fits), about, color)
        }
    };
    let shown = w::text(&painter, at, &name, theme::body(15.0), p.text, width, Align::Min);
    w::paragraph(&painter, note, &about, theme::body(13.5), color, inner.right() - note.x, Align::Min);
    if let Some(folder) = &app.folder {
        let whole = folder.dir.display().to_string();
        ui.interact(shown, Id::unique("folder"), Sense::hover()).on_hover_text(whole);
    }

    let label = tr!("Atalho na área de trabalho", "Desktop shortcut");
    switch(ui, p, pos2(inner.left(), line + 98.0), label, &mut app.desktop);
    main_button(app, ui, p, inner, title);
}

/// The folder on one line. What doesn't fit leaves the middle: the drive at one end, and the game's
/// folder and the booster's at the other, are what tell where it is.
fn short(dir: &Path, fits: impl Fn(&str) -> bool) -> String {
    let whole = dir.display().to_string();
    let folders: Vec<&str> = whole.split('\\').collect();
    let (start, end) = folders.split_at(folders.len().saturating_sub(2));
    if start.is_empty() || fits(&whole) {
        return whole;
    }
    let end = end.join("\\");
    (1..start.len())
        .rev()
        .map(|n| format!(r"{}\…\{end}", start[..n].join("\\")))
        .find(|s| fits(s))
        .unwrap_or_else(|| format!(r"…\{end}"))
}

fn uninstall_choices(app: &mut Installer, ui: &mut Ui, p: &Palette, inner: Rect) {
    let title = tr!("Desinstalar", "Uninstall");
    let about = tr!(
        "O programa, os atalhos e o item em Aplicativos instalados saem do PC.",
        "The program, its shortcuts and its entry in Installed apps go."
    );
    let end = heading(ui, p, inner, title, about);
    let label = tr!("Apagar também as configurações e o registro", "Delete the settings and the log too");
    switch(ui, p, pos2(inner.left(), end + 30.0), label, &mut app.delete_settings);
    main_button(app, ui, p, inner, title);
}

fn progress(app: &Installer, ui: &Ui, p: &Palette, inner: Rect, kind: Kind, step: Step) {
    let install = kind == Kind::Install;
    let label = match step {
        Step::Closing => tr!("Fechando o booster", "Closing the booster"),
        Step::Files if install => tr!("Copiando o programa", "Copying the program"),
        Step::Files => tr!("Apagando o programa", "Deleting the program"),
        Step::Shortcuts if install => tr!("Criando os atalhos", "Creating the shortcuts"),
        Step::Shortcuts => tr!("Apagando os atalhos", "Deleting the shortcuts"),
        Step::Registry if install => tr!("Registrando no Windows", "Registering with Windows"),
        Step::Registry => tr!("Saindo dos Aplicativos instalados", "Leaving Installed apps"),
        Step::User => tr!("Terminando", "Finishing"),
    };
    let painter = ui.painter();
    let t = app.clock as f32;
    let done = ui.ctx().animate_value_with_time(Id::unique("progress"), step.progress(), 0.25);
    let number = Rect::from_min_size(inner.min + vec2(0.0, 8.0), vec2(inner.width(), 109.0));
    let percent = format!("{}%", (done * 100.0).round() as u32);
    w::water_number(painter, number, &percent, if done >= 1.0 { 1.1 } else { 0.14 + 0.82 * done }, t);
    let at = pos2(inner.left(), number.bottom() + 36.0);
    w::text(painter, at, label, theme::body(17.0), p.text, inner.width(), Align::Min);
    let bar = Rect::from_min_size(at + vec2(0.0, 19.0), vec2(inner.width(), 16.0));
    w::channel(painter, p, &app.scene, bar, done, Some(t));
}

fn done(app: &mut Installer, ui: &mut Ui, p: &Palette, inner: Rect) {
    let (title, about, button) = if app.kind == Kind::Install {
        let about = if app.desktop {
            tr!("Está no menu Iniciar e na área de trabalho.", "It's in the Start menu and on the desktop.")
        } else {
            tr!("Está no menu Iniciar.", "It's in the Start menu.")
        };
        (tr!("Instalado", "Installed"), about, tr!("Abrir", "Open"))
    } else {
        let about = match app.leftover {
            Leftover::Nothing if app.delete_settings => tr!(
                "As configurações e o registro também saíram.",
                "The settings and the log are gone too."
            ),
            Leftover::Nothing => tr!("As configurações ficaram guardadas.", "The settings were kept."),
            Leftover::Line => tr!(
                "A Steam ainda abre o jogo pelo booster, agora sem os boosts. Para ele sair também, apague a linha das Opções de inicialização.",
                "Steam still opens the game through the booster, without the boosts now. For it to go too, clear the line in Launch Options."
            ),
            Leftover::Game => tr!(
                "O jogo está aberto pelo booster, que sai quando ele fechar.",
                "The game is open through the booster, which goes when it closes."
            ),
        };
        (tr!("Desinstalado", "Uninstalled"), about, tr!("Fechar", "Close"))
    };
    ending(app, ui, p, inner, title, about, button);
}

/// How it ended, with the button for what comes next.
fn ending(app: &mut Installer, ui: &mut Ui, p: &Palette, inner: Rect, title: &str, about: &str, button: &str) {
    let end = heading(ui, p, inner, title, about);
    if matches!(app.phase, Phase::Done) && app.leftover == Leftover::Line {
        let label = tr!("Abrir na Steam", "Open on Steam");
        let size = vec2(w::soft_width(ui.painter(), label), 34.0);
        let r = Rect::from_min_size(pos2(inner.left(), end + 18.0), size);
        if w::soft_button(ui, p, r, ic::GAME, label, "steam").clicked() {
            picker::open_steam(game::STEAM_PROPERTIES);
        }
    }
    main_button(app, ui, p, inner, button);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_folder_loses_its_middle() {
        let dir = Path::new(r"E:\SteamLibrary\steamapps\common\ANOTHER EDEN\AE Booster");
        let within = |max: usize| short(dir, |s| s.chars().count() <= max);
        assert_eq!(within(80), dir.display().to_string());
        assert_eq!(within(53), r"E:\SteamLibrary\steamapps\…\ANOTHER EDEN\AE Booster");
        assert_eq!(within(46), r"E:\SteamLibrary\…\ANOTHER EDEN\AE Booster");
        assert_eq!(within(31), r"E:\…\ANOTHER EDEN\AE Booster");
        // (The line itself cuts what is longer than that.)
        assert_eq!(within(10), r"…\ANOTHER EDEN\AE Booster");
        assert_eq!(short(Path::new(r"E:\x"), |_| false), r"E:\x");
    }
}
