//! Steam binary shortcuts format. Existing fields are parsed for identity only;
//! insertion preserves every original byte, including unknown numeric payloads.
use crate::{core::invalid, game_shortcuts::Launch};
use std::io;
const LIMIT: usize = 32 * 1024 * 1024;
const EMPTY: &[u8] = b"\0shortcuts\0\x08\x08";
#[derive(Clone)]
enum Data {
    Object(Vec<Field>),
    Text(String),
    Number(u32),
}
#[derive(Clone)]
struct Field {
    key: String,
    data: Data,
}
struct Parser<'a> {
    bytes: &'a [u8],
    offset: usize,
    count: usize,
}
impl Parser<'_> {
    fn text(&mut self) -> io::Result<String> {
        let tail = self
            .bytes
            .get(self.offset..)
            .ok_or_else(|| invalid("Truncated Steam shortcuts."))?;
        let length = tail
            .iter()
            .position(|b| *b == 0)
            .filter(|n| *n <= 65536)
            .ok_or_else(|| invalid("Invalid Steam shortcut string."))?;
        let text = std::str::from_utf8(&tail[..length])
            .map_err(|_| invalid("Invalid Steam shortcut encoding."))?
            .to_owned();
        self.offset += length + 1;
        Ok(text)
    }
    fn object(&mut self, depth: usize) -> io::Result<Vec<Field>> {
        if depth > 8 {
            return Err(invalid("Steam shortcuts nesting is too deep."));
        }
        let mut fields = Vec::new();
        loop {
            let kind = *self
                .bytes
                .get(self.offset)
                .ok_or_else(|| invalid("Truncated Steam shortcuts."))?;
            self.offset += 1;
            if kind == 8 {
                return Ok(fields);
            }
            self.count += 1;
            if self.count > 500000 {
                return Err(invalid("Too many Steam shortcut fields."));
            }
            let key = self.text()?;
            let data =
                match kind {
                    0 => Data::Object(self.object(depth + 1)?),
                    1 => Data::Text(self.text()?),
                    2 | 3 | 4 | 6 | 7 | 10 => {
                        let size = if matches!(kind, 7 | 10) { 8 } else { 4 };
                        let data = self
                            .bytes
                            .get(self.offset..self.offset + size)
                            .ok_or_else(|| invalid("Truncated Steam shortcut number."))?;
                        self.offset += size;
                        Data::Number(u32::from_le_bytes(data[..4].try_into().unwrap()))
                    }
                    _ => return Err(invalid(
                        "Unsupported Steam shortcuts format. The original file was not changed.",
                    )),
                };
            fields.push(Field { key, data });
        }
    }
}
fn entries(bytes: &[u8]) -> io::Result<Vec<(String, Vec<Field>)>> {
    if bytes.len() > LIMIT {
        return Err(invalid("Steam shortcuts file is too large."));
    }
    let mut parser = Parser {
        bytes,
        offset: 0,
        count: 0,
    };
    let root = parser.object(0)?;
    if parser.offset != bytes.len() || root.len() != 1 || root[0].key != "shortcuts" {
        return Err(invalid("Invalid Steam shortcuts root."));
    }
    let Data::Object(fields) = root.into_iter().next().unwrap().data else {
        return Err(invalid("Invalid Steam shortcuts root."));
    };
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for field in fields {
        if field.key.is_empty()
            || !field.key.bytes().all(|b| b.is_ascii_digit())
            || !seen.insert(field.key.clone())
        {
            return Err(invalid("Invalid Steam shortcut entry."));
        }
        let Data::Object(children) = field.data else {
            return Err(invalid("Invalid Steam shortcut entry."));
        };
        result.push((field.key, children));
    }
    Ok(result)
}
fn field<'a>(fields: &'a [Field], key: &str) -> Option<&'a Data> {
    fields
        .iter()
        .find(|f| f.key.eq_ignore_ascii_case(key))
        .map(|f| &f.data)
}
fn text<'a>(fields: &'a [Field], key: &str) -> Option<&'a str> {
    match field(fields, key)? {
        Data::Text(text) => Some(text),
        _ => None,
    }
}
fn number(fields: &[Field], key: &str) -> Option<u32> {
    match field(fields, key)? {
        Data::Number(value) => Some(*value),
        _ => None,
    }
}
fn string(out: &mut Vec<u8>, key: &str, value: &str) {
    out.push(1);
    out.extend_from_slice(key.as_bytes());
    out.push(0);
    out.extend_from_slice(value.as_bytes());
    out.push(0);
}
fn integer(out: &mut Vec<u8>, key: &str, value: u32) {
    out.push(2);
    out.extend_from_slice(key.as_bytes());
    out.push(0);
    out.extend_from_slice(&value.to_le_bytes());
}
fn same_words(left: &str, right: &str) -> bool {
    match (
        crate::game_tools::words(left),
        crate::game_tools::words(right),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}
pub(crate) fn find(bytes: &[u8], launch: &Launch) -> io::Result<Vec<u32>> {
    let mut ids = Vec::new();
    for (_, entry) in entries(bytes)? {
        if text(&entry, "Exe").is_some_and(|s| same_words(s, &launch.executable))
            && text(&entry, "LaunchOptions").is_some_and(|s| same_words(s, &launch.options))
        {
            if let Some(id) = number(&entry, "appid").filter(|id| id & 0x80000000 != 0) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    Ok(ids)
}
pub(crate) struct Planned {
    pub bytes: Vec<u8>,
    pub appid: u32,
    pub added: bool,
}
pub(crate) fn plan(original: Option<&[u8]>, launch: &Launch) -> io::Result<Planned> {
    let bytes = original.unwrap_or(EMPTY);
    let parsed = entries(bytes)?;
    for value in [
        &launch.title,
        &launch.executable,
        &launch.options,
        &launch.identity,
        &launch.icon,
    ] {
        if value.contains('\0') || value.len() > 4096 {
            return Err(invalid("Invalid Steam shortcut data."));
        }
    }
    let directory = launch
        .directory
        .to_str()
        .ok_or_else(|| invalid("Invalid Steam launch directory."))?;
    if directory.len() > 4096 {
        return Err(invalid("Invalid Steam launch directory."));
    }
    for (_, entry) in &parsed {
        if text(entry, "Exe") == Some(launch.executable.as_str())
            && text(entry, "LaunchOptions") == Some(launch.options.as_str())
        {
            let appid = number(entry, "appid")
                .filter(|id| id & 0x80000000 != 0)
                .ok_or_else(|| invalid("Invalid existing Steam shortcut ID."))?;
            return Ok(Planned {
                bytes: bytes.to_vec(),
                appid,
                added: false,
            });
        }
    }
    let mut crc = 0xffffffffu32;
    for byte in launch
        .executable
        .bytes()
        .chain(launch.title.bytes())
        .chain(launch.identity.bytes())
    {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb88320 } else { 0 };
        }
    }
    let appid = (crc ^ 0xffffffff) | 0x80000000;
    if parsed
        .iter()
        .any(|(_, entry)| number(entry, "appid") == Some(appid))
    {
        return Err(invalid(
            "Steam shortcut ID collision. No existing entry was changed.",
        ));
    }
    // Gaps and reordering are valid; never parse/rewrite the original again.
    let mut highest = None;
    for (key, _) in &parsed {
        let index = key
            .parse::<u64>()
            .ok()
            .filter(|n| *n < 9007199254740991)
            .ok_or_else(|| invalid("Invalid Steam shortcut index."))?;
        highest = Some(highest.map_or(index, |old: u64| old.max(index)));
    }
    let index = highest.map_or(0, |n| n + 1);
    let mut block = Vec::new();
    block.push(0);
    block.extend_from_slice(index.to_string().as_bytes());
    block.push(0);
    integer(&mut block, "appid", appid);
    string(&mut block, "AppName", &launch.title);
    string(&mut block, "Exe", &launch.executable);
    string(
        &mut block,
        "StartDir",
        &crate::game_shortcuts::steam_argument(directory)?,
    );
    string(&mut block, "icon", &launch.icon);
    string(&mut block, "ShortcutPath", "");
    string(&mut block, "LaunchOptions", &launch.options);
    for (key, value) in [
        ("IsHidden", 0),
        ("AllowDesktopConfig", 1),
        ("AllowOverlay", 1),
        ("OpenVR", 0),
        ("Devkit", 0),
    ] {
        integer(&mut block, key, value);
    }
    string(&mut block, "DevkitGameID", "");
    integer(&mut block, "DevkitOverrideAppID", 0);
    integer(&mut block, "LastPlayTime", 0);
    string(&mut block, "FlatpakAppID", "");
    block.extend_from_slice(b"\0tags\0\x01");
    block.extend_from_slice(b"0\0Nexus Launcher\0\x08\x08");
    let mut updated = Vec::with_capacity(bytes.len() + block.len());
    updated.extend_from_slice(&bytes[..bytes.len() - 2]);
    updated.extend_from_slice(&block);
    updated.extend_from_slice(&bytes[bytes.len() - 2..]);
    entries(&updated)?;
    Ok(Planned {
        bytes: updated,
        appid,
        added: true,
    })
}
pub(crate) fn uri(appid: u32) -> String {
    format!("steam://rungameid/{}", ((appid as u64) << 32) | 0x02000000)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn launch() -> Launch {
        Launch {
            title: "Owned game".into(),
            executable: "\"/bin/sh\"".into(),
            options: "\"/fixture/launch-game\" \"0123456789abcdef\"".into(),
            directory: "/fixture".into(),
            identity: "profile:0123456789abcdef".into(),
            icon: String::new(),
        }
    }
    #[test]
    fn insertion_is_idempotent_and_retains_unknown_existing_payload_bytes() {
        let launch = launch();
        let first = plan(None, &launch).unwrap();
        assert!(first.added);
        assert_eq!(find(&first.bytes, &launch).unwrap(), vec![first.appid]);
        let again = plan(Some(&first.bytes), &launch).unwrap();
        assert!(!again.added);
        assert_eq!(again.bytes, first.bytes);
        let mut existing = EMPTY[..EMPTY.len() - 2].to_vec();
        existing.extend_from_slice(b"\0");
        existing
            .extend_from_slice(b"7\0\x07Unknown64\0\xff\xee\xdd\xcc\xbb\xaa\x99\x88\x08\x08\x08");
        entries(&existing).unwrap();
        let updated = plan(Some(&existing), &launch).unwrap();
        assert!(updated.bytes.starts_with(&existing[..existing.len() - 2]));
        assert_eq!(&updated.bytes[updated.bytes.len() - 2..], b"\x08\x08");
        assert_eq!(find(&updated.bytes, &launch).unwrap(), vec![updated.appid]);
        assert!(entries(b"\0shortcuts\0\x01bad\0unterminated").is_err());
        assert!(uri(first.appid).starts_with("steam://rungameid/"));
    }
}
