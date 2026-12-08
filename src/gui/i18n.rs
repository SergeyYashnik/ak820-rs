//! English/Italian/Russian strings for the GUI.
//!
//! Call sites pass the English and the Italian text to `t()`; Russian is looked up by the
//! English text in `ru.rs` and falls back to English when a string is missing there.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    It,
    Ru,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::En, Lang::It, Lang::Ru];

    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::It => "Italiano",
            Lang::Ru => "Русский",
        }
    }

    fn parse(s: &str) -> Option<Lang> {
        let s = s.trim().to_ascii_lowercase();
        if s.starts_with("it") {
            Some(Lang::It)
        } else if s.starts_with("ru") {
            Some(Lang::Ru)
        } else if s.starts_with("en") {
            Some(Lang::En)
        } else {
            None
        }
    }

    fn code(self) -> u8 {
        match self {
            Lang::En => 0,
            Lang::It => 1,
            Lang::Ru => 2,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set(lang: Lang) {
    CURRENT.store(lang.code(), Ordering::Relaxed);
}

pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::It,
        2 => Lang::Ru,
        _ => Lang::En,
    }
}

/// Pick the string for the current language.
pub fn t<'a>(en: &'a str, it: &'a str) -> &'a str {
    match current() {
        Lang::En => en,
        Lang::It => it,
        Lang::Ru => crate::ru::lookup(en).unwrap_or(en),
    }
}

/// A message from the library (English, shared with the CLI), translated when possible.
pub fn lib(text: &str) -> String {
    match current() {
        Lang::Ru => crate::ru::lib_text(text),
        _ => text.to_string(),
    }
}

/// Choose the startup language: `AK820_GUI_LANG`, then the saved choice, then the system locale.
pub fn init(saved: Option<Lang>) -> Lang {
    let forced = std::env::var("AK820_GUI_LANG").ok().and_then(|v| Lang::parse(&v));
    let lang = forced.or(saved).unwrap_or_else(system_lang);
    set(lang);
    lang
}

fn system_lang() -> Lang {
    // POSIX precedence: the first non-empty variable wins.
    let env = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty());
    #[cfg(windows)]
    let env = env.or_else(windows_locale);
    env.as_deref().and_then(Lang::parse).unwrap_or(Lang::En)
}

/// The user's locale name, e.g. `it-IT`.
#[cfg(windows)]
fn windows_locale() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
    }
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is valid for `len` UTF-16 units; the call writes at most that many.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locale_names() {
        assert_eq!(Lang::parse("it_IT.UTF-8"), Some(Lang::It));
        assert_eq!(Lang::parse("ru-RU"), Some(Lang::Ru));
        assert_eq!(Lang::parse("EN"), Some(Lang::En));
        assert_eq!(Lang::parse("de_DE"), None);
    }

    #[test]
    fn russian_falls_back_to_english() {
        set(Lang::Ru);
        assert_eq!(t("Brightness", "Luminosità"), "Яркость");
        assert_eq!(t("not translated", "non tradotto"), "not translated");
        set(Lang::En);
    }
}
