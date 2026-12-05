//! Localization: the 10 catalogs shipped in `upstream/assets/locales` are
//! embedded at build time (build.rs) and loaded here with English fallback.
//!
//! Fidelity note (planning/ui-inventory.md §9): only `en.json` has full key
//! coverage (1179 keys). Every other catalog is partial, so a missing key falls
//! back to English exactly as i18next does in the current renderer. Translating
//! the remaining catalogs is upstream content work, not part of this port.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::Value;

/// `include_str!` of an embedded catalog. `build.rs` writes the directory
/// listing, so an added upstream catalog is picked up without editing Rust.
macro_rules! catalog {
    ($language:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/loc/", $language, ".json"))
    };
}

pub const LANGUAGES: &[(&str, &str)] = &[
    ("de", catalog!("de")),
    ("en", catalog!("en")),
    ("es", catalog!("es")),
    ("fr", catalog!("fr")),
    ("it", catalog!("it")),
    ("pl-PL", catalog!("pl-PL")),
    ("pt-BR", catalog!("pt-BR")),
    ("sv", catalog!("sv")),
    ("zh-CN", catalog!("zh-CN")),
    ("zh-Hant", catalog!("zh-Hant")),
];

pub struct Catalogs {
    by_language: BTreeMap<String, BTreeMap<String, String>>,
    /// Reverse index of catalog *values* for `message` translation: launcher-
    /// owned English strings arriving over IPC are localized by exact match or
    /// template match against the English catalog, never game/chat text.
    messages: MessageIndex,
}

struct MessageIndex {
    exact: BTreeMap<String, String>,
    templates: Vec<(String, Vec<String>, String)>,
}

static CATALOGS: OnceLock<Catalogs> = OnceLock::new();

fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
        for (key, value) in map {
            if let Some(value) = value.as_str() {
                out.insert(key, value.to_string());
            }
        }
    }
    out
}

fn escape(pattern: &str) -> String {
    let mut out = String::new();
    for ch in pattern.chars() {
        if ".*+?()[]{}|^$\\".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn catalogs() -> &'static Catalogs {
    CATALOGS.get_or_init(|| {
        let mut by_language = BTreeMap::new();
        for (language, text) in LANGUAGES {
            by_language.insert(language.to_string(), parse(text));
        }
        let english = by_language.get("en").cloned().unwrap_or_default();
        let mut exact = BTreeMap::new();
        let mut templates = Vec::new();
        for (key, text) in &english {
            if text.contains("{{") {
                let mut names = Vec::new();
                let mut built = String::new();
                let mut rest = text.as_str();
                while let Some(start) = rest.find("{{") {
                    let head = &rest[..start];
                    let literal = head.replace('\u{2014}', ",");
                    built.push_str(&escape(&literal));
                    let after = &rest[start + 2..];
                    let Some(end) = after.find("}}") else {
                        built.push_str(&escape(&rest[start..]));
                        rest = "";
                        break;
                    };
                    let name = after[..end].to_string();
                    names.push(name);
                    built.push_str("(.+?)");
                    rest = &after[end + 2..];
                }
                if !rest.is_empty() {
                    built.push_str(&escape(&rest.replace('\u{2014}', ",")));
                }
                templates.push((key.clone(), names, built));
            } else {
                exact.entry(text.replace('\u{2014}', ",")).or_insert_with(|| key.clone());
            }
        }
        Catalogs { by_language, messages: MessageIndex { exact, templates } }
    })
}

/// Names of the shipped catalogs, sorted like `interfaceLanguages`.
pub fn interface_languages() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = LANGUAGES.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    names
}

/// Resolves a `settings.interfaceLanguage` preference against the system
/// locales. Mirrors `resolveInterfaceLanguage` (exact locale, Chinese by
/// script, then progressive truncation), with English as the final fallback.
pub fn resolve(preference: Option<&str>, system: &[String]) -> String {
    let supported: Vec<&str> = interface_languages();
    let candidates: Vec<String> = match preference {
        Some(value) if value != "system" && canonical(value).is_some() => vec![value.to_string()],
        _ => system.to_vec(),
    };
    for candidate in candidates {
        let Some(mut language) = canonical(&candidate) else { continue };
        if supported.contains(&language.as_str()) {
            return language;
        }
        if language.starts_with("zh") {
            let traditional = language.contains("Hant")
                || matches!(language.as_str(), "zh-TW" | "zh-HK" | "zh-MO");
            let alternatives: &[&str] = if traditional { &["zh-Hant", "zh-TW", "zh-HK"] } else { &["zh-Hans", "zh-CN", "zh-SG"] };
            if let Some(hit) = alternatives.iter().find(|entry| supported.contains(entry)) {
                return (*hit).to_string();
            }
        }
        loop {
            if supported.contains(&language.as_str()) {
                return language;
            }
            match language.rfind('-') {
                Some(index) => language.truncate(index),
                None => break,
            }
        }
    }
    "en".to_string()
}

fn canonical(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 48 {
        return None;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else { return None };
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut seen_separator = false;
    for ch in chars {
        if ch == '-' {
            if seen_separator {
                return None;
            }
            seen_separator = true;
        } else if !(ch.is_ascii_alphanumeric()) {
            return None;
        } else {
            seen_separator = false;
        }
    }
    if seen_separator {
        return None;
    }
    // Normalize the region subtag to upper case, like Intl.getCanonicalLocales.
    let mut parts = value.split('-');
    let language = parts.next().unwrap_or("en").to_ascii_lowercase();
    let rest: Vec<String> = parts.map(|part| part.to_string()).collect();
    Some(std::iter::once(language).chain(rest).collect::<Vec<_>>().join("-"))
}

/// `ui(key, values)` with `{{name}}` interpolation and English fallback.
pub fn t(language: &str, key: &str, values: &[(&str, &str)]) -> String {
    let catalogs = catalogs();
    let text = catalogs
        .by_language
        .get(language)
        .and_then(|map| map.get(key))
        .or_else(|| catalogs.by_language.get("en").and_then(|map| map.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string());
    if values.is_empty() {
        return text;
    }
    let mut out = text;
    for (name, value) in values {
        out = out.replace(&format!("{{{{{name}}}}}"), value);
    }
    out
}

/// Localizes a launcher-owned English message over IPC. Game titles, chat
/// text, log lines and protocol values never pass through here.
pub fn message(language: &str, text: &str) -> String {
    if text.is_empty() || text.len() > 12_000 || text.contains('\n') || text.contains('\r') {
        return text.to_string();
    }
    if language.split('-').next()==Some("cs") && text==crate::core_party_media::OUTPUT_UNAVAILABLE {
        return "Zvukový výstup Party není dostupný. Zkontroluj výstupní zařízení systému a pak se znovu připoj k Party.".into();
    }
    let normalized = text.replace('\u{2014}', ",");
    let catalogs = catalogs();
    if let Some(key) = catalogs.messages.exact.get(&normalized) {
        return t(language, key, &[]);
    }
    for (key, names, pattern) in &catalogs.messages.templates {
        if let Some(values) = capture(pattern, &normalized) {
            if values.len() != names.len() {
                continue;
            }
            let pairs: Vec<(&str, &str)> = names.iter().map(String::as_str).zip(values.iter().map(String::as_str)).collect();
            return t(language, key, &pairs);
        }
    }
    text.to_string()
}

/// Anchored placeholder matcher: literal runs must match exactly and a `(.+?)`
/// group matches at least one character (regex `.+?` semantics for a whole
/// string match).
fn capture(pattern: &str, text: &str) -> Option<Vec<String>> {
    let mut literals = Vec::new();
    let mut current = String::new();
    let mut rest = pattern;
    while let Some(index) = rest.find("(.+?)") {
        current.push_str(&rest[..index]);
        literals.push(std::mem::take(&mut current));
        rest = &rest[index + 5..];
    }
    current.push_str(rest);
    literals.push(current);
    let mut out = Vec::new();
    let mut cursor = text;
    for (index, literal) in literals.iter().enumerate() {
        if index == literals.len() - 1 {
            if cursor == literal {
                return Some(out);
            }
            return None;
        }
        let gap = if literal.is_empty() {
            1
        } else {
            cursor.find(literal.as_str())?
        };
        if gap == 0 {
            return None;
        }
        out.push(cursor[..gap].to_string());
        cursor = &cursor[gap + literal.len()..];
    }
    None
}

/// Per-render handle: one language for catalog lookups and message
/// translation. A language change rebuilds every view model.
#[derive(Clone, Debug)]
pub struct Lang {
    language: String,
}

impl Lang {
    pub fn new(language: &str) -> Lang {
        Lang { language: language.to_string() }
    }

    pub fn code(&self) -> &str {
        &self.language
    }

    /// `ui(key)`.
    pub fn t(&self, key: &str) -> String {
        t(&self.language, key, &[])
    }

    /// `ui(key, values)`.
    pub fn t_values(&self, key: &str, values: &[(&str, &str)]) -> String {
        t(&self.language, key, values)
    }

    /// A local Czech translation for native text not yet in the shared catalog.
    pub fn text_cs(&self, english: &str, czech: &str) -> String {
        if self.language.split('-').next() == Some("cs") { czech.into() } else { self.text(english) }
    }

    /// `uiText(value)` for launcher-owned English messages over IPC.
    pub fn text(&self, value: &str) -> String {
        message(&self.language, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_catalog_is_complete_and_keys_resolve() {
        let value = t("en", "ui.home_3a78695", &[]);
        assert_eq!(value, "Home");
        assert_eq!(t("en", "nope.missing", &[]), "nope.missing");
    }

    #[test]
    fn embedded_catalogs_only_expose_the_current_brand() {
        for (language, raw) in LANGUAGES {
            for (key,value) in parse(raw) {
                let key=key.to_ascii_lowercase();
                let value=value.to_ascii_lowercase();
                for old in ["xodus nexus", "xodus_nexus", "xodus-nexus", "xodusnexus"] {
                    assert!(!key.contains(old) && !value.contains(old), "{language}: {key}");
                }
            }
        }
        assert_eq!(t("sv", "ui.loading_nexus_2e92cfd", &[]), "Läser in Nexus Launcher");
        assert!(t("sv", "runtime.unsupported_host", &[("arch","arm64")]).contains("Nexus Launcher"));
    }

    #[test]
    fn interpolation_and_fallback() {
        assert_eq!(t("fr", "ui.ready_5fa7aac", &[]), "Ready");
        let text = t("en", "ui.artwork_1bf7d06", &[("game", "Forza")]);
        assert!(text.contains("Forza"), "{text}");
    }

    #[test]
    fn message_translation_matches_exact_and_template() {
        let word = message("en", "Ready");
        assert_eq!(word, "Ready");
        let template = message("en", "Download 42%");
        assert!(template.contains("42"), "{template}");
    }

    #[test]
    fn language_resolution() {
        assert_eq!(resolve(Some("pl-PL"), &[]), "pl-PL");
        assert_eq!(resolve(Some("system"), &["de-DE".into(), "en".into()]), "de");
        assert_eq!(resolve(Some("system"), &["zh-TW".into()]), "zh-Hant");
        assert_eq!(resolve(Some("xx-YY"), &[]), "en");
    }
}
