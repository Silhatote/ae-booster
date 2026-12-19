//! English, and Portuguese for who chooses it in the settings or in the installer.
//!
//! Each text lives right where it is used, in both languages: `tr!("Aplicar", "Apply")`,
//! and with variables `trf!("{n} arquivos", "{n} files")`.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

static ENGLISH: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    /// (The first versions had "Auto" until something was chosen. It followed Windows.)
    #[default]
    #[serde(alias = "Auto")]
    En,
    Pt,
}

impl Language {
    /// As given on the command line. Anything else is English.
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "pt" | "pt-br" => Language::Pt,
            _ => Language::En,
        }
    }
}

/// Is the text in English right now?
pub fn is_english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Applies the language chosen in the settings.
pub fn set_language(language: Language) {
    ENGLISH.store(language == Language::En, Ordering::Relaxed);
}

/// A text in both languages: `tr!("Aplicar", "Apply")`.
macro_rules! tr {
    ($pt:expr, $en:expr $(,)?) => {
        (if $crate::i18n::is_english() { $en } else { $pt })
    };
}

/// A text with variables in both languages, like `format!`.
macro_rules! trf {
    ($pt:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        (if $crate::i18n::is_english() {
            format!($en $(, $arg)*)
        } else {
            format!($pt $(, $arg)*)
        })
    };
}
