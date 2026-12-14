//! The words of the interface, in the languages it has been given.
//!
//! The English text is the key: `t("Rescan now")` is the Chinese for it
//! when the interface is Chinese, and `"Rescan now"` itself otherwise. That
//! way English costs nothing, the code still reads as the words on screen,
//! and a sentence that has not been translated yet — or one whose English
//! was reworded and whose translation was not — comes out in English
//! instead of as a missing key.
//!
//! Sentences with something filled into them keep `{}` where the thing
//! goes, in the order the English has them, and are put together with
//! [`tf`]: a language whose word order differs from English moves the `{}`
//! about as it needs to.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

mod zh_hans;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    /// The language of the system, where the interface has it.
    #[default]
    System,
    English,
    SimplifiedChinese,
}

impl Language {
    pub const ALL: [Language; 3] = [
        Language::System,
        Language::English,
        Language::SimplifiedChinese,
    ];

    /// What the language is called in the list of them. A language is named
    /// in itself, as it is everywhere else: someone looking for their own
    /// language is looking for the word they know, not for its English name.
    pub fn label(self) -> &'static str {
        match self {
            Language::System => t("Follow system"),
            Language::English => "English",
            Language::SimplifiedChinese => "简体中文",
        }
    }

    /// The language the words come from, with [`Language::System`] settled
    /// into the language the system is set to.
    fn resolve(self) -> Language {
        match self {
            Language::System => system_language(),
            chosen => chosen,
        }
    }
}

/// The language the interface is in just now.
///
/// The window draws from many places and every one of them needs the
/// language, which is one setting that changes once in a while: a value
/// beside the setting is simpler than a language handed down through every
/// function that draws something.
static CURRENT: AtomicU8 = AtomicU8::new(Language::English as u8);

/// Put the chosen language to use. Called when the settings are read and
/// whenever the choice changes.
pub fn set(language: Language) {
    CURRENT.store(language.resolve() as u8, Ordering::Relaxed);
}

fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        n if n == Language::SimplifiedChinese as u8 => Language::SimplifiedChinese,
        _ => Language::English,
    }
}

/// The interface text for `english`, which is English where there is no
/// translation for it.
pub fn t(english: &str) -> &str {
    match current() {
        Language::SimplifiedChinese => lookup(zh_hans::WORDS, english).unwrap_or(english),
        _ => english,
    }
}

/// The interface text for `english` with `args` put where its `{}` are, one
/// after another. A `{}` too many is left as it is, an argument too many is
/// dropped: a sentence that was translated with the wrong number of them
/// still shows what it can.
pub fn tf(english: &str, args: &[&str]) -> String {
    let text = t(english);
    let mut out = String::with_capacity(text.len() + args.iter().map(|a| a.len()).sum::<usize>());
    let mut rest = text;
    for arg in args {
        match rest.split_once("{}") {
            Some((before, after)) => {
                out.push_str(before);
                out.push_str(arg);
                rest = after;
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// The translation of `english`, where the table has one. The tables are
/// sorted by their English, which a test makes sure of, so the one that is
/// wanted is found without going through the whole of it.
fn lookup(words: &[(&'static str, &'static str)], english: &str) -> Option<&'static str> {
    words
        .binary_search_by(|(key, _)| (*key).cmp(english))
        .ok()
        .map(|found| words[found].1)
}

/// The language the system is set to, as far as the interface has it.
///
/// Only the languages the interface knows are looked for; anything else is
/// English, which every one of these systems can show.
fn system_language() -> Language {
    match system_language_tag() {
        Some(tag) if is_simplified_chinese(&tag) => Language::SimplifiedChinese,
        _ => Language::English,
    }
}

/// Chinese is written in two sets of characters, and the tag says which in
/// more than one way: `zh-Hans`, `zh-CN`, `zh-SG` and plain `zh` are the
/// simplified characters; `zh-Hant`, `zh-TW`, `zh-HK` and `zh-MO` are the
/// traditional ones, which are not these words and are left in English.
fn is_simplified_chinese(tag: &str) -> bool {
    let tag = tag.to_ascii_lowercase().replace('_', "-");
    let Some(rest) = tag.strip_prefix("zh") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(rest) = rest.strip_prefix('-') else {
        return false;
    };
    !(rest.starts_with("hant")
        || rest.starts_with("tw")
        || rest.starts_with("hk")
        || rest.starts_with("mo"))
}

#[cfg(windows)]
fn system_language_tag() -> Option<String> {
    use std::os::windows::ffi::OsStringExt;

    // The language the user picked for their programs, which is the one
    // Windows shows its own menus in. The environment variables that say so
    // elsewhere are not set here.
    let mut count: u32 = 0;
    let mut len: u32 = 0;
    let ok = unsafe {
        windows_sys::Win32::Globalization::GetUserPreferredUILanguages(
            windows_sys::Win32::Globalization::MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut len,
        )
    };
    if ok == 0 || len == 0 {
        return None;
    }
    let mut buffer = vec![0u16; len as usize];
    let ok = unsafe {
        windows_sys::Win32::Globalization::GetUserPreferredUILanguages(
            windows_sys::Win32::Globalization::MUI_LANGUAGE_NAME,
            &mut count,
            buffer.as_mut_ptr(),
            &mut len,
        )
    };
    if ok == 0 || count == 0 {
        return None;
    }
    // A list of names, each ending in a zero, the whole ending in another:
    // the first is the one that counts.
    let first: Vec<u16> = buffer.into_iter().take_while(|unit| *unit != 0).collect();
    Some(
        std::ffi::OsString::from_wide(&first)
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(not(windows))]
fn system_language_tag() -> Option<String> {
    // The usual environment variables, in the order they take effect.
    for name in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Ok(value) = std::env::var(name) {
            // `zh_CN.UTF-8`, and `LANGUAGE` may hold several, `:` between.
            let tag = value
                .split(':')
                .next()
                .unwrap_or_default()
                .split('.')
                .next()
                .unwrap_or_default()
                .trim();
            if !tag.is_empty() && tag != "C" && tag != "POSIX" {
                return Some(tag.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables are looked through by halves, which takes them sorted.
    #[test]
    fn tables_are_sorted_and_have_no_repeats() {
        for (name, words) in [("zh-Hans", zh_hans::WORDS)] {
            for pair in words.windows(2) {
                assert!(
                    pair[0].0 < pair[1].0,
                    "{name}: {:?} and {:?} are out of order or the same",
                    pair[0].0,
                    pair[1].0
                );
            }
        }
    }

    /// A translation that lost or gained a `{}` would quietly drop what was
    /// to be filled in, or show a `{}` to the user.
    #[test]
    fn translations_keep_their_placeholders() {
        for (name, words) in [("zh-Hans", zh_hans::WORDS)] {
            for (english, translated) in words {
                assert_eq!(
                    english.matches("{}").count(),
                    translated.matches("{}").count(),
                    "{name}: {english:?} and {translated:?} do not have the same number of {{}}"
                );
            }
        }
    }

    #[test]
    fn untranslated_text_stays_english() {
        set(Language::SimplifiedChinese);
        assert_eq!(
            t("Nothing has this translation"),
            "Nothing has this translation"
        );
        set(Language::English);
    }

    #[test]
    fn filling_in_follows_the_translation() {
        set(Language::English);
        assert_eq!(tf("{} paths copied", &["3"]), "3 paths copied");
        assert_eq!(tf("no places at all", &["3"]), "no places at all");
        assert_eq!(tf("{} of {}", &["1"]), "1 of {}");
    }

    #[test]
    fn chinese_tags_tell_the_two_sets_of_characters_apart() {
        for tag in ["zh", "zh-CN", "zh_CN", "zh-Hans", "zh-SG", "ZH-HANS-CN"] {
            assert!(is_simplified_chinese(tag), "{tag} is simplified");
        }
        for tag in [
            "zh-TW", "zh-Hant", "zh-HK", "zh_MO", "en-US", "ja", "zhuang",
        ] {
            assert!(!is_simplified_chinese(tag), "{tag} is not simplified");
        }
    }
}
