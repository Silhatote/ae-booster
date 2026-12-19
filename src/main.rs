//! AE Booster — speeds up Another Eden's first download on Steam by warming the game's CDN with
//! exactly the files the game is about to download, and shows the download's real progress. While
//! playing, it keeps connections to the game's server ready and mutes the game in the background.
//!
//! The same executable is its own installer and uninstaller (see [`install`]).
//!
//! © 2026 Oz Vessalius (@Silhatote). MIT license. Unofficial: not affiliated with WFS.

// No console window in the release executable.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod engine;
mod fmt;
mod install;
mod installer;
mod picker;
mod play;
mod relay;
mod scene;
mod settings;
mod sim;
mod single_instance;
mod test_mode;
mod theme;
mod ui;
mod updater;
mod widgets;

#[cfg(test)]
mod tests;

/// The pictures embedded at build time (empty when missing).
mod art {
    include!(concat!(env!("OUT_DIR"), "/art.rs"));
}

use std::path::PathBuf;

use eframe::egui;

use crate::i18n::Language;
use crate::install::{Mode, APP_NAME};
use crate::installer::Kind;
use crate::settings::Look;
use crate::ui::Options;

/// `2MB`, `512KB`, `1.5 MB`, `2097152` (bytes), `0` (no limit).
fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim().to_ascii_lowercase().replace(' ', "");
    let (number, unit) = match t.find(|c: char| c.is_ascii_alphabetic()) {
        Some(i) => t.split_at(i),
        None => (t.as_str(), ""),
    };
    let n: f64 = number.replace(',', ".").parse().ok()?;
    let mult = match unit {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1_048_576.0,
        "g" | "gb" | "gib" => 1_073_741_824.0,
        _ => return None,
    };
    (n >= 0.0).then(|| (n * mult) as u64)
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut o = Options {
        shot_after: 3.0,
        ..Options::default()
    };
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        // `--flag=value` or `--flag value`.
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "--game-dir" => o.game_dir = Some(PathBuf::from(value(&flag)?)),
            "--concurrency" => {
                let v = value(&flag)?;
                let n: usize = v.parse().map_err(|_| format!("bad --concurrency: {v}"))?;
                o.concurrency = Some(n.clamp(1, 64));
            }
            "--max-size" => {
                let v = value(&flag)?;
                o.max_size = Some(parse_size(&v).ok_or_else(|| format!("bad --max-size: {v}"))?);
            }
            "--dry-run" => o.dry_run = true,
            "--no-pin" => o.no_pin = true,
            "--http1" => o.http1 = true,
            "--log" => o.log = Some(PathBuf::from(value(&flag)?)),
            "--simulate" | "--demo" => o.simulate = true,
            "--replace" => o.replace = true,
            "--lang" => o.language = Some(Language::parse(&value(&flag)?)),
            "--look" => {
                let v = value(&flag)?;
                o.look = Some(Look::parse(&v).ok_or_else(|| format!("bad --look: {v}"))?);
            }
            "--screenshot" => o.screenshot = Some(PathBuf::from(value(&flag)?)),
            "--shot-after" => {
                let v = value(&flag)?;
                o.shot_after = v.parse().map_err(|_| format!("bad --shot-after: {v}"))?;
            }
            "--shot-view" => o.shot_view = Some(value(&flag)?),
            "--window" => {
                let v = value(&flag)?;
                let size = v.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?]));
                o.window = Some(size.ok_or_else(|| format!("bad --window: {v}"))?);
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }
    Ok(o)
}

fn main() -> eframe::Result {
    // Steam opening the game through the connection booster: no window.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--play") {
        std::process::exit(play::play(&args.collect::<Vec<_>>()));
    }
    match install::mode() {
        Mode::Booster => booster(),
        Mode::Install { quiet: true } => std::process::exit(install::quiet_install()),
        Mode::Install { quiet: false } => installer::run(Kind::Install),
        Mode::Uninstall { .. } if install::relaunch_from_temp() => Ok(()),
        Mode::Uninstall { quiet: true } => std::process::exit(install::quiet_uninstall()),
        Mode::Uninstall { quiet: false } => {
            let result = installer::run(Kind::Uninstall);
            install::finish_temp_copy();
            result
        }
        Mode::Job(job, dir) => std::process::exit(install::do_job(job, &dir)),
        Mode::ApplyUpdate => {
            install::apply_update();
            Ok(())
        }
    }
}

/// The booster's own window.
fn booster() -> eframe::Result {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            // (The release build has no console.)
            eprintln!("{e}");
            Options {
                shot_after: 3.0,
                ..Options::default()
            }
        }
    };
    // One window at a time, except for the demo and the pictures for the docs.
    let shooting = options.screenshot.is_some();
    let mut instance = None;
    if !options.simulate && !shooting {
        instance = single_instance::take(options.replace);
        if instance.is_none() {
            return Ok(());
        }
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id("ae-booster")
        .with_inner_size(options.window.unwrap_or([1200.0, 800.0]))
        .with_min_inner_size([1060.0, 720.0])
        .with_decorations(false)
        .with_icon(ui::icon_image());
    let hidden = shooting || test_mode::folder().is_some();
    if hidden {
        viewport = test_mode::out_of_the_way(viewport);
    }
    let native = eframe::NativeOptions {
        viewport,
        centered: !hidden,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        native,
        Box::new(|cc| {
            if let Some(instance) = instance {
                instance.answer(single_instance::window_handle(cc), cc.egui_ctx.clone());
            }
            Ok(Box::new(ui::App::new(cc, options)))
        }),
    )
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Options, String> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("2MB"), Some(2 << 20));
        assert_eq!(parse_size("512 KB"), Some(512 << 10));
        assert_eq!(parse_size("1.5mb"), Some(1_572_864));
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("lots"), None);
    }

    #[test]
    fn flags() {
        let o = args(&["--game-dir", r"D:\Games\ANOTHER EDEN", "--concurrency=48", "--max-size", "4MB", "--dry-run", "--no-pin"]).unwrap();
        assert_eq!(o.game_dir, Some(PathBuf::from(r"D:\Games\ANOTHER EDEN")));
        assert_eq!(o.concurrency, Some(48));
        assert_eq!(o.max_size, Some(4 << 20));
        assert!(o.dry_run && o.no_pin);
        assert_eq!(args(&["--concurrency", "500"]).unwrap().concurrency, Some(64));
        let o = args(&["--look", "Solo", "--window=1920x1032"]).unwrap();
        assert_eq!((o.look, o.window), (Some(Look::Solo), Some([1920.0, 1032.0])));
        assert!(args(&["--look", "other"]).is_err() && args(&["--window", "big"]).is_err());
        assert!(args(&["--bogus"]).is_err());
        assert!(args(&["--log"]).is_err());
    }
}
