//! Published metadata discovery only, never an installable payload or approval.
//! Port of the original fixed-repository release/candidate identity checks.
use crate::core::invalid;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io};
pub(crate) const METADATA_LIMIT: u64 = 2 * 1024 * 1024;
#[derive(Clone)]
pub(crate) struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}
pub(crate) struct Release {
    pub family: String,
    pub repository: &'static str,
    pub tag: String,
    pub prerelease: bool,
    pub hint: String,
    pub target: String,
    pub candidate: Asset,
    pub files: Vec<Asset>,
}
pub(crate) struct Published {
    pub tag: String,
    pub candidate_sha256: String,
    pub commit: String,
    pub required_launcher: String,
    pub required_backend: String,
}
pub(crate) fn repository(family: &str) -> io::Result<&'static str> {
    match family {
        "nexus" => Ok("domsvoboda/nexus-runtime"),
        "nexus-cachyos" => Ok("domsvoboda/nexus-runtime-cachyos"),
        _ => Err(invalid("Unknown runtime family")),
    }
}
fn text(value: &Value, pattern: &str, max: usize) -> io::Result<String> {
    let text = value
        .as_str()
        .filter(|s| s.len() <= max && Regex::new(pattern).unwrap().is_match(s))
        .ok_or_else(|| invalid("Invalid published runtime metadata field"))?;
    Ok(text.to_owned())
}
fn hex(value: &Value, len: usize) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn size(value: &Value, max: u64) -> io::Result<u64> {
    value
        .as_u64()
        .filter(|n| *n > 0 && *n <= max)
        .ok_or_else(|| invalid("Invalid runtime asset size"))
}
fn version(value: &Value) -> io::Result<String> {
    let s = text(
        value,
        r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$",
        48,
    )?;
    if s.split('.')
        .any(|p| p.parse::<u32>().map_or(true, |n| n > 999999))
    {
        return Err(invalid("Invalid runtime version requirement"));
    }
    Ok(s)
}
pub(crate) fn version_satisfies(installed: &str, required: &str) -> io::Result<bool> {
    let installed = version(&Value::from(installed))?;
    let required = version(&Value::from(required))?;
    let parts = |v: &str| {
        v.split('.')
            .map(|p| p.parse::<u32>().unwrap())
            .collect::<Vec<_>>()
    };
    Ok(parts(&installed) >= parts(&required))
}

fn depth(value: &Value, n: usize) -> io::Result<()> {
    if n > 32 {
        return Err(invalid("Runtime source graph exceeds its depth limit"));
    }
    match value {
        Value::Array(rows) => {
            for row in rows {
                depth(row, n + 1)?;
            }
        }
        Value::Object(rows) => {
            for row in rows.values() {
                depth(row, n + 1)?;
            }
        }
        _ => (),
    }
    Ok(())
}
pub(crate) fn parse_release(family: &str, prerelease: bool, value: &Value) -> io::Result<Release> {
    let repository = repository(family)?;
    if value["draft"] != false || value["prerelease"].as_bool() != Some(prerelease) {
        return Err(invalid(
            "Runtime release channel differs from the installed selection",
        ));
    }
    let tag = text(&value["tag_name"], r"^[A-Za-z0-9][A-Za-z0-9._-]*$", 128)?;
    let prefix = if family == "nexus" {
        "runtime-"
    } else {
        "runtime-cachyos-"
    };
    if !tag.starts_with(prefix) || tag.contains("..") {
        return Err(invalid("Unexpected runtime release tag"));
    }
    let hints = Regex::new(r"-g([a-f0-9]{8,40})$").unwrap();
    let hint = hints
        .captures(&tag)
        .ok_or_else(|| invalid("Runtime tag must bind a source commit"))?[1]
        .to_owned();
    let target = text(&value["target_commitish"], r"^(main|[a-f0-9]{40})$", 40)?;
    let published = text(
        &value["published_at"],
        r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$",
        40,
    )?;
    chrono::DateTime::parse_from_rfc3339(&published)
        .map_err(|_| invalid("Invalid runtime publication date"))?;
    let rows = value["assets"]
        .as_array()
        .filter(|r| (5..=64).contains(&r.len()))
        .ok_or_else(|| invalid("Expected runtime binary and corresponding-source assets"))?;
    let mut assets = BTreeMap::new();
    for row in rows {
        let name = text(&row["name"], r"^[A-Za-z0-9][A-Za-z0-9._-]*$", 200)?;
        if name.contains("..") || assets.contains_key(&name) {
            return Err(invalid("Duplicate or unsafe runtime release asset"));
        }
        let url = format!("https://github.com/{repository}/releases/download/{tag}/{name}");
        if row["browser_download_url"] != url {
            return Err(invalid(
                "Runtime asset URL differs from its fixed repository and tag",
            ));
        }
        let bytes = size(&row["size"], 32 * 1024 * 1024 * 1024)?;
        assets.insert(
            name.clone(),
            Asset {
                name,
                url,
                size: bytes,
            },
        );
    }
    let asset_prefix = if family == "nexus" {
        "nexus-runtime-"
    } else {
        "nexus-runtime-cachyos-"
    };
    let pattern = Regex::new(&format!(
        r"^{}[0-9][A-Za-z0-9._-]*-g([a-f0-9]{{8,40}})-x86_64\.tar\.xz$",
        regex::escape(asset_prefix)
    ))
    .unwrap();
    let binaries: Vec<_> = assets
        .values()
        .filter(|a| pattern.is_match(&a.name))
        .cloned()
        .collect();
    if binaries.len() != 1 {
        return Err(invalid("Expected one exact x64 family runtime archive"));
    }
    let binary = &binaries[0];
    if pattern.captures(&binary.name).unwrap()[1] != hint {
        return Err(invalid("Runtime archive and tag source commits differ"));
    }
    let base = binary.name.strip_suffix("-x86_64.tar.xz").unwrap();
    let get = |name: &str, max: u64| -> io::Result<Asset> {
        let asset = assets
            .get(name)
            .filter(|a| a.size <= max)
            .ok_or_else(|| invalid("Missing or oversized corresponding runtime asset"))?;
        Ok(asset.clone())
    };
    let candidate = get("candidate.json", METADATA_LIMIT)?;
    let files = vec![
        get(&binary.name, 8 * 1024 * 1024 * 1024)?,
        get(&format!("{base}-x86_64.sha512sum"), 64 * 1024)?,
        get(&format!("{base}-source.tar.xz"), 32 * 1024 * 1024 * 1024)?,
        get(&format!("{base}-source.sha512sum"), 64 * 1024)?,
    ];
    Ok(Release {
        family: family.into(),
        repository,
        tag,
        prerelease,
        hint,
        target,
        candidate,
        files,
    })
}
pub(crate) fn parse_candidate(raw: &[u8], release: &Release) -> io::Result<Published> {
    parse_candidate_mode(raw, release, false)
}
/// Only the explicit local-import entrypoint selects this provenance mode.
pub(crate) fn parse_local_candidate(raw: &[u8], release: &Release) -> io::Result<Published> {
    parse_candidate_mode(raw, release, true)
}
fn parse_candidate_mode(raw: &[u8], release: &Release, local: bool) -> io::Result<Published> {
    if raw.len() as u64 != release.candidate.size || raw.len() as u64 > METADATA_LIMIT {
        return Err(invalid("Runtime candidate size mismatch"));
    }
    let value: Value =
        serde_json::from_slice(raw).map_err(|_| invalid("Invalid runtime candidate UTF-8 JSON"))?;
    if value["schema"] != 1
        || value["kind"] != "runtime"
        || value["repository"] != release.repository
        || value["ref"] != "refs/heads/main"
        || value.get("arch").is_some_and(|v| v != "x64")
    {
        return Err(invalid(
            "Runtime candidate repository, architecture or main identity differs",
        ));
    }
    if !hex(&value["commit"], 40) {
        return Err(invalid("Invalid runtime candidate source commit"));
    }
    let commit = value["commit"].as_str().unwrap();
    if !commit.starts_with(&release.hint) || (release.target != "main" && release.target != commit)
    {
        return Err(invalid(
            "Runtime candidate commit differs from the selected release",
        ));
    }
    if local {
        if value["localBuild"] != true
            || value["diagnosticOnly"] != true
            || value["promotable"] != false
            || value.get("runId").is_some()
        {
            return Err(invalid(
                "Local runtime must be diagnostic, non-promotable and must not claim a CI run",
            ));
        }
        if let Some(id) = value.get("localBuildId") {
            text(id, r"^[A-Za-z0-9][A-Za-z0-9._-]*$", 128)?;
        }
    } else {
        let run = text(&value["runId"], r"^[1-9][0-9]*$", 16)?;
        if run.parse::<u64>().map_or(true, |n| n > 9007199254740991) {
            return Err(invalid("Invalid published runtime CI run identity"));
        }
    }
    let graph = &value["sourceGraph"];
    if !graph.is_object()
        || graph["proton"] != commit
        || !hex(&graph["wine"], 40)
        || !hex(&graph["xgameruntime"], 40)
    {
        return Err(invalid("Runtime candidate source graph mismatch"));
    }
    depth(graph, 0)?;
    let required_launcher = version(&value["requiresLauncherVersion"])?;
    let required_backend = version(&value["requiresBackendVersion"])?;
    let mut expected: BTreeMap<_, _> = release.files.iter().map(|a| (a.name.as_str(), a)).collect();
    let files = value["files"]
        .as_array()
        .filter(|f| f.len() == 4)
        .ok_or_else(|| invalid("Runtime candidate must bind four exact binary/source assets"))?;
    for file in files {
        let name = file["name"]
            .as_str()
            .ok_or_else(|| invalid("Invalid runtime candidate file"))?;
        let asset = expected
            .remove(name)
            .ok_or_else(|| invalid("Unexpected or duplicate runtime candidate file"))?;
        if file["size"].as_u64() != Some(asset.size) || !hex(&file["sha256"], 64) {
            return Err(invalid("Runtime candidate file hash or size differs"));
        }
    }
    let validation = &value["validation"];
    if validation["nativeGateCount"] != 12
        || !hex(&validation["treeSha256"], 64)
        || !hex(&validation["resultsSha256"], 64)
        || !validation["realGameTest"].is_boolean()
        || !validation["stableApproved"].is_boolean()
    {
        return Err(invalid("Invalid published x64 validation metadata"));
    }
    // Requirements are returned, not assumed satisfied by this native SDK. No
    // archive is installed and publisher gate counts are not local test proof.
    Ok(Published {
        tag: release.tag.clone(),
        candidate_sha256: format!("{:x}", Sha256::digest(raw)),
        commit: commit.into(),
        required_launcher,
        required_backend,
    })
}
#[cfg(test)]
#[path = "core_runtime_release_tests.rs"]
pub(crate) mod tests;

fn architecture(value: &Value, family: &str) -> io::Result<u8> {
    let prefix = if family == "nexus" {
        "nexus-runtime-"
    } else {
        "nexus-runtime-cachyos-"
    };
    let tag = value["tag_name"]
        .as_str()
        .ok_or_else(|| invalid("Invalid runtime release tag"))?;
    let mut evidence = std::collections::BTreeSet::new();
    let mut binaries = std::collections::BTreeSet::new();
    let mut ambiguous = false;
    if Regex::new(r"(?i)(?:^|[^a-z0-9])(?:x64|x86_64)(?:$|[^a-z0-9])")
        .unwrap()
        .is_match(tag)
    {
        evidence.insert(0);
    }
    if Regex::new(r"(?i)(?:^|[^a-z0-9])(?:arm64|aarch64)(?:$|[^a-z0-9])")
        .unwrap()
        .is_match(tag)
    {
        evidence.insert(1);
    }
    let binary = Regex::new(&format!(
        r"^{}[0-9][A-Za-z0-9._-]*-g[a-f0-9]{{8,40}}-(x86_64|aarch64)\.tar\.xz$",
        regex::escape(prefix)
    ))
    .unwrap();
    let hint = Regex::new(r"(?i)-(x86_64|aarch64)\.[A-Za-z0-9.]+$").unwrap();
    for row in value["assets"]
        .as_array()
        .ok_or_else(|| invalid("Invalid runtime release assets"))?
    {
        let Some(name) = row["name"].as_str().filter(|n| n.starts_with(prefix)) else {
            continue;
        };
        if let Some(c) = hint.captures(name) {
            evidence.insert(if c[1].eq_ignore_ascii_case("aarch64") {
                1
            } else {
                0
            });
        }
        if let Some(c) = binary.captures(name) {
            let arch = if &c[1] == "aarch64" { 1 } else { 0 };
            binaries.insert(arch);
            evidence.insert(arch);
        } else if name.ends_with(".tar.xz") && !name.ends_with("-source.tar.xz") {
            ambiguous = true;
        }
    }
    if evidence.len() > 1 {
        return Err(invalid(
            "Runtime release contains conflicting architecture evidence",
        ));
    }
    Ok(
        if binaries.len() == 1 && !ambiguous && binaries.contains(&1) {
            1
        } else {
            0
        },
    )
}
pub(crate) fn select_release<'a>(family:&str,prerelease:bool,list:&'a Value)->io::Result<&'a Value> {
    select_for_review(family,prerelease,Some(prerelease),list)
}

pub(crate) fn select_for_review<'a>(family:&str,allow_prerelease:bool,exact:Option<bool>,list:&'a Value)->io::Result<&'a Value> {
    repository(family)?;
    let prefix=if family=="nexus" {"runtime-"} else {"runtime-cachyos-"};
    let rows=list.as_array().filter(|r|r.len()<=100).ok_or_else(||invalid("Invalid runtime release list"))?;
    let mut selected=None;
    for row in rows {
        if row["draft"]==true || (!allow_prerelease && row["prerelease"]==true)
            || exact.zip(row["prerelease"].as_bool()).is_some_and(|(wanted,actual)|wanted!=actual)
            || !row["tag_name"].as_str().is_some_and(|tag|tag.starts_with(prefix))
            || !row["assets"].as_array().is_some_and(|assets|assets.iter().any(|asset|asset["name"]=="candidate.json")) {
            continue;
        }
        // Skip only a coherent opposite architecture. Ambiguous newer metadata
        // stays selectable so verification fails rather than silently downgrading.
        if matches!(architecture(row,family),Ok(1)) {continue;}
        let published=row["published_at"].as_str().and_then(|date|chrono::DateTime::parse_from_rfc3339(date).ok())
            .ok_or_else(||invalid("Invalid runtime publication date"))?;
        if selected.as_ref().is_none_or(|(previous,_)|&published>previous) {selected=Some((published,row));}
    }
    let (_,row)=selected.ok_or_else(||invalid("No published runtime matches this host and release channel"))?;
    architecture(row,family)?;
    Ok(row)
}
