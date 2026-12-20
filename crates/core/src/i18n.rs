//! Translations. One flat TOML catalog per language, embedded in the binary.
//!
//! English is the source language and the fallback for any key a catalog lacks.
//! Placeholders are written `{name}`; every translation must keep the same set.

use std::collections::HashMap;
use std::sync::OnceLock;

/// (code, native name, catalog source)
const CATALOGS: &[(&str, &str, &str)] = &[
    ("en", "English", include_str!("../locales/en.toml")),
    ("de", "Deutsch", include_str!("../locales/de.toml")),
    ("fr", "Français", include_str!("../locales/fr.toml")),
    ("es", "Español", include_str!("../locales/es.toml")),
    ("it", "Italiano", include_str!("../locales/it.toml")),
    ("nl", "Nederlands", include_str!("../locales/nl.toml")),
    ("pt", "Português", include_str!("../locales/pt.toml")),
    ("pl", "Polski", include_str!("../locales/pl.toml")),
];

pub const FALLBACK: &str = "en";

type Catalog = HashMap<String, String>;

fn parse(src: &str) -> Catalog {
    toml::from_str::<Catalog>(src).unwrap_or_default()
}

fn catalogs() -> &'static HashMap<&'static str, Catalog> {
    static CELL: OnceLock<HashMap<&'static str, Catalog>> = OnceLock::new();
    CELL.get_or_init(|| CATALOGS.iter().map(|(c, _, s)| (*c, parse(s))).collect())
}

/// Languages the app ships: `(code, native name)`.
pub fn languages() -> Vec<(&'static str, &'static str)> {
    CATALOGS.iter().map(|(c, n, _)| (*c, *n)).collect()
}

/// Reduce `de-DE`, `de_AT.UTF-8`, `pt-BR` … to a shipped language code.
pub fn normalize(tag: &str) -> Option<&'static str> {
    let primary = tag
        .split(|c| c == '-' || c == '_' || c == '.' || c == '@')
        .next()?
        .to_ascii_lowercase();
    CATALOGS.iter().map(|(c, _, _)| *c).find(|c| *c == primary)
}

/// The language of this computer, or English.
pub fn system_language() -> &'static str {
    sys_locale::get_locale()
        .as_deref()
        .and_then(normalize)
        .unwrap_or(FALLBACK)
}

/// Resolve a settings value (`""`/`"system"` = follow the computer).
pub fn resolve(setting: &str) -> &'static str {
    match setting.trim() {
        "" | "system" => system_language(),
        other => normalize(other).unwrap_or(FALLBACK),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Lang(&'static str);

impl Lang {
    pub fn from_setting(setting: &str) -> Lang {
        Lang(resolve(setting))
    }
    pub fn code(&self) -> &'static str {
        self.0
    }

    /// The text for `key`; falls back to English, then to the key itself so a
    /// missing string is visible instead of blank.
    pub fn t(&self, key: &str) -> String {
        let all = catalogs();
        all.get(self.0)
            .and_then(|c| c.get(key))
            .or_else(|| all.get(FALLBACK).and_then(|c| c.get(key)))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    /// Like [`Lang::t`] with `{name}` placeholders filled in.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.t(key);
        for (name, value) in args {
            out = out.replace(&format!("{{{name}}}"), value);
        }
        out
    }
}

/// `{name}` placeholders found in a string, sorted and de-duplicated.
pub fn placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                out.push(after[..j].to_string());
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_parses_and_has_every_english_key() {
        let all = catalogs();
        let en = &all["en"];
        assert!(en.len() > 100, "english catalog failed to parse");
        for (code, _, _) in CATALOGS {
            let cat = &all[code];
            let missing: Vec<_> = en.keys().filter(|k| !cat.contains_key(*k)).collect();
            assert!(missing.is_empty(), "{code} is missing {missing:?}");
            let extra: Vec<_> = cat.keys().filter(|k| !en.contains_key(*k)).collect();
            assert!(extra.is_empty(), "{code} has unknown keys {extra:?}");
        }
    }

    #[test]
    fn translations_keep_the_same_placeholders() {
        let all = catalogs();
        for (code, _, _) in CATALOGS {
            for (key, en_text) in &all["en"] {
                let theirs = &all[code][key];
                assert_eq!(placeholders(en_text), placeholders(theirs), "{code}:{key}");
                assert!(!theirs.trim().is_empty(), "{code}:{key} is empty");
            }
        }
    }

    #[test]
    fn language_tags_are_normalised() {
        assert_eq!(normalize("de-DE"), Some("de"));
        assert_eq!(normalize("pt_BR.UTF-8"), Some("pt"));
        assert_eq!(normalize("FR"), Some("fr"));
        assert_eq!(normalize("ja-JP"), None);
        assert_eq!(resolve("xx"), "en");
    }

    #[test]
    fn placeholders_are_filled_and_missing_keys_stay_visible() {
        let de = Lang::from_setting("de");
        assert!(de.tf("status_syncing_n", &[("done", "3"), ("total", "9")]).contains("3"));
        assert_eq!(de.t("no_such_key"), "no_such_key");
    }
}
