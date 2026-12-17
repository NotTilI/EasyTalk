//! Translations (German / English).
//!
//! Texts are written directly in the code as a pair: `tr!("Freunde", "Friends")` or with
//! placeholders `trf!("Hallo {name}", "Hello {name}")`. The active language is
//! global so that system messages from the logic are translated as well.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn label(self) -> &'static str {
        match self {
            Lang::De => "Deutsch",
            Lang::En => "English",
        }
    }
}

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set(lang: Lang) {
    ENGLISH.store(lang == Lang::En, Ordering::Relaxed);
}

pub fn current() -> Lang {
    if is_en() {
        Lang::En
    } else {
        Lang::De
    }
}

pub fn is_en() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Language of the operating system: German if the system is German, otherwise English.
pub fn system() -> Lang {
    #[cfg(windows)]
    {
        // primary language ID 0x07 = German
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        if id & 0x3ff == 0x07 {
            Lang::De
        } else {
            Lang::En
        }
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            if let Ok(v) = std::env::var(var) {
                if !v.is_empty() {
                    return if v.to_ascii_lowercase().starts_with("de") { Lang::De } else { Lang::En };
                }
            }
        }
        Lang::En
    }
}

/// Fixed text in both languages.
#[macro_export]
macro_rules! tr {
    ($de:expr, $en:expr $(,)?) => {
        if $crate::i18n::is_en() {
            $en
        } else {
            $de
        }
    };
}

/// Formatted text in both languages (like `format!`).
#[macro_export]
macro_rules! trf {
    ($de:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::is_en() {
            format!($en $(, $arg)*)
        } else {
            format!($de $(, $arg)*)
        }
    };
}
