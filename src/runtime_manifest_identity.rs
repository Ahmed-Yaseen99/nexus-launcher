//! Runtime producer build identity: JSON.stringify after removing buildId.
//! Keep this ordered decoder local: other JSON payloads intentionally use the
//! launcher's existing serde_json map behavior.
use crate::core::{beneath, invalid};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

const EXACT: u64 = (1u64 << 53) - 1;
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;

enum Ordered {
    Null,
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    Text(String),
    List(Vec<Self>),
    Object(Vec<(String, Self)>),
}
impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Value;
        impl<'de> Visitor<'de> for Value {
            type Value = Ordered;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a runtime manifest using exact JSON integers")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Ordered, E> {
                Ok(Ordered::Bool(value))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Ordered, E> {
                Ok(Ordered::Text(value.into()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Ordered, E> {
                Ok(Ordered::Text(value))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Ordered, E> {
                if value.unsigned_abs() > EXACT {
                    return Err(E::custom(
                        "Manifest integer exceeds exact JSON identity range",
                    ));
                }
                Ok(Ordered::Signed(value))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Ordered, E> {
                if value > EXACT {
                    return Err(E::custom(
                        "Manifest integer exceeds exact JSON identity range",
                    ));
                }
                Ok(Ordered::Unsigned(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Ordered, A::Error> {
                let mut values = Vec::new();
                while let Some(item) = sequence.next_element()? {
                    values.push(item);
                }
                Ok(Ordered::List(values))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut values = Vec::new();
                let mut seen = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Ordered>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom("Duplicate runtime manifest key"));
                    }
                    values.push((key, value));
                }
                Ok(Ordered::Object(values))
            }
        }
        deserializer.deserialize_any(Value)
    }
}

fn index(key: &str) -> Option<u32> {
    if key.is_empty()
        || key.len() > 10
        || key.len() > 1 && key.starts_with('0')
        || !key.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n != u32::MAX)
}

impl Ordered {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Null => out.write_all(b"null"),
            Self::Bool(v) => serde_json::to_writer(out, v).map_err(Into::into),
            Self::Signed(v) => serde_json::to_writer(out, v).map_err(Into::into),
            Self::Unsigned(v) => serde_json::to_writer(out, v).map_err(Into::into),
            Self::Text(v) => serde_json::to_writer(out, v).map_err(Into::into),
            Self::List(items) => {
                out.write_all(b"[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.write_all(b",")?;
                    }
                    item.write(out)?;
                }
                out.write_all(b"]")
            }
            Self::Object(fields) => {
                let mut indices: Vec<_> = fields
                    .iter()
                    .filter_map(|(key, value)| index(key).map(|n| (n, key, value)))
                    .collect();
                indices.sort_unstable_by_key(|(n, _, _)| *n);
                let ordered = indices
                    .into_iter()
                    .map(|(_, key, value)| (key, value))
                    .chain(
                        fields
                            .iter()
                            .filter(|(key, _)| index(key).is_none())
                            .map(|(key, value)| (key, value)),
                    );
                out.write_all(b"{")?;
                for (i, (key, value)) in ordered.enumerate() {
                    if i > 0 {
                        out.write_all(b",")?;
                    }
                    serde_json::to_writer(&mut *out, key)?;
                    out.write_all(b":")?;
                    value.write(out)?;
                }
                out.write_all(b"}")
            }
        }
    }
}

pub(super) fn validate(raw: &[u8]) -> io::Result<()> {
    let Ordered::Object(mut root) = serde_json::from_slice(raw)? else {
        return Err(invalid("Invalid runtime family manifest"));
    };
    let pos = root
        .iter()
        .position(|(key, _)| key == "buildId")
        .ok_or_else(|| invalid("Missing runtime build identity"))?;
    let (_, Ordered::Text(expected)) = root.remove(pos) else {
        return Err(invalid("Invalid runtime build identity"));
    };
    let mut hash = Sha256::new();
    Ordered::Object(root).write(&mut hash)?;
    if expected != format!("{:x}", hash.finalize()) {
        return Err(invalid(
            "Runtime build identity is not derived from its manifest",
        ));
    }
    Ok(())
}

pub(super) fn verify(root: &File, owner: u32) -> io::Result<()> {
    let path = beneath(root).join("nexus-family.json");
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(super::NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()), // The importer still requires the manifest.
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != owner || info.nlink() != 1 || info.len() > MAX_MANIFEST {
        return Err(invalid("Invalid bounded family manifest"));
    }
    let mut raw = Vec::new();
    file.take(MAX_MANIFEST + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_MANIFEST {
        return Err(invalid("Family manifest exceeds limit"));
    }
    validate(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_manifest_native_hash_preserves_js_key_order_and_exact_numbers() {
        let original = r#"{"z":"ž/😀","nested":{"10":10,"01":null,"x":true,"2":[-4,9007199254740991],"4294967295":false},"a":0}"#;
        let canonical = r#"{"z":"ž/😀","nested":{"2":[-4,9007199254740991],"10":10,"01":null,"x":true,"4294967295":false},"a":0}"#;
        let digest = format!("{:x}", Sha256::digest(canonical.as_bytes()));
        let signed = format!(
            "{},\"buildId\":\"{digest}\"}}",
            &original[..original.len() - 1]
        );
        validate(signed.as_bytes()).unwrap();
        for invalid in [
            signed.replace("9007199254740991", "9007199254740992"),
            signed.replace("\"a\":0", "\"a\":0.0"),
            signed.replace("\"a\":0", "\"a\":0,\"a\":0"),
            signed.replace("😀", "x"),
        ] {
            assert!(validate(invalid.as_bytes()).is_err());
        }
    }
}
