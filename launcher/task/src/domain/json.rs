//! Minimal typed JSON helpers.
//!
//! The companion answers with plain JSON that follows the current
//! `src/shared/types.ts`. Instead of a mirror struct hierarchy (which would
//! duplicate every optional field and silently "default" unknown ones), each
//! view model reads its own fields from `serde_json::Value` through these
//! helpers and keeps real absence (unset vs false vs missing) distinguishable.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn from_value(value: &Value) -> Json {
        match value {
            Value::Null => Json::Null,
            Value::Bool(value) => Json::Bool(*value),
            Value::Number(number) => Json::Number(number.as_f64().unwrap_or(0.0)),
            Value::String(text) => Json::Text(text.clone()),
            Value::Array(items) => Json::List(items.iter().map(Json::from_value).collect()),
            Value::Object(map) => Json::Object(map.iter().map(|(key, value)| (key.clone(), Json::from_value(value))).collect()),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::List(_) if key.is_empty()=>Some(self),
            Json::Object(entries) => entries.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn index(&self, index: usize) -> Option<&Json> {
        match self {
            Json::List(items) => items.get(index),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Json::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Json]> {
        match self {
            Json::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    /// Builder helper: set or replace `key`. Optional fields that are absent in
    /// the source simply stay absent, and `Json::Null` survives when the field
    /// was explicitly `null`.
    pub fn set(&mut self, key: &str, value: Option<Json>) {
        let Json::Object(entries) = self else { return };
        if let Some(value) = value {
            if let Some(slot) = entries.iter_mut().find(|(name, _)| name == key) {
                slot.1 = value;
            } else {
                entries.push((key.to_string(), value));
            }
        }
    }

    pub fn object() -> Json {
        Json::Object(Vec::new())
    }
}

/// Typed accessor trait used by the snapshot view models.
pub trait Fields {
    fn get(&self, key: &str) -> Option<&Json>;

    fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Json::as_str)
    }

    fn string(&self, key: &str) -> String {
        self.text(key).unwrap_or_default().to_string()
    }

    fn flag(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Json::as_bool)
    }

    fn bool_or(&self, key: &str, fallback: bool) -> bool {
        self.flag(key).unwrap_or(fallback)
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Json::as_number)
    }

    fn int(&self, key: &str) -> Option<i64> {
        self.number(key).map(|value| value as i64)
    }

    fn items(&self, key: &str) -> &[Json] {
        self.get(key).and_then(Json::as_list).unwrap_or(&[])
    }

    fn child(&self, key: &str) -> Option<&Json> {
        self.get(key).filter(|value| !value.is_null())
    }
}

impl Fields for Json {
    fn get(&self, key: &str) -> Option<&Json> {
        Json::get(self, key)
    }
}

/// `Intl.DisplayNames([language], {type:'language'}).of(language)` equivalent
/// for the ten shipped catalogs.
pub fn language_display_name(language: &str) -> String {
    match language {
        "de" => "Deutsch",
        "en" => "English",
        "es" => "español",
        "fr" => "français",
        "it" => "italiano",
        "pl-PL" => "polski (Polska)",
        "pt-BR" => "português (Brasil)",
        "sv" => "svenska",
        "zh-CN" => "中文（简体）",
        "zh-Hant" => "中文（繁體）",
        other => other,
    }
    .to_string()
}

/// `Number.prototype.toLocaleString`-style formatting used by the source for
/// counts and dates in the active UI language. Dates are formatted as
/// `YYYY-MM-DD HH:MM` for ISO timestamps and left untouched otherwise.
pub fn format_timestamp(value: &str) -> String {
    // `2026-11-18T08:37:40.000Z` -> `2026-11-18 08:37`
    if value.len() >= 16 && value.as_bytes().get(10) == Some(&b'T') && value.is_char_boundary(16) {
        return format!("{} {}", &value[..10], &value[11..16]);
    }
    value.to_string()
}

/// The source uses the desktop time zone, with medium date and short time.
pub fn format_detail_last_played(value: &str, language: &str) -> Option<String> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    let seconds = parsed.timestamp() as nix::libc::time_t;
    let mut local = std::mem::MaybeUninit::<nix::libc::tm>::uninit();
    let converted = unsafe { nix::libc::localtime_r(&seconds, local.as_mut_ptr()) };
    let date = if converted.is_null() { parsed.naive_utc() } else {
        let tm = unsafe { local.assume_init() };
        chrono::NaiveDate::from_ymd_opt(tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32)?
            .and_hms_opt(tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec.min(59) as u32)?
    };
    let pattern = match language {
        "en-GB" => "%-d %b %Y, %H:%M",
        lang if lang.starts_with("en") => "%b %-d, %Y, %-I:%M %p",
        lang if lang.starts_with("cs") => "%-d. %-m. %Y %H:%M",
        lang if lang.starts_with("de") => "%d.%m.%Y, %H:%M",
        _ => "%-d %b %Y, %H:%M",
    };
    Some(date.format(pattern).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_optional_fields_without_defaulting_absence() {
        let value: Json = Json::from_value(&serde_json::json!({
            "a": null, "b": false, "c": "text", "d": [1, 2], "e": {"f": 3}
        }));
        assert!(value.get("a").unwrap().is_null());
        assert_eq!(value.flag("a"), None);
        assert_eq!(value.flag("b"), Some(false));
        assert_eq!(value.bool_or("b", true), false);
        assert_eq!(value.flag("missing"), None);
        assert_eq!(value.text("c"), Some("text"));
        assert_eq!(value.items("d").len(), 2);
        let root=Json::from_value(&serde_json::json!([{"xuid":"1"},{"xuid":"2"},{"xuid":"3"}]));
        assert_eq!(root.items("").len(),3);
        assert_eq!(root.items("")[1].text("xuid"),Some("2"));
        assert!(root.items("not-a-field").is_empty());
        assert_eq!(value.child("e").and_then(|value| value.int("f")), Some(3));
    }
}
