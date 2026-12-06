//! Game locale parity. CLDR canonicalization/likely subtags are compiled Rust
//! data, not hand-maintained region guesses or a JavaScript runtime.
//! ICU API: https://docs.rs/icu_locale/2.4.0/icu_locale/
use crate::core::invalid;
use icu_locale::{Locale, LocaleCanonicalizer, LocaleExpander};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};
const ENV: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_MESSAGES",
    "LC_CTYPE",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_PAPER",
];
pub(crate) fn normalize(input: &str) -> io::Result<String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(String::new());
    }
    if input.len() > 35 {
        return Err(invalid("Invalid game language code."));
    }
    let parts: Vec<_> = input.split('-').collect();
    let alpha = |s: &str| s.bytes().all(|c| c.is_ascii_alphabetic());
    if !(2..=3).contains(&parts[0].len())
        || !alpha(parts[0])
        || parts[0].eq_ignore_ascii_case("und")
    {
        return Err(invalid(
            "Enter a language code such as pl-PL, de or zh-Hant.",
        ));
    }
    let mut index = 1;
    if parts.get(index).is_some_and(|s| s.len() == 4 && alpha(s)) {
        index += 1;
    }
    if let Some(region) = parts.get(index) {
        if !(region.len() == 2 && alpha(region)
            || region.len() == 3 && region.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err(invalid("Invalid game language region."));
        }
        index += 1;
    }
    if index != parts.len() {
        return Err(invalid("Invalid game language code."));
    }
    let mut locale: Locale = input
        .parse()
        .map_err(|_| invalid("Invalid game language code."))?;
    LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
    Ok(locale.id.to_string())
}
pub(crate) fn windows(input: &str) -> io::Result<String> {
    let normalized = normalize(input)?;
    if normalized.is_empty() {
        return Err(invalid("A game language is required."));
    }
    let locale: Locale = normalized
        .parse()
        .map_err(|_| invalid("Invalid game language."))?;
    let mut expanded = locale.id.clone();
    let expander = LocaleExpander::new_extended();
    expander.maximize(&mut expanded);
    let region = expanded
        .region
        .ok_or_else(|| invalid("This language needs an explicit region code."))?;
    let language = locale.id.language.to_string();
    if language == "zh" {
        if let Some(script) = locale.id.script {
            let mut by_region: Locale = format!("zh-{region}")
                .parse()
                .map_err(|_| invalid("Invalid Chinese game locale."))?;
            expander.maximize(&mut by_region.id);
            if by_region.id.script != Some(script) {
                return Err(invalid("The Chinese script and region must agree."));
            }
        }
    }
    let script = if language == "zh" {
        None
    } else {
        locale.id.script.or_else(|| {
            if matches!(language.as_str(), "sr" | "az" | "bs" | "uz") {
                expanded.script
            } else {
                None
            }
        })
    };
    Ok(if let Some(script) = script {
        format!("{language}-{script}-{region}")
    } else {
        format!("{language}-{region}")
    })
}
#[derive(Clone)]
pub(crate) struct Captured {
    pub requested: Option<String>,
    inherited: BTreeMap<String, String>,
}
impl Captured {
    pub fn capture(value: &str) -> io::Result<Self> {
        let normalized = normalize(value)?;
        if !normalized.is_empty() {
            windows(&normalized)?;
        }
        let inherited = ENV
            .iter()
            .filter_map(|key| {
                std::env::var(format!("NEXUS_GAME_{key}"))
                    .ok()
                    .filter(|v| !v.is_empty() && v.len() <= 4096 && !v.contains(['\0', '\r', '\n']))
                    .map(|value| ((*key).to_owned(), value))
            })
            .collect();
        Ok(Self {
            requested: (!normalized.is_empty()).then_some(normalized),
            inherited,
        })
    }
    pub fn value(&self) -> Value {
        json!({"requested":self.requested,"inherited":self.inherited})
    }
    pub fn from_value(value: &Value) -> io::Result<Self> {
        value
            .as_object()
            .filter(|o| o.len() == 2 && o.contains_key("requested") && o.contains_key("inherited"))
            .ok_or_else(|| invalid("Invalid captured game locale."))?;
        let requested = if value["requested"].is_null() {
            None
        } else {
            let text = value["requested"]
                .as_str()
                .ok_or_else(|| invalid("Invalid captured locale."))?;
            if normalize(text)? != text || text.is_empty() {
                return Err(invalid("Invalid captured locale."));
            }
            windows(text)?;
            Some(text.to_owned())
        };
        let inherited = value["inherited"]
            .as_object()
            .filter(|o| o.len() <= ENV.len())
            .ok_or_else(|| invalid("Invalid captured locale environment."))?
            .iter()
            .map(|(key, value)| {
                let value = value
                    .as_str()
                    .filter(|s| s.len() <= 4096 && !s.contains(['\0', '\r', '\n']))
                    .ok_or_else(|| invalid("Invalid captured locale environment."))?;
                if !ENV.contains(&key.as_str()) {
                    return Err(invalid("Invalid captured locale environment key."));
                }
                Ok((key.clone(), value.to_owned()))
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            requested,
            inherited,
        })
    }
    pub fn inherited_environment(&self) -> BTreeMap<&'static str, String> {
        ENV.iter()
            .filter_map(|key| self.inherited.get(*key).map(|value| (*key, value.clone())))
            .collect()
    }
    pub fn environment(&self) -> io::Result<BTreeMap<&'static str, String>> {
        let mut result: BTreeMap<_, _> = ENV
            .iter()
            .filter_map(|key| self.inherited.get(*key).map(|value| (*key, value.clone())))
            .collect();
        if let Some(tag) = &self.requested {
            let windows = windows(tag)?;
            let locale: Locale = windows
                .parse()
                .map_err(|_| invalid("Invalid Windows game locale."))?;
            let language = locale.id.language.to_string();
            let region = locale
                .id
                .region
                .ok_or_else(|| invalid("Missing game language region."))?;
            let script = locale.id.script.map(|s| match s.to_string().as_str() {
                "Latn" => "latin".to_owned(),
                "Cyrl" => "cyrillic".to_owned(),
                s => s.to_ascii_lowercase(),
            });
            let modifier = script.map(|s| format!("@{s}")).unwrap_or_default();
            let unix = format!("{language}_{region}.UTF-8{modifier}");
            for key in ENV {
                if !matches!(*key, "LANGUAGE") {
                    result.insert(*key, unix.clone());
                }
            }
            result.insert(
                "LANGUAGE",
                format!("{language}_{region}{modifier}:{language}"),
            );
            result.insert("WINEUSERLOCALE", windows);
            result.insert("XODUS_PACKAGE_LOCALE", tag.clone());
        }
        Ok(result)
    }
    pub fn apply(&self, command: &mut Command) -> io::Result<()> {
        command
            .env_remove("XODUS_PACKAGE_LOCALE")
            .env_remove("WINEUSERLOCALE")
            .envs(self.environment()?);
        Ok(())
    }
    pub fn system(&self) -> Option<String> {
        let value = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| self.inherited.get(key))
            .find(|v| !v.is_empty())?;
        if value == "C" || value == "POSIX" || value.starts_with("C.") {
            return Some("en-US".into());
        }
        let base = value.split(['.', '@']).next()?.replace('_', "-");
        let script = if value.ends_with("@latin") {
            Some("Latn")
        } else if value.ends_with("@cyrillic") {
            Some("Cyrl")
        } else {
            None
        };
        let tag = if let Some(script) = script {
            let locale: Locale = base.parse().ok()?;
            format!(
                "{}-{script}{}",
                locale.id.language,
                locale
                    .id
                    .region
                    .map(|r| format!("-{r}"))
                    .unwrap_or_default()
            )
        } else {
            base
        };
        windows(&tag).ok()
    }
}
pub(crate) fn forward(command: &mut Command) {
    for key in ENV {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() && value.len() <= 4096 && !value.contains(['\0', '\r', '\n']) {
                command.env(format!("NEXUS_GAME_{key}"), value);
            }
        }
    }
}
fn manifest(directory: &Path, name: &str) -> io::Result<Option<String>> {
    let mut matches = fs::read_dir(directory)?.filter_map(Result::ok).filter(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    });
    let Some(entry) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(invalid("Ambiguous game language manifest."));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(entry.path())?;
    let info = file.metadata()?;
    if !info.is_file() || info.len() > 1048576 {
        return Err(invalid("Unsupported game language manifest."));
    }
    let mut raw = String::new();
    file.take(1048577).read_to_string(&mut raw)?;
    if raw.len() > 1048576 {
        return Err(invalid("Game language manifest is too large."));
    }
    Ok(Some(raw))
}
pub(crate) fn installed(directory: &Path) -> io::Result<Vec<String>> {
    let mut values = Vec::new();
    for name in ["MicrosoftGame.config", "AppxManifest.xml"] {
        if let Some(raw) = manifest(directory, name)? {
            let xml = roxmltree::Document::parse(&raw)
                .map_err(|_| invalid("Invalid game language manifest."))?;
            for resource in xml
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "Resource")
            {
                if let Some(language) = resource.attribute("Language") {
                    if let Ok(tag) = normalize(language) {
                        if !tag.is_empty() && !values.contains(&tag) {
                            values.push(tag);
                        }
                    }
                }
            }
        }
    }
    Ok(values)
}
pub(crate) fn title_id(directory: &Path) -> io::Result<Option<String>> {
    let directory = crate::core::directory(directory)?;
    let Some(raw) = manifest(&crate::core::beneath(&directory), "MicrosoftGame.config")? else {
        return Ok(None);
    };
    let xml = roxmltree::Document::parse(&raw).map_err(|_| invalid("Invalid game manifest."))?;
    let root = xml.root_element();
    if root.tag_name().name() != "Game" {
        return Err(invalid("Invalid game manifest root."));
    }
    let mut titles = root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "TitleId");
    let Some(title) = titles.next() else {
        return Ok(None);
    };
    if titles.next().is_some() {
        return Err(invalid("Ambiguous game title identity."));
    }
    if title.children().any(|node| node.is_element()) {
        return Err(invalid("Invalid game title identity."));
    }
    let raw: String = title.children().filter(|node| node.is_text()).filter_map(|node| node.text()).collect();
    let value = raw.trim_matches([' ', '\t', '\r', '\n']);
    // The SDK treats MicrosoftGame.config TitleId as hexadecimal even when
    // it contains only digits, and accepts an optional 0x prefix.
    let hex = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
    if hex.len() > 8 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !u32::from_str_radix(hex, 16).is_ok_and(|id| id != 0)
    {
        return Err(invalid("Invalid game title identity."));
    }
    Ok(Some(hex.to_owned()))
}
const MARKER: &str = "; Nexus game language";
// Recognition, not output. Retain ownership of settings written by old builds.
const LEGACY_MARKER: &str = "; Xodus Nexus game language";
pub(crate) struct CulturePlan {
    pub content: Option<String>,
    pub managed: bool,
    pub manual: bool,
}
fn ini_trim(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}
fn header(line: &str) -> Option<&str> {
    let line = ini_trim(line);
    line.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}
fn culture(line: &str) -> Option<(&str, &str)> {
    let equal = line.find('=')?;
    if !ini_trim(&line[..equal]).eq_ignore_ascii_case("Culture") {
        return None;
    }
    let rest = &line[equal + 1..];
    let whitespace = rest.len() - rest.trim_start().len();
    Some((&line[..equal + 1 + whitespace], rest.trim()))
}
pub(crate) fn culture_plan(existing: &str, locale: Option<&str>) -> CulturePlan {
    let newline = if existing.contains("\r\n") || !existing.contains('\n') {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines: Vec<String> = existing
        .split('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s).to_owned())
        .collect();
    let section = lines.iter().position(|line| {
        header(line).is_some_and(|h| h.eq_ignore_ascii_case("internationalization"))
    });
    let end = section.map(|start| {
        lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| header(line).is_some())
            .map(|(i, _)| i)
            .unwrap_or(lines.len())
    });
    let mut owned = None;
    let mut manual = false;
    if let Some(start) = section {
        for index in start + 1..end.unwrap() {
            if culture(&lines[index]).is_some() {
                if matches!(lines[index - 1].trim(), MARKER | LEGACY_MARKER) {
                    owned = Some(index);
                } else {
                    manual = true;
                }
            }
        }
    }
    let finish = |mut lines: Vec<String>| {
        while lines.last().is_some_and(|s| s.trim().is_empty()) {
            lines.pop();
        }
        format!("{}{}", lines.join(newline), newline)
    };
    let Some(locale) = locale else {
        let Some(index) = owned else {
            return CulturePlan {
                content: None,
                managed: false,
                manual,
            };
        };
        lines.remove(index);
        lines.remove(index - 1);
        if let Some(start) = lines.iter().position(|line| {
            header(line).is_some_and(|h| h.eq_ignore_ascii_case("internationalization"))
        }) {
            let end = lines
                .iter()
                .enumerate()
                .skip(start + 1)
                .find(|(_, line)| header(line).is_some())
                .map(|(i, _)| i)
                .unwrap_or(lines.len());
            if lines[start + 1..end].iter().all(|s| s.trim().is_empty()) {
                lines.drain(start..end);
            }
        }
        return CulturePlan {
            content: Some(finish(lines)),
            managed: true,
            manual: false,
        };
    };
    if manual {
        return CulturePlan {
            content: None,
            managed: false,
            manual: true,
        };
    }
    if let Some(index) = owned {
        let (prefix, current) = culture(&lines[index]).unwrap();
        if current == locale {
            return CulturePlan {
                content: None,
                managed: true,
                manual: false,
            };
        }
        lines[index] = format!("{prefix}{locale}");
        lines[index-1] = MARKER.to_owned();
        return CulturePlan {
            content: Some(finish(lines)),
            managed: true,
            manual: false,
        };
    }
    if let Some(end) = end {
        lines.splice(end..end, [MARKER.to_owned(), format!("Culture={locale}")]);
        return CulturePlan {
            content: Some(finish(lines)),
            managed: true,
            manual: false,
        };
    }
    let body = existing.trim_end_matches(['\r', '\n']);
    CulturePlan {
        content: Some(format!(
            "{}{}[Internationalization]{newline}{MARKER}{newline}Culture={locale}{newline}",
            body,
            if body.is_empty() {
                String::new()
            } else {
                format!("{newline}{newline}")
            }
        )),
        managed: true,
        manual: false,
    }
}
fn read_at(dir: &File, name: &str, limit: u64, forbidden: u32) -> io::Result<Option<(Vec<u8>, u32, File)>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(crate::core::beneath(dir).join(name))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.nlink() != 1
        || info.mode() & forbidden != 0
        || info.len() > limit
    {
        return Err(invalid("The managed language file is unsafe or too large."));
    }
    let mut bytes = Vec::new();
    (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("The language file grew beyond its limit."));
    }
    Ok(Some((bytes, info.mode() & 0o777, file)))
}
fn atomic_at(dir: &File, name: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let mut temporary = tempfile::Builder::new()
        .prefix(".nexus-locale-")
        .tempfile_in(crate::core::beneath(dir))?;
    temporary.write_all(bytes)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(crate::core::beneath(dir).join(name))
        .map_err(|e| e.error)?;
    dir.sync_all()
}
fn registry_locale(bytes: &[u8]) -> Option<String> {
    let raw = String::from_utf8_lossy(bytes);
    let mut inside = false;
    for line in raw.lines() {
        if line.starts_with('[') {
            inside = line.starts_with("[Control Panel\\\\International]");
        }
        if inside {
            if let Some(value) = line
                .strip_prefix("\"LocaleName\"=\"")
                .and_then(|s| s.strip_suffix('"'))
            {
                return Some(value.to_owned());
            }
        }
    }
    None
}
/// The profile and prefix are already leased by this launch. Registry work is
/// optional; cancellation is not optional and must prevent the SDK from starting.
pub(crate) fn sync_prefix(
    plan: &crate::play_context::Shared,
    locale: &Captured,
    display: &[(&'static str, std::ffi::OsString)],
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<Vec<&'static str>> {
    let result = (|| -> io::Result<Vec<&'static str>> {
        let check = || {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Game language preparation cancelled.",
                ))
            } else {
                Ok(())
            }
        };
        check()?;
        let prefix = crate::core::directory(&plan.compat.join("pfx"))?;
        let marker_name = ".nexus-user-locale.json";
        let managed = if let Some((bytes, _, _)) = read_at(&prefix, marker_name, 512, 0o022)? {
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|_| invalid("Invalid managed locale record."))?;
            let applied = value["applied"]
                .as_str()
                .ok_or_else(|| invalid("Invalid managed locale record."))?;
            if value["schema"] != 1 || windows(applied)? != applied {
                return Err(invalid("Invalid managed locale record."));
            }
            Some(applied.to_owned())
        } else {
            None
        };
        if locale.requested.is_none() && managed.is_none() {
            return Ok(Vec::new());
        }
        let current = read_at(&prefix, "user.reg", 16 * 1024 * 1024, crate::core::GAME_DATA_FORBIDDEN)?
            .and_then(|(bytes, _, _)| registry_locale(&bytes));
        if locale.requested.is_none()
            && current
                .as_ref()
                .is_some_and(|value| Some(value) != managed.as_ref())
        {
            check()?;
            fs::remove_file(crate::core::beneath(&prefix).join(marker_name))?;
            prefix.sync_all()?;
            return Ok(Vec::new());
        }
        let target = if let Some(requested) = &locale.requested {
            Some(windows(requested)?)
        } else {
            locale.system()
        };
        let Some(target) = target else {
            return Ok(vec![
                "The system language could not be resolved; the prefix locale was left unchanged.",
            ]);
        };
        if current.as_deref() == Some(target.as_str()) {
            if locale.requested.is_none() {
                check()?;
                fs::remove_file(crate::core::beneath(&prefix).join(marker_name))?;
                prefix.sync_all()?;
            }
            return Ok(Vec::new());
        }
        let mut command = Command::new(plan.root.join("proton"));
        command
            .env_clear()
            .envs(display.iter().map(|(k, v)| (*k, v)))
            .args([
                "run",
                "reg",
                "delete",
                "HKCU\\Control Panel\\International",
                "/f",
            ]);
        plan.environment(&mut command)?;
        locale.apply(&mut command)?;
        command.env("WINEUSERLOCALE", &target);
        if !crate::core_proton::run_locale(command, cancel)? {
            return Ok(vec!["The prefix user locale could not be updated; the game may use its previous language."]);
        }
        check()?;
        if locale.requested.is_some() {
            atomic_at(
                &prefix,
                marker_name,
                &serde_json::to_vec(&json!({"schema":1,"applied":target}))?,
                0o600,
            )?;
        } else {
            check()?;
            fs::remove_file(crate::core::beneath(&prefix).join(marker_name))?;
            prefix.sync_all()?;
        }
        Ok(Vec::new())
    })();
    match result{Ok(warnings)=>Ok(warnings),Err(e)if e.kind()==io::ErrorKind::Interrupted=>Err(e),Err(_)=>Ok(vec!["The managed prefix language could not be synchronized; existing language data was left in place."])}
}
pub(crate) fn sync_unreal(
    prefix: &Path,
    install: &Path,
    title: Option<&str>,
    locale: Option<&str>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Vec<&'static str> {
    let Some(title) =
        title.filter(|s| !s.is_empty() && s.len() <= 8 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    else {
        return Vec::new();
    };
    if !install.join("Engine").is_dir() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let work = (|| -> io::Result<()> {
        use crate::core::{descend_game_data, directory, GAME_DATA_FORBIDDEN};
        let uid = fs::metadata("/proc/self")?.uid();
        let prefix = directory(prefix)?;
        let meta = prefix.metadata()?;
        if meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(invalid("The Proton prefix must be private before updating game language."));
        }
        let users = match descend_game_data(prefix, Path::new("drive_c/users"), uid) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for user in fs::read_dir(crate::core::beneath(&users))?.take(256) {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                return Ok(());
            }
            let user = user?;
            let user = match descend_game_data(
                users.try_clone()?,
                Path::new(&user.file_name()),
                uid,
            ) {
                Ok(dir) => dir,
                Err(_) => continue,
            };
            let microsoft =
                match descend_game_data(user, Path::new("AppData/Local/Microsoft"), uid) {
                    Ok(dir) => dir,
                    Err(_) => continue,
                };
            for product in fs::read_dir(crate::core::beneath(&microsoft))?.take(2048) {
                if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                    return Ok(());
                }
                let product = product?;
                let relative = std::path::PathBuf::from(product.file_name())
                    .join("WinGDK")
                    .join(title)
                    .join("Saved/Config/WinGDK");
                let config = match descend_game_data(microsoft.try_clone()?, &relative, uid) {
                    Ok(dir) => dir,
                    Err(_) => continue,
                };
                let existing = read_at(&config, "Game.ini", 4 * 1024 * 1024, GAME_DATA_FORBIDDEN)?;
                let bytes = existing
                    .as_ref()
                    .map(|(bytes, _, _)| bytes.as_slice())
                    .unwrap_or_default();
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| invalid("The existing game config encoding is unsupported."))?;
                let plan = culture_plan(text, locale);
                if plan.manual && locale.is_some() {
                    if !warnings.contains(&"A manually configured Unreal culture was preserved; the launcher did not replace it."){warnings.push("A manually configured Unreal culture was preserved; the launcher did not replace it.");}
                    continue;
                }
                let mode = existing.as_ref().map(|(_, mode, _)| *mode).unwrap_or(0o644);
                let mode = if plan.managed && locale.is_some() {
                    mode & !0o222
                } else if plan.managed {
                    mode | 0o200
                } else {
                    mode
                };
                if let Some(content) = plan.content {
                    // Do not replace a config that changed while the plan was made.
                    if read_at(&config, "Game.ini", 4 * 1024 * 1024, GAME_DATA_FORBIDDEN)?
                        .as_ref()
                        .map(|(b, _, _)| b.as_slice())
                        .unwrap_or_default()
                        != bytes
                    {
                        return Err(invalid("Game language config changed during preparation."));
                    }
                    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                        return Ok(());
                    }
                    atomic_at(&config, "Game.ini", content.as_bytes(), mode)?;
                } else if plan.managed && locale.is_some() {
                    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                        return Ok(());
                    }
                    use std::os::unix::fs::PermissionsExt;
                    if let Some((_, _, file)) = existing {
                        file.set_permissions(fs::Permissions::from_mode(mode))?;
                    }
                }
            }
        }
        Ok(())
    })();
    if work.is_err() {
        warnings.push("The Unreal language pin could not be synchronized; existing configuration was preserved where possible.");
    }
    warnings
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, crate::play_context::Shared) {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let slot = tempfile::Builder::new()
            .prefix("locale-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let root = slot.path().join("runtime");
        let compat = slot.path().join("compat");
        let home = slot.path().join("home");
        for path in [root.join("files/bin"), compat.join("pfx"), home.clone()] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        fs::write(root.join("proton"),br##"#!/bin/sh
printf '%s|%s|%s|%s\n' "$WINEUSERLOCALE" "${XODUS_PACKAGE_LOCALE-unset}" "${TRACE-unset}" "$SteamGameId" >> "$WINEPREFIX/locale-observed"
printf '%s\n' '[Control Panel\\International]' > "$WINEPREFIX/user.reg"
printf '"LocaleName"="%s"\n' "$WINEUSERLOCALE" >> "$WINEPREFIX/user.reg"
"##).unwrap();
        fs::write(root.join("files/bin/wineserver"), b"#!/bin/sh\nexit 0\n").unwrap();
        for file in [root.join("proton"), root.join("files/bin/wineserver")] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let plan =
            crate::play_context::Shared::capture(&root, &compat, &home, false, "dxgi=n".into())
                .unwrap();
        (slot, plan)
    }
    #[test]
    fn registry_locale_is_scoped_owned_and_manual_changes_are_not_reset() {
        let (_slot, plan) = fixture();
        let prefix = plan.compat.join("pfx");
        fs::write(
            prefix.join("user.reg"),
            "[Control Panel\\\\International]\n\"LocaleName\"=\"en-US\"\n",
        )
        .unwrap();
        let save = prefix.join("save.dat");
        fs::write(&save, b"existing-save").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut locale = Captured::capture("de").unwrap();
        locale.inherited.clear();
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            sync_prefix(&plan, &locale, &[], &cancel)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!prefix.join("locale-observed").exists());
        cancel.store(false, std::sync::atomic::Ordering::Release);
        assert!(sync_prefix(&plan, &locale, &[], &cancel)
            .unwrap()
            .is_empty());
        assert_eq!(
            fs::read_to_string(prefix.join("locale-observed")).unwrap(),
            "de-DE|de|unset|0\n"
        );
        assert!(prefix.join(".nexus-user-locale.json").exists());
        let mut automatic = Captured::capture("").unwrap();
        automatic.inherited.clear();
        automatic
            .inherited
            .insert("LANG".into(), "en_US.UTF-8".into());
        assert!(sync_prefix(&plan, &automatic, &[], &cancel)
            .unwrap()
            .is_empty());
        assert!(!prefix.join(".nexus-user-locale.json").exists());
        assert_eq!(
            registry_locale(&fs::read(prefix.join("user.reg")).unwrap()).as_deref(),
            Some("en-US")
        );
        sync_prefix(&plan, &locale, &[], &cancel).unwrap();
        fs::write(
            prefix.join("user.reg"),
            "[Control Panel\\\\International]\n\"LocaleName\"=\"fr-FR\"\n",
        )
        .unwrap();
        let observed = fs::read(prefix.join("locale-observed")).unwrap();
        assert!(sync_prefix(&plan, &automatic, &[], &cancel)
            .unwrap()
            .is_empty());
        assert_eq!(fs::read(prefix.join("locale-observed")).unwrap(), observed);
        assert_eq!(
            registry_locale(&fs::read(prefix.join("user.reg")).unwrap()).as_deref(),
            Some("fr-FR")
        );
        assert_eq!(fs::read(save).unwrap(), b"existing-save");
    }
    #[test]
    fn unreal_owned_lines_permissions_and_unsafe_targets_are_preserved() {
        use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
        let (slot, plan) = fixture();
        let install = slot.path().join("install");
        fs::create_dir_all(install.join("Engine")).unwrap();
        let prefix = plan.compat.join("pfx");
        let config=prefix.join("drive_c/users/steamuser/AppData/Local/Microsoft/Owned/WinGDK/ABC123/Saved/Config/WinGDK");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&config)
            .unwrap();
        let ini = config.join("Game.ini");
        let original = b"[Other]\nPreserved=trailing space \n";
        fs::write(&ini, original).unwrap();
        fs::set_permissions(&ini, fs::Permissions::from_mode(0o664)).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o775)).unwrap();
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        assert!(sync_unreal(
            &prefix,
            &install,
            Some("ABC123"),
            Some("cs-CZ"),
            Some(&cancelled)
        )
        .is_empty());
        assert_eq!(fs::read(&ini).unwrap(), original);
        assert!(sync_unreal(&prefix, &install, Some("ABC123"), Some("cs-CZ"), None).is_empty());
        assert_eq!(
            fs::metadata(&ini).unwrap().permissions().mode() & 0o777,
            0o444
        );
        let content = fs::read_to_string(&ini).unwrap();
        assert!(content.contains("Preserved=trailing space \n"));
        assert!(content.contains("Culture=cs-CZ"));
        assert!(sync_unreal(&prefix, &install, Some("ABC123"), None, None).is_empty());
        assert_eq!(fs::read(&ini).unwrap(), original);
        assert_eq!(
            fs::metadata(&ini).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(fs::metadata(&config).unwrap().mode() & 0o777, 0o775);
        fs::write(
            &ini,
            b"[Internationalization]\nCulture=fr-FR\n[Other]\nKeep=1\n",
        )
        .unwrap();
        let manual = fs::read(&ini).unwrap();
        assert!(!sync_unreal(&prefix, &install, Some("ABC123"), Some("de-DE"), None).is_empty());
        assert_eq!(fs::read(&ini).unwrap(), manual);
        assert!(ini.is_absolute() && ini.starts_with(slot.path()));
        fs::remove_file(&ini).unwrap();
        let protected = slot.path().join("protected-config");
        fs::write(&protected, b"do-not-replace").unwrap();
        symlink(&protected, &ini).unwrap();
        assert!(!sync_unreal(&prefix, &install, Some("ABC123"), Some("de-DE"), None).is_empty());
        assert!(fs::symlink_metadata(&ini).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(protected).unwrap(), b"do-not-replace");
    }
    #[test]
    fn package_locales_are_manifest_resources_not_a_translation_claim() {
        let slot = tempfile::Builder::new()
            .prefix("locale-manifest-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        fs::write(slot.path().join("MicrosoftGame.config"),r#"<Game><TitleId>ABC123</TitleId><Resources><Resource Language="cs-CZ"/><Resource Language="de"/><Resource Language="x-generate"/></Resources></Game>"#).unwrap();
        fs::write(slot.path().join("AppxManifest.xml"),r#"<Package xmlns="urn:appx"><Resources><Resource Language="cs-CZ"/><Resource Language="zh-Hant"/></Resources></Package>"#).unwrap();
        assert_eq!(
            installed(slot.path()).unwrap(),
            vec!["cs-CZ", "de", "zh-Hant"]
        );
        assert_eq!(title_id(slot.path()).unwrap().as_deref(), Some("ABC123"));
        fs::write(slot.path().join("microsoftgame.CONFIG"), b"<Game/>").unwrap();
        assert!(installed(slot.path()).is_err());
    }
    #[test]
    fn installed_title_accepts_gdk_hex_and_rejects_ambiguous_identity() {
        let slot = tempfile::Builder::new()
            .prefix("xbox-title-manifest-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let file = slot.path().join("MicrosoftGame.Config");
        let title = |xml| {
            fs::write(&file, xml).unwrap();
            title_id(slot.path())
        };
        assert_eq!(title("<Game><TitleId> 0x70A54983 </TitleId></Game>").unwrap().as_deref(), Some("70A54983"));
        assert_eq!(title("<Game><TitleId>0X1ef</TitleId></Game>").unwrap().as_deref(), Some("1ef"));
        assert!(title("<Game><TitleId>0</TitleId></Game>").is_err());
        assert!(title("<Game><TitleId>0x100000000</TitleId></Game>").is_err());
        assert!(title("<Game><TitleId>70A54983<Other/></TitleId></Game>").is_err());
        assert!(title("<Game><TitleId>70A54983</TitleId><TitleId>1</TitleId></Game>").is_err());
        assert_eq!(title("<Game><Other><TitleId>1</TitleId></Other></Game>").unwrap(), None);
    }
    #[test]
    fn cldr_locale_shape_and_owned_culture_match_original_semantics() {
        for (input, expected) in [
            ("de", "de-DE"),
            ("zh-Hant", "zh-TW"),
            ("sr", "sr-Cyrl-RS"),
            ("az-Latn", "az-Latn-AZ"),
            ("iw", "he-IL"),
            ("pl-PL", "pl-PL"),
        ] {
            assert_eq!(windows(input).unwrap(), expected);
        }
        assert!(windows("zh-Hant-CN").is_err());
        assert!(normalize("../../other").is_err());
        let mut locale = Captured::capture("sr-Latn").unwrap();
        locale.inherited.clear();
        let environment = locale.environment().unwrap();
        assert_eq!(environment["WINEUSERLOCALE"], "sr-Latn-RS");
        assert_eq!(environment["LANG"], "sr_RS.UTF-8@latin");
        let manual = "[Internationalization]\nCulture=fr-FR\n[Other]\nSave=keep\n";
        assert!(culture_plan(manual, Some("cs-CZ")).manual);
        assert!(culture_plan(manual, Some("cs-CZ")).content.is_none());
        assert!(culture_plan(&format!("\u{feff}{manual}"), Some("cs-CZ")).manual);
        let base = "[Other]\nSave=keep\n";
        let managed = culture_plan(base, Some("cs-CZ")).content.unwrap();
        assert!(managed.contains("Culture=cs-CZ"));
        assert!(managed.contains(MARKER));
        assert!(!managed.contains(LEGACY_MARKER));
        let legacy = managed.replace(MARKER, LEGACY_MARKER);
        let upgraded = culture_plan(&legacy, Some("fr-FR"));
        assert!(upgraded.managed && !upgraded.manual);
        assert_eq!(upgraded.content.unwrap(), managed.replace("cs-CZ", "fr-FR"));
        assert_eq!(culture_plan(&legacy, None).content.as_deref(), Some(base));
        let changed = culture_plan(&managed, Some("de-DE")).content.unwrap();
        assert!(changed.contains("Culture=de-DE"));
        let cleared = culture_plan(&changed, None).content.unwrap();
        assert_eq!(cleared, base);
        assert!(!culture_plan(base, None).managed);
    }
}
