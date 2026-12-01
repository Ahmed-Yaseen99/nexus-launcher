//! Pure ports of the small upstream helpers the views depend on. Each keeps the
//! source file name in its comment so the parity record can point at it.

use super::json::{Fields, Json};

/// `subscriptionBadge` / `parseSubscription` (shared/subscription.ts).
pub fn subscription_badge(value: &Json) -> Option<String> {
    const LABELS: &[(&str, &str)] = &[
        ("CFQ7TTC0KHS0", "ULTIMATE"),
        ("CFQ7TTC0KGQ8", "PC GAME PASS"),
        ("CFQ7TTC0P85B", "PREMIUM"),
        ("CFQ7TTC0K5DJ", "ESSENTIAL"),
        ("CFQ7TTC0K6L8", "GAME PASS CONSOLE"),
    ];
    let status = value.text("status")?;
    if status != "active" {
        return None;
    }
    let checked = value.text("checkedAt")?;
    let ids: Vec<&str> = value.items("productIds").iter().filter_map(Json::as_str).collect();
    if ids.is_empty() || ids.len() > 5 {
        return None;
    }
    if !ids.iter().all(|id| LABELS.iter().any(|(known, _)| known == id)) {
        return None;
    }
    if checked.is_empty() {
        return None;
    }
    LABELS.iter().find(|(known, _)| ids.contains(known)).map(|(_, label)| (*label).to_string())
}

/// `isNewerVersion` (shared/utils.ts).
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    let parse = |value: &str| -> Vec<i64> {
        value
            .trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-'])
            .map(|part| part.parse::<i64>().unwrap_or(0))
            .collect()
    };
    let left = parse(candidate);
    let right = parse(current);
    let len = left.len().max(right.len());
    for index in 0..len {
        let difference = left.get(index).copied().unwrap_or(0) - right.get(index).copied().unwrap_or(0);
        if difference != 0 {
            return difference > 0;
        }
    }
    false
}

/// `runtimeFamilyLabels` (shared/runtime-selection.ts).
pub fn runtime_family_label(id: &str) -> String {
    match id {
        "nexus" => "Nexus runtime".to_string(),
        "nexus-cachyos" => "CachyOS runtime".to_string(),
        other => other.to_string(),
    }
}

pub(crate) const INSTALL_FOLDER_BYTES: usize = 80;

/// Source `installDestination`: `installRoot/<slug(title)>`, fold common
/// Latin accents, collapse non-alphanumeric runs to '-', and fall back to the
/// Store product ID. Bound UTF-8 bytes as well as characters for storage.
pub fn install_destination(install_root: &str, title: &str, product_id: &str) -> String {
    let folder = install_folder_name(title, product_id);
    format!("{}/{folder}", install_root.trim_end_matches('/'))
}

pub(crate) fn install_folder_name(title: &str, product_id: &str) -> String {
    fn slug(text: &str) -> String {
        let mut slug = String::new();
        let mut dash = false;
        for ch in text.nfkd_ascii().chars() {
            if ch.is_alphanumeric() {
                if slug.len() + usize::from(dash) + ch.len_utf8() > INSTALL_FOLDER_BYTES {
                    break;
                }
                if dash {
                    slug.push('-');
                }
                slug.push(ch);
                dash = false;
            } else {
                dash = !slug.is_empty();
            }
        }
        slug
    }

    let mut name = slug(title);
    if name.is_empty() {
        name = slug(product_id);
    }
    if name.is_empty() {
        name = "Game".into();
    } else if !valid_install_folder_name(&name) {
        // DOS device names are unavailable on Windows-compatible filesystems.
        name.insert_str(0, "Game-");
    }
    name
}

pub(crate) fn valid_install_folder_name(name: &str) -> bool {
    if name.is_empty() || name.len() > INSTALL_FOLDER_BYTES || name.starts_with('-')
        || name.ends_with('-') || !name.chars().all(|ch| ch == '-' || ch.is_alphanumeric())
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !["COM", "LPT"].iter().any(|&prefix| {
            upper.strip_prefix(prefix).is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
        })
}

trait Fold {
    fn nfkd_ascii(&self) -> String;
}

impl Fold for str {
    /// Letters and digits that survive a compatibility decomposition into
    /// ASCII; other scripts keep their own letters so non-Latin titles remain
    /// usable as folder names.
    fn nfkd_ascii(&self) -> String {
        let mut out = String::new();
        for ch in self.chars() {
            let mapped = match ch {
                'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
                'À'..='Å' | 'Ā' | 'Ă' | 'Ą' => 'A',
                'ç' | 'ć' | 'č' => 'c',
                'Ç' | 'Ć' | 'Č' => 'C',
                'ď' | 'đ' => 'd',
                'Ď' | 'Đ' => 'D',
                'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
                'È'..='Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
                'ğ' | 'ĝ' | 'ġ' | 'ģ' => 'g',
                'Ğ' | 'Ĝ' | 'Ġ' | 'Ģ' => 'G',
                'ì'..='ï' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
                'Ì'..='Ï' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => 'I',
                'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
                'Ĺ' | 'Ļ' | 'Ľ' | 'Ł' => 'L',
                'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
                'Ñ' | 'Ń' | 'Ņ' | 'Ň' => 'N',
                'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
                'Ò'..='Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => 'O',
                'ŕ' | 'ŗ' | 'ř' => 'r',
                'Ŕ' | 'Ŗ' | 'Ř' => 'R',
                'ś' | 'š' | 'ş' | 'ș' => 's',
                'Ś' | 'Š' | 'Ş' | 'Ș' => 'S',
                'ţ' | 'ť' | 'ț' => 't',
                'Ţ' | 'Ť' | 'Ț' => 'T',
                'ù'..='ü' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
                'Ù'..='Ü' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => 'U',
                'ý' | 'ÿ' => 'y',
                'Ý' | 'Ÿ' => 'Y',
                'ź' | 'ż' | 'ž' => 'z',
                'Ź' | 'Ż' | 'Ž' => 'Z',
                'æ' => { out.push_str("ae"); continue }
                'Æ' => { out.push_str("AE"); continue }
                'œ' => { out.push_str("oe"); continue }
                'Œ' => { out.push_str("OE"); continue }
                'ß' => { out.push_str("ss"); continue }
                '™' | '®' | '©' => { continue }
                other => other,
            };
            out.push(mapped);
        }
        out
    }
}

/// Source `shaderCacheLimits` predicate: 0.25..=1024 GiB in 0.25 steps.
pub fn shader_cache_limit_valid(value: f64) -> bool {
    value.is_finite() && (0.25..=1024.0).contains(&value) && ((value * 4.0) - (value * 4.0).round()).abs() < f64::EPSILON
}

/// Source `downloadLimitKiB` predicate: 0 or 0.001..=1024 MiB/s.
pub fn download_limit_valid(value: f64) -> bool {
    value.is_finite() && value >= 0.0 && value <= 1024.0 && !(value > 0.0 && value < 1.0 / 1024.0)
}

/// `xboxOverlayShortcut` (shared/xbox-overlay-settings.ts).
pub fn overlay_shortcut_valid(value: &str) -> bool {
    if value.is_empty() || value.len() > 80 || value.chars().any(|ch| (ch as u32) < 0x20 || ch as u32 == 0x7f) {
        return false;
    }
    let parts: Vec<&str> = value.split('+').map(str::trim).collect();
    let Some((key, modifiers)) = parts.split_last() else { return false };
    let allowed = ["Super", "Control", "Alt", "Shift"];
    if !modifiers.iter().all(|part| allowed.contains(part)) {
        return false;
    }
    let unique: std::collections::HashSet<&&str> = modifiers.iter().collect();
    if unique.len() != modifiers.len() {
        return false;
    }
    let function_key = key.len() >= 2 && key.starts_with('F') && matches!(key[1..].parse::<u8>(), Ok(1..=24));
    let named = ["Tab", "Space", "Home", "End", "Insert", "Delete", "PageUp", "PageDown", "Up", "Down", "Left", "Right"].contains(key);
    let character = key.len() == 1 && key.chars().next().is_some_and(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit());
    (character || named || function_key) && (!modifiers.is_empty() || function_key)
}

/// `storageSettingsPatch` (renderer/settings-draft.ts): only the visible
/// storage fields are ever sent.
pub fn storage_patch(settings: &super::snapshot::SettingsVm) -> serde_json::Value {
    serde_json::json!({
        "installRoot": settings.install_root,
        "market": settings.market,
        "parallelDownloads": settings.parallel_downloads,
        "runtimeRoot": settings.runtime_root,
        "winePath": settings.wine_path,
    })
}

/// `defaultLaunchTools` / `normalizeLaunchTools` (shared/launch-tools.ts).
pub fn default_launch_tools() -> Json {
    Json::from_value(&serde_json::json!({
        "dualSenseCompatibility": false,
        "dualShock4Compatibility": false,
        "mangoHud": false,
        "gamescope": false,
        "gamescopeArgs": "",
        "launchOptions": "",
    }))
}

/// Source `libraryProductMatchesPlayState` (renderer/library-preferences.ts).
pub fn library_product_matches_play_state(installability: &str, play_state: &str) -> bool {
    play_state != "installed" && (play_state != "installable" || installability == "supported")
}

/// `GAMERTAG` suffix split in social rows: `Name#1234`.
pub fn split_gamertag(gamertag: &str) -> (String, Option<String>) {
    match gamertag.rfind('#') {
        Some(index) if index + 1 < gamertag.len() && gamertag[index + 1..].chars().all(|ch| ch.is_ascii_digit()) => {
            (gamertag[..index].to_string(), Some(gamertag[index..].to_string()))
        }
        _ => (gamertag.to_string(), None),
    }
}

/// `progressFromLine` percentage, kept only for log-derived displays where the
/// backend does not publish structured progress.
pub fn progress_from_line(line: &str) -> Option<f64> {
    let mut text = line;
    while let Some(index) = text.find('%') {
        let before = &text[..index];
        let digits: String = before
            .chars()
            .rev()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
            .collect::<Vec<char>>()
            .into_iter()
            .rev()
            .collect();
        if let Ok(value) = digits.parse::<f64>() {
            return Some(value.min(100.0));
        }
        text = &text[index + 1..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_destination_matches_source_slug_rules() {
        assert_eq!(install_destination("/games/", "Forza Horizon 5", "9P"), "/games/Forza-Horizon-5");
        assert_eq!(install_destination("/games", "Tom Clancy's Rainbow Six® Siege", "9P"), "/games/Tom-Clancy-s-Rainbow-Six-Siege");
        assert_eq!(install_destination("/games", "™", "9P"), "/games/9P");
        assert!(install_destination("/g", &"a".repeat(200), "9P").split('/').nth(2).unwrap().len() <= 80);
    }

    #[test]
    fn install_folder_names_are_single_portable_components() {
        assert_eq!(install_folder_name("../../Český\\Game: 2026", "AAA000000001"), "Cesky-Game-2026");
        assert_eq!(install_folder_name("夏の冒険", "AAA000000001"), "夏の冒険");
        assert_eq!(install_folder_name("../🙂", "AAA000000001"), "AAA000000001");
        assert_eq!(install_folder_name("LPT¹", "AAA000000001"), "Game-LPT¹");
        assert_eq!(install_folder_name("con", "AAA000000001"), "Game-con");
        for bad in ["", ".", "..", "../Other", "C:\\foo", "/foo", "NUL", "bad\nname", "-bad", "bad-"] {
            assert!(!valid_install_folder_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn version_and_limits() {
        assert!(is_newer_version("0.5.2", "0.5.1"));
        assert!(!is_newer_version("0.5.1", "0.5.1"));
        assert!(shader_cache_limit_valid(4.0));
        assert!(!shader_cache_limit_valid(0.3));
        assert!(download_limit_valid(0.0));
        assert!(!download_limit_valid(0.0001));
        assert!(overlay_shortcut_valid("Super+G"));
        // Source rule: a single key needs at least one modifier.
        assert!(!overlay_shortcut_valid("G"));
        assert!(!overlay_shortcut_valid(""));
        assert!(overlay_shortcut_valid("F9"));
    }

    #[test]
    fn gamertag_split() {
        assert_eq!(split_gamertag("Player#1234"), ("Player".into(), Some("#1234".into())));
        assert_eq!(split_gamertag("Player"), ("Player".into(), None));
    }
}
