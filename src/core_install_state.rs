//! Persist install ownership before transfer and project only verified completions.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::fcntl::OFlag;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::core::{beneath, descend, descend_game_data, invalid, open_windows_package_path, windows_package_entry, GAME_DATA_FORBIDDEN};
use crate::core_entitlements::{market_code, product_id};
use crate::core_package_plan::content_id;

#[path = "core_install_evidence.rs"]
pub(crate) mod evidence;
#[path = "core_msixvc2_receipt.rs"]
mod msixvc2_receipt;

const PREFIX: &str = "rust-install-";
const RECORD_LIMIT: u64 = 16384;
const NAMED_BASE_SCHEMA: u64 = 5;

fn valid_leaf(leaf: &str) -> bool {
    !leaf.is_empty() && leaf.len() <= 64 && leaf.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
}

// The receipt filename continues to hold the immutable task and game ID.
// Only new base receipts can point at a separately chosen directory name.
fn stage_leaf<'a>(id: &'a str, row: &'a Value) -> io::Result<&'a str> {
    if !valid_leaf(id) { return Err(invalid("Invalid install identity")); }
    match row["schema"].as_u64() {
        Some(NAMED_BASE_SCHEMA) if row["kind"].is_null() && row["parentInstall"].is_null() && row["library"].is_object() => {
            row["directoryName"].as_str().filter(|name| crate::domain::util::valid_install_folder_name(name))
                .ok_or_else(|| invalid("Invalid saved installation folder name"))
        }
        Some(1..=4) if row.get("directoryName").is_none() => Ok(id),
        _ => Err(invalid("Invalid saved install version or directory binding")),
    }
}

fn projected_destination(profile: &Path, id: &str, row: &Value) -> io::Result<PathBuf> {
    let leaf = stage_leaf(id, row)?;
    if matches!(row["schema"].as_u64(), Some(3|4|NAMED_BASE_SCHEMA)) {
        let root = row["library"]["path"].as_str().map(Path::new)
            .filter(|p| p.is_absolute() && p.components().all(|c| matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_))))
            .ok_or_else(|| invalid("Invalid saved game-library path"))?;
        Ok(root.join(leaf))
    } else {
        Ok(profile.join("Games").join(leaf))
    }
}

/// Names recorded for inaccessible, failed or hidden installs are still owned.
/// Do not allocate one to another game if its folder is temporarily absent.
pub(crate) fn recorded_destinations(profile: &Path, dir: &File, owner: u32) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for (i, entry) in fs::read_dir(beneath(dir))?.enumerate() {
        if i >= 2048 { return Err(invalid("Too many profile entries")); }
        let name = entry?.file_name();
        let Some((name, id)) = name.to_str().and_then(|s| Some((s, s.strip_prefix(PREFIX)?.strip_suffix(".json")?)))
            .filter(|(_, id)| valid_leaf(id)) else { continue; };
        let row = read_json(dir, name, owner)?;
        if row["state"] != "discarded" {
            paths.push(projected_destination(profile, id, &row)?);
        }
    }
    Ok(paths)
}
fn record_path(dir: &File, leaf: &str) -> std::path::PathBuf { beneath(dir).join(format!("{PREFIX}{leaf}.json")) }

fn regular(dir: &File, name: &str, owner: u32, limit: u64) -> io::Result<File> {
    regular_with_mask(dir, name, owner, limit, 0o022)
}

fn game_file(dir: &File, name: &str, owner: u32, limit: u64) -> io::Result<File> {
    regular_with_mask(dir, name, owner, limit, GAME_DATA_FORBIDDEN)
}

fn regular_with_mask(dir: &File, name: &str, owner: u32, limit: u64, forbidden: u32) -> io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits()).open(beneath(dir).join(name))?;
    let info = file.metadata()?;
    if !info.is_file() || info.nlink() != 1 || info.uid() != owner || info.mode() & forbidden != 0 || info.len() == 0 || info.len() > limit {
        return Err(invalid("Unsafe installation file"));
    }
    Ok(file)
}

fn read_json(dir: &File, name: &str, owner: u32) -> io::Result<Value> {
    let mut text = Vec::new();
    regular(dir,name,owner,RECORD_LIMIT)?.take(RECORD_LIMIT+1).read_to_end(&mut text)?;
    if text.len() as u64 > RECORD_LIMIT { return Err(invalid("Install state is too large")); }
    serde_json::from_slice(&text).map_err(|_| invalid("Invalid install state"))
}

fn attach_install_payload(row: &mut Value, proof: Value) {
    row["installPayload"] = proof;
    if serde_json::to_vec(row).map_or(true, |bytes| bytes.len() as u64 > RECORD_LIMIT) {
        if let Some(row) = row.as_object_mut() { row.remove("installPayload"); }
    }
}

fn save(profile: &File, leaf: &str, record: &Value, new: bool) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(|_| invalid("Invalid install state"))?;
    if bytes.len() as u64 > RECORD_LIMIT { return Err(invalid("Install state is too large")); }
    let mut file = tempfile::NamedTempFile::new_in(beneath(profile))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    let destination = record_path(profile,leaf);
    if new { file.persist_noclobber(destination).map_err(|e|e.error)?; }
    else { file.persist(destination).map_err(|e|e.error)?; }
    profile.sync_all()
}

fn stage(dir: &File, leaf: &str, owner: u32) -> io::Result<File> {
    if !valid_leaf(leaf) { return Err(invalid("Invalid install name")); }
    descend(dir.try_clone()?, &Path::new("Games").join(leaf), Some(owner))
}

fn regular_manifest(dir: &File, names: &[&str], owner: u32, limit: u64) -> io::Result<File> {
    // Keep established spellings fast, even in directories too large to scan.
    for name in names {
        match game_file(dir, name, owner, limit) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => return result,
        }
    }
    let name = windows_package_entry(dir, names[0])?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Installed game manifest is missing"))?;
    game_file(dir, &name, owner, limit)
}

pub(crate) fn verified_game(dir: &File, base: &str, owner: u32) -> io::Result<(String,String)> {
    let mut config = String::new();
    regular_manifest(dir,&["MicrosoftGame.config"],owner,128*1024)?.take(128*1024+1).read_to_string(&mut config)?;
    if config.len() > 128*1024 { return Err(invalid("Game definition is too large")); }
    let parsed = roxmltree::Document::parse(&config).map_err(|_| invalid("Invalid game definition"))?;
    let game = parsed.root_element();
    if game.tag_name().name() != "Game" { return Err(invalid("Invalid game definition")); }
    let mut ids = game.children().filter(|node|node.has_tag_name("StoreId"));
    if ids.next().and_then(|node|node.text()).map(str::trim) != Some(base) || ids.next().is_some() { return Err(invalid("Installed Store ID does not match the selected base game")); }
    let name = game.children().find(|node|node.has_tag_name("Identity")).and_then(|node|node.attribute("Name"))
        .filter(|name| !name.is_empty() && name.len() <= 200 && name.bytes().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch,b'.'|b'-')))
        .ok_or_else(|| invalid("Invalid game package name"))?;
    let entries = game.children().filter(|node|node.has_tag_name("ExecutableList"))
        .flat_map(|node| node.children()).filter(|node|node.has_tag_name("Executable"));
    let mut appx = regular_manifest(dir,&["appxmanifest.xml", "AppxManifest.xml"],owner,1024*1024)?;
    let (executable, require_unique) = match entries.clone().find(|node|node.attribute("TargetDeviceFamily")==Some("PC")) {
        Some(node) => node.attribute("Name").map(|name| (name, false)),
        // The platform may be implicit in a PC package. Confirm it and the
        // same Windows entry point in the desktop manifest; do not infer an
        // entry point from the filesystem or use an explicit non-PC entry.
        None => desktop_default_executable(&mut appx, name, game, entries.filter(|node| {
            node.attribute("TargetDeviceFamily").is_none()
                && matches!(node.attribute("IsDevOnly").map(str::trim), None | Some("false" | "0"))
        }))?,
    }.filter(|(name, _)| name.len() <= 240 && name.is_ascii() && name.to_ascii_lowercase().ends_with(".exe"))
        .ok_or_else(||invalid("Installed PC executable is missing"))?;
    let (path, mut binary) = open_windows_package_path(dir, executable, owner, require_unique,
        |parent, leaf| game_file(parent, leaf, owner, 16*1024*1024*1024))?;
    let mut header = [0;2];
    binary.read_exact(&mut header)?;
    if &header != b"MZ" { verify_encrypted_entry(dir, &mut binary, &path, owner)?; }
    Ok((name.into(),path))
}

const APPX_NS: &str = "http://schemas.microsoft.com/appx/manifest/foundation/windows10";
const APPX_UAP: &str = "http://schemas.microsoft.com/appx/manifest/uap/windows10";

fn desktop_default_executable<'a, 'input: 'a>(appx: &mut File, identity: &str,
    game: roxmltree::Node<'_, '_>, entries: impl Iterator<Item = roxmltree::Node<'a, 'input>>,
) -> io::Result<Option<(&'a str, bool)>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut xml = String::new();
    appx.take(LIMIT + 1).read_to_string(&mut xml)?;
    if xml.len() as u64 > LIMIT { return Err(invalid("App package manifest is too large")); }
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid("Invalid app package manifest"))?;
    let pkg = doc.root_element();
    if !pkg.has_tag_name((APPX_NS, "Package"))
        || pkg.children().find(|n| n.has_tag_name((APPX_NS, "Identity"))).and_then(|n| n.attribute("Name")) != Some(identity)
        || !pkg.children().filter(|n| n.has_tag_name((APPX_NS, "Dependencies"))).flat_map(|n| n.children())
            .any(|n| n.has_tag_name((APPX_NS, "TargetDeviceFamily")) && n.attribute("Name") == Some("Windows.Desktop")) {
        return Ok(None);
    }
    let app_nodes: Vec<_> = pkg.children().filter(|n| n.has_tag_name((APPX_NS, "Applications"))).flat_map(|n| n.children())
        .filter(|n| n.has_tag_name((APPX_NS, "Application"))).collect();
    let apps: std::collections::HashSet<_> = app_nodes.iter().filter_map(|n| n.attribute("Executable"))
        .filter(|name| name.len() <= 240).map(|name| name.replace('\\', "/")).collect();
    let entries: Vec<_> = entries.filter_map(|node| {
        let name = node.attribute("Name").filter(|name| name.len() <= 240)?;
        Some((node, name, name.replace('\\', "/")))
    }).collect();
    let folded_paths = || apps.iter().map(|name| name.to_ascii_lowercase()).collect::<std::collections::HashSet<_>>();
    let exact: Vec<_> = entries.iter().filter(|(_, _, path)| apps.contains(path)).collect();
    if let Some((_, selected, path)) = exact.first() {
        if exact.iter().all(|(_, _, other)| other == path) {
            return Ok(Some((*selected, false)));
        }
        // A folded-only match must not silently disappear from the new
        // multi-app proof. Leave the established single-exact lane unchanged.
        let folded = folded_paths();
        if exact.len() > 64 || entries.iter().any(|(_, _, path)| {
            !apps.contains(path) && folded.contains(&path.to_ascii_lowercase())
        }) { return Ok(None); }
        return Ok(desktop_named_default(game, pkg, &app_nodes, &exact).map(|path| (path, true)));
    }
    let folded = folded_paths();
    let mut matching = entries.iter().filter(|(_, _, path)| folded.contains(&path.to_ascii_lowercase()));
    let Some((_, selected, path)) = matching.next() else { return Ok(None); };
    // On Linux, differently cased declarations can name distinct existing
    // files. Require a unique physical path when accepting their equivalence.
    Ok(matching.all(|(_, _, other)| path.eq_ignore_ascii_case(other)).then_some((*selected, true)))
}

/// A package may declare separately named alternate desktop applications.
/// Require both manifests to identify the same default and each alternative;
/// neither document order nor the files available on disk decide which to run.
fn desktop_named_default<'a>(
    game: roxmltree::Node<'_, '_>, pkg: roxmltree::Node<'_, '_>, apps: &[roxmltree::Node<'_, '_>],
    exact: &[&(roxmltree::Node<'a, '_>, &'a str, String)],
) -> Option<&'a str> {
    let mut visuals = game.children().filter(|n| n.has_tag_name("ShellVisuals"));
    let default = visuals.next()?.attribute("DefaultDisplayName")?;
    if default.trim().is_empty() || visuals.next().is_some() { return None; }
    let mut package_names = pkg.children().filter(|n| n.has_tag_name((APPX_NS, "Properties")))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name((APPX_NS, "DisplayName"))));
    let mut name_nodes = package_names.next()?.children();
    if name_nodes.next().filter(|n| n.is_text()).and_then(|n| n.text()) != Some(default)
        || name_nodes.next().is_some() || package_names.next().is_some() { return None; }

    let mut primary = None;
    let mut ids = std::collections::HashSet::new();
    let mut paths = std::collections::HashSet::new();
    for (entry, name, path) in exact.iter().copied() {
        let id = entry.attribute("Id").filter(|id| !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))?;
        if !ids.insert(id.to_ascii_lowercase()) || !paths.insert(path.to_ascii_lowercase()) { return None; }
        let mut matches = apps.iter().filter(|app| app.attribute("Id").is_some_and(|s| s.eq_ignore_ascii_case(id)));
        let app = matches.next()?;
        if matches.next().is_some() || app.attribute("Id") != Some(id)
            || app.attribute("EntryPoint") != Some("Windows.FullTrustApplication")
            || app.attribute("Executable")?.replace('\\', "/") != *path { return None; }
        let mut visuals = app.children().filter(|n| n.has_tag_name((APPX_UAP, "VisualElements")));
        let display = visuals.next()?.attribute("DisplayName")?;
        if visuals.next().is_some() { return None; }
        match entry.attribute("OverrideDisplayName") {
            None if display == default && primary.is_none() => primary = Some(*name),
            Some(alt) if !alt.trim().is_empty() && alt != default && display == alt => (),
            _ => return None,
        }
    }
    primary
}

fn equivalent_package_path(left: &str, right: &str) -> bool {
    let separator = |c| if c == b'\\' { b'/' } else { c };
    left.bytes().map(separator).eq(right.bytes().map(separator))
}

// Xodus materializes some executables as encrypted XVC payloads. Use the
// native extraction checkpoint rather than requiring a plaintext PE header.
fn verify_encrypted_entry(dir: &File, binary: &mut File, path: &str, owner: u32) -> io::Result<()> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let invalid_entry = || invalid("Encrypted game executable has no matching native checkpoint");
    game_file(dir, ".xodus-streaming.msixvc", owner, u64::MAX)?;
    let mut journal = Vec::new();
    regular(dir, ".nexus-streaming-v1.jsonl", owner, LIMIT)?.take(LIMIT + 1).read_to_end(&mut journal)?;
    if journal.len() as u64 > LIMIT { return Err(invalid_entry()); }
    let size = binary.metadata()?.len();
    let mut checkpoint = None;
    for line in journal.split(|ch| *ch == b'\n').filter(|line| !line.is_empty()) {
        if line.len() > 4096 { return Err(invalid_entry()); }
        let row: Value = serde_json::from_slice(line).map_err(|_| invalid_entry())?;
        if row["schema"] != 1 { return Err(invalid_entry()); }
        // The SDK journal describes the extracted file, not the manifest
        // spelling. Match the opened path exactly except for separators.
        if row["file"].as_str().is_some_and(|name| equivalent_package_path(name, path)) {
            checkpoint = Some(row["checkpoint"].clone());
        }
    }
    let checkpoint = checkpoint.ok_or_else(invalid_entry)?;
    // Native checkpoints count logical bytes, while encrypted files retain an
    // entire final XTS page. Hash the logical tail, not the padded file tail.
    let offset = checkpoint["offset"].as_u64().filter(|offset| *offset > 0 && *offset <= size
        && offset.div_ceil(4096) * 4096 == size).ok_or_else(invalid_entry)?;
    let start = offset.saturating_sub(65_536);
    let mut tail = vec![0; (offset - start) as usize];
    binary.seek(SeekFrom::Start(start))?;
    binary.read_exact(&mut tail)?;
    let digest = format!("{:x}", Sha256::digest(&tail));
    if checkpoint["tailSha256"].as_str() == Some(digest.as_str()) { Ok(()) } else { Err(invalid_entry()) }
}

fn bind_license_account(row:&mut Value,account:&str)->io::Result<()> {
    let value=Value::from(account);
    if crate::core_saved_accounts::license_account(&value).is_none() {return Err(invalid("Invalid Store account binding"));}
    row["licenseAccount"]=value;
    Ok(())
}

pub(crate) struct Receipt<'a> { profile: &'a File, owner: u32, leaf: String, row: Value, recovered: bool, fresh_evidence: bool }

impl<'a> Receipt<'a> {
    pub(crate) fn begin(profile: &'a File, owner: u32, leaf: &str, offer: &str, base: &str,
        content: &str, market: &str, title: &str) -> io::Result<Self> {
        if !product_id(offer) || !product_id(base) || !content_id(content) || !market_code(market)
            || title.is_empty() || title.len() > 500 || title.chars().any(char::is_control) {
            return Err(invalid("Invalid install identity"));
        }
        Self::begin_in(profile,owner,leaf,offer,base,content,market,title,Value::Null)
    }

    pub(crate) fn begin_in(profile: &'a File,owner:u32,leaf:&str,offer:&str,base:&str,content:&str,market:&str,title:&str,library:Value)->io::Result<Self> {
        Self::begin_bound_in(profile,owner,leaf,offer,base,content,market,title,library,None)
    }

    pub(crate) fn begin_bound_in(profile: &'a File,owner:u32,leaf:&str,offer:&str,base:&str,content:&str,market:&str,title:&str,
        library:Value,account:Option<&str>)->io::Result<Self> {
        Self::begin_base(profile, owner, leaf, offer, base, content, market, title, library, account, None, &[])
    }

    pub(crate) fn begin_named(
        profile: &'a File, owner: u32, id: &str, offer: &str, base: &str, content: &str,
        market: &str, title: &str, library: &crate::core_game_libraries::Location, directory_name: &str,
        stage: &File, account: &str, addons: &[crate::core_content_install::Addon],
    ) -> io::Result<Self> {
        Self::begin_base(profile, owner, id, offer, base, content, market, title, library.binding()?,
            Some(account), Some((directory_name, stage)), addons)
    }

    fn begin_base(
        profile: &'a File, owner: u32, id: &str, offer: &str, base: &str, content: &str,
        market: &str, title: &str, library: Value, account: Option<&str>,
        claimed: Option<(&str, &File)>, addons: &[crate::core_content_install::Addon],
    ) -> io::Result<Self> {
        if !valid_leaf(id)||!product_id(offer)||!product_id(base)||!content_id(content)||!market_code(market)||title.is_empty()||title.len()>500||title.chars().any(char::is_control) || addons.len() > 32 {
            return Err(invalid("Invalid install identity"));
        }
        let schema = if claimed.is_some() { NAMED_BASE_SCHEMA } else if library.is_null() { 2 } else { 3 };
        let mut row = json!({"schema":schema,"base":base,"offer":offer,"content":content,"market":market,
            "title":title,"library":library,"state":"prepared"});
        if let Some((leaf, _)) = claimed { row["directoryName"] = leaf.into(); }
        let root = crate::core_game_libraries::recorded(&fs::read_link(beneath(profile))?, profile, owner, &row["library"])?;
        let leaf = stage_leaf(id, &row)?;
        let stage = descend(root.dir, Path::new(leaf), Some(owner))?;
        let info = stage.metadata()?;
        if let Some((_, original)) = claimed {
            let original = original.metadata()?;
            if (info.dev(), info.ino()) != (original.dev(), original.ino()) || fs::read_link(beneath(&stage))? != root.path.join(leaf) {
                return Err(invalid("The claimed installation folder changed"));
            }
            row["selectedAddons"] = addons.iter().map(|addon| addon.json()).collect::<Vec<_>>().into();
        }
        row["device"] = info.dev().into();
        row["inode"] = info.ino().into();
        if let Some(account) = account { bind_license_account(&mut row, account)?; }
        save(profile, id, &row, true)?;
        Ok(Self { profile,owner,leaf:id.into(),row,recovered:false,fresh_evidence:false })
    }

    pub(crate) fn begin_content(profile:&'a File,owner:u32,leaf:&str,parent:&str,metadata:&Value,market:&str,library:Value)->io::Result<Self> {
        let (base_row, parent_stage)=parent_game(profile,owner,parent)?;
        let offer=metadata["productId"].as_str().filter(|s|product_id(s)).ok_or_else(||invalid("Invalid add-on identity"))?;
        let content=metadata["contentId"].as_str().filter(|s|content_id(s)).ok_or_else(||invalid("Invalid content package"))?;
        let title=metadata["title"].as_str().filter(|s|!s.is_empty()&&s.len()<=500&&!s.chars().any(char::is_control)).ok_or_else(||invalid("Invalid content title"))?;
        let family=metadata["packageFamilyName"].as_str().filter(|s|s.len()<=200&&!s.is_empty()&&s.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'.'|b'-'))).ok_or_else(||invalid("Invalid content package family"))?;
        if !valid_leaf(leaf)||!market_code(market)||metadata["parentProductId"]!=base_row["base"]||metadata["installable"]!=true{return Err(invalid("Invalid parent-bound content"));}
        let root=crate::core_game_libraries::recorded(&fs::read_link(beneath(profile))?,profile,owner,&library)?;
        let parent_root=crate::core_game_libraries::recorded(&fs::read_link(beneath(profile))?,profile,owner,&base_row["library"])?;
        let a=root.dir.metadata()?;let b=parent_root.dir.metadata()?;
        if (a.dev(),a.ino())!=(b.dev(),b.ino())||leaf==parent{return Err(invalid("Content must use a separate folder in the parent's library"));}
        let info=descend(root.dir,Path::new(leaf),Some(owner))?.metadata()?;
        let parent_info=parent_stage.metadata()?;
        if (info.dev(), info.ino()) == (parent_info.dev(), parent_info.ino()) {
            return Err(invalid("Content must use a separate folder from its parent"));
        }
        let row=json!({"schema":4,"kind":"content","parentInstall":parent,"family":family,"base":base_row["base"],"offer":offer,"content":content,"market":market,"title":title,"device":info.dev(),"inode":info.ino(),"library":library,"state":"prepared"});
        save(profile,leaf,&row,true)?;Ok(Self{profile,owner,leaf:leaf.into(),row,recovered:false,fresh_evidence:false})
    }

    pub(crate) fn recover(profile: &'a File, owner: u32, leaf: &str, offer: &str, base: &str,
        content: &str, market: &str) -> io::Result<Self> {
        if !valid_leaf(leaf) { return Err(invalid("Invalid install name")); }
        let row = read_json(profile, &format!("{PREFIX}{leaf}.json"), owner)?;
        if !matches!(row["schema"].as_u64(),Some(2|3|4|NAMED_BASE_SCHEMA)) || row["state"] != "prepared" || row["offer"].as_str() != Some(offer)
            || row["base"].as_str() != Some(base) || row["content"].as_str() != Some(content)
            || row["market"].as_str() != Some(market) {
            return Err(invalid("The saved install no longer matches the selected package"));
        }
        let stage=checked_stage(profile, owner, leaf, &row)?;
        if row["adoptedLegacy"]==true {crate::core::game_removal::verify_legacy_checkpoint_tree(&stage,owner)?;}
        Ok(Self { profile, owner, leaf: leaf.into(), row, recovered: true, fresh_evidence: false })
    }

    pub(crate) fn bind_resumed_account(mut self,account:&str)->io::Result<Self> {
        if !self.recovered || self.row["kind"]=="content" {return Err(invalid("Invalid base installation resume"));}
        // Like a fresh install, a resumed transfer uses its own verified
        // Store account. Publish that account only on successful completion.
        bind_license_account(&mut self.row,account)?;
        Ok(self)
    }

    pub(crate) fn location(&self)->io::Result<crate::core_game_libraries::Location> {
        crate::core_game_libraries::recorded(&fs::read_link(beneath(self.profile))?,self.profile,self.owner,&self.row["library"])
    }

    pub(crate) fn streaming_destination(&self) -> io::Result<PathBuf> {
        let stage = checked_stage(self.profile, self.owner, &self.leaf, &self.row)?;
        let path = self.location()?.path.join(stage_leaf(&self.leaf, &self.row)?);
        if self.uses_named_destination() && fs::read_link(beneath(&stage))? != path {
            return Err(invalid("The install directory changed"));
        }
        Ok(path)
    }

    pub(crate) fn uses_named_destination(&self) -> bool { self.row["schema"] == NAMED_BASE_SCHEMA }

    pub(crate) fn arm_spawn_destination(&self, command: &mut std::process::Command) -> io::Result<()> {
        if !self.uses_named_destination() { return Ok(()); }
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        let stage = checked_stage(self.profile, self.owner, &self.leaf, &self.row)?;
        let saved = self.location()?.path.join(stage_leaf(&self.leaf, &self.row)?);
        let args: Vec<_> = command.get_args().collect();
        let relative_output = matches!(args.as_slice(), [store, portable, profile, _, subcommand, offer, output, ..]
            if *store == "--credential-store" && *portable == "portable" && *profile == "--profile"
                && *subcommand == "streaming" && self.row["offer"].as_str().is_some_and(|id| *offer == id) && *output == ".");
        if fs::read_link(beneath(&stage))? != saved || command.get_current_dir() != Some(saved.as_path()) || !relative_output {
            return Err(invalid("The installation command no longer matches the saved folder"));
        }
        // PIN the CWD after the standard Command chdir. The streaming backend
        // uses the relative output, including its later journal opens. No FD
        // is leaked across exec (File is CLOEXEC); CWD keeps the inode alive.
        // SAFETY: executes in the forked child; only fchdir and OS errno access.
        unsafe { command.pre_exec(move || {
            if nix::libc::fchdir(stage.as_raw_fd()) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        }) };
        Ok(())
    }

    /// Arm only in the new-stage path, before the pinned SDK starts writing.
    pub(crate) fn with_fresh_evidence(mut self) -> Self {
        self.fresh_evidence = !self.recovered && self.row["kind"]!="content"
            && checked_stage(self.profile,self.owner,&self.leaf,&self.row)
                .and_then(|stage|fs::read_dir(beneath(&stage)))
                .is_ok_and(|mut entries|entries.next().is_none());
        self
    }

    /// Caller passes output only after observing a successful child OS exit.
    pub(crate) fn finish(mut self, stdout: &[u8]) -> io::Result<u64> {
        let mut progress = None;
        let mut last = None;
        for line in stdout.split(|b| *b==b'\n').filter_map(|line|line.strip_prefix(b"NEXUS_PROGRESS ")) {
            if line.len() > 4096 { return Err(invalid("Oversized native progress record")); }
            let frame:Value = serde_json::from_slice(line).map_err(|_|invalid("Invalid native progress record"))?;
            let seq = frame["sequence"].as_u64().ok_or_else(||invalid("Invalid native progress sequence"))?;
            if frame["schema"] != 1 || frame["event"] != "progress" || last.is_some_and(|n|seq<=n) { return Err(invalid("Invalid native progress order")); }
            last=Some(seq); progress=Some(frame);
        }
        let final_frame = progress.filter(|frame|frame["phase"]=="complete").ok_or_else(||invalid("No completed native transfer"))?;
        let bytes = final_frame["completedBytes"].as_u64().filter(|bytes| *bytes > 0
            || (self.recovered && final_frame["totalBytes"].as_u64() == Some(0)))
            .ok_or_else(||invalid("No completed bytes"))?;
        let stage=checked_stage(self.profile,self.owner,&self.leaf,&self.row)?;
        let base = self.row["base"].as_str().ok_or_else(||invalid("Invalid base ID"))?;
        let proof = if final_frame["installFormat"] == "MSIXVC2" {
            if !self.uses_named_destination() || !self.fresh_evidence || self.recovered
                || self.row["selectedAddons"].as_array().is_none_or(|rows| !rows.is_empty())
                || final_frame["launchAvailable"] != false || final_frame["totalBytes"].as_u64() != Some(bytes)
            {
                return Err(invalid("MSIXVC2 requires a fresh standalone installation without launch"));
            }
            let content = self.row["content"].as_str().ok_or_else(|| invalid("Invalid content ID"))?;
            let digest = msixvc2_receipt::verified(&stage, self.owner, base, content)?;
            self.row["installFormat"] = "MSIXVC2".into();
            self.row["msixvc2ReceiptSha256"] = digest.into();
            if let Some(logical) = final_frame["declaredLogicalBytes"].as_u64().filter(|n| *n <= (1_u64 << 53) - 1) {
                self.row["declaredLogicalBytes"] = logical.into();
            }
            None
        } else if self.row["kind"]=="content" {
            verify_content(self.profile,self.owner,&stage,&self.row)?;
            None
        } else {
            let (_,executable)=verified_game(&stage,base,self.owner)?;
            // Optional read-only evidence never makes a verified successful
            // install fail and is never retroactively attached to old data.
            self.fresh_evidence.then(||evidence::capture(&stage,self.owner,&executable).ok()).flatten()
        };
        self.row["state"]="complete".into(); self.row["bytes"]=bytes.into();
        self.row["recovered"] = self.recovered.into();
        if let Some(proof)=proof {attach_install_payload(&mut self.row, proof);}
        save(self.profile,&self.leaf,&self.row,false)?;
        Ok(bytes)
    }
}

pub(crate) fn has_update_container(path: &Path, owner: u32) -> io::Result<bool> {
    let dir = crate::core::directory(path)?;
    match game_file(&dir, ".xodus-streaming.msixvc", owner, u64::MAX) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) fn update_target(profile: &Path, dir: &File, owner: u32, id: &str) -> io::Result<Value> {
    if !valid_leaf(id) { return Err(invalid("Invalid saved game id")); }
    let row = read_json(dir, &format!("{PREFIX}{id}.json"), owner)?;
    if row["installFormat"] == "MSIXVC2" { return Err(invalid("Updating an MSIXVC2 installation is not supported")); }
    if row["state"] != "complete" || row["kind"] == "content" || !matches!(row["schema"].as_u64(), Some(1|2|3|NAMED_BASE_SCHEMA)) { return Err(invalid("No complete saved installation to update")); }
    let stage = checked_stage(dir, owner, id, &row)?;
    let library = crate::core_game_libraries::recorded(profile, dir, owner, &row["library"])?;
    let path = library.path.join(stage_leaf(id, &row)?);
    if fs::read_link(beneath(&stage))? != path { return Err(invalid("The saved game folder changed")); }
    Ok(json!({"id":id,"title":row["title"],"path":path,"storeId":row["base"],"offerProductId":row["offer"],"library":row["library"]}))
}

pub(crate) fn parent_game(profile:&File,owner:u32,leaf:&str)->io::Result<(Value,File)> {
    if !valid_leaf(leaf){return Err(invalid("Invalid parent installation"));}
    let row=read_json(profile,&format!("{PREFIX}{leaf}.json"),owner)?;
    if row["kind"]=="content"||row["state"]!="complete"||!matches!(row["schema"].as_u64(),Some(1|2|3|NAMED_BASE_SCHEMA)){return Err(invalid("The parent game is not completely installed"));}
    let base=row["base"].as_str().filter(|s|product_id(s)).ok_or_else(||invalid("Invalid parent game"))?;
    let dir=checked_stage(profile,owner,leaf,&row)?;verified_game(&dir,base,owner)?;Ok((row,dir))
}
fn verify_content(profile:&File,owner:u32,stage:&File,row:&Value)->io::Result<Value> {
    if row["schema"]!=4||row["kind"]!="content"{return Err(invalid("Invalid managed content receipt"));}
    let parent=row["parentInstall"].as_str().ok_or_else(||invalid("Missing content parent"))?;
    let (base,parent_dir)=parent_game(profile,owner,parent)?;
    if base["base"]!=row["base"]{return Err(invalid("Content parent identity changed"));}
    crate::core_content_files::verify(&parent_dir,stage,owner,row["base"].as_str().ok_or_else(||invalid("Invalid base"))?,row["offer"].as_str().ok_or_else(||invalid("Invalid add-on"))?,row["family"].as_str().ok_or_else(||invalid("Invalid content family"))?)
}
fn content_entries(profile:&Path,dir:&File,owner:u32,parent:&str)->io::Result<Vec<(PathBuf,String)>> {
    parent_game(dir,owner,parent)?;let mut roots=Vec::new();
    for (i,entry) in fs::read_dir(beneath(dir))?.enumerate(){
        if i>=2048{return Err(invalid("Too many profile entries"));}let entry=entry?;let name=entry.file_name();
        let Some((name,leaf))=name.to_str().and_then(|s|Some((s,s.strip_prefix(PREFIX)?.strip_suffix(".json")?))).filter(|(_,s)|valid_leaf(s))else{continue};
        let row=read_json(dir,name,owner)?;
        if row["kind"]!="content"||row["parentInstall"]!=parent||row["state"]!="complete"{continue;}
        let stage=checked_stage(dir,owner,leaf,&row)?;verify_content(dir,owner,&stage,&row)?;
        let root=crate::core_game_libraries::recorded(profile,dir,owner,&row["library"])?;
        let path=root.path.join(leaf);let _=path.to_str().filter(|s|s.len()+2<260&&!s.contains(';')&&!s.chars().any(char::is_control)).ok_or_else(||invalid("Content path exceeds runtime limits"))?;
        let product=row["offer"].as_str().filter(|p|product_id(p)).ok_or_else(||invalid("Invalid installed add-on product"))?;roots.push((path,product.to_owned()));
        if roots.len()>128||roots.iter().map(|(path,_)|path.as_os_str().len()+2).sum::<usize>()+roots.len()>16000{return Err(invalid("Content roots exceed runtime limits"));}
    }
    Ok(roots)
}

pub(crate) fn content_roots(profile:&Path,dir:&File,owner:u32,parent:&str)->io::Result<(Vec<String>,Vec<PathBuf>)>{
    Ok(content_entries(profile,dir,owner,parent)?.into_iter().map(|(path,_)|(format!("Z:{}",path.to_str().unwrap().replace('/',"\\")),path)).unzip())
}
pub(crate) fn content_products(profile:&Path,dir:&File,owner:u32,parent:&str)->io::Result<Vec<String>>{Ok(content_entries(profile,dir,owner,parent)?.into_iter().map(|(_,id)|id).collect())}

fn checked_stage(profile: &File, owner: u32, id: &str, row: &Value) -> io::Result<File> {
    let leaf = stage_leaf(id, row)?;
    let location=crate::core_game_libraries::recorded(&fs::read_link(beneath(profile))?,profile,owner,&row["library"])?;
    // An active transfer/checkpoint is launcher-controlled. A completed game
    // tree is ordinary library data, still tied to its exact recorded inode.
    let dir = if row["state"] == "complete" {
        descend_game_data(location.dir.try_clone()?, Path::new(leaf), owner)?
    } else {
        descend(location.dir.try_clone()?, Path::new(leaf), Some(owner))?
    };
    let info = dir.metadata()?;
    let root_device = location.dir.metadata()?.dev();
    let library_remounted = row["library"].is_object() && row["library"]["device"].as_u64() != Some(root_device);
    // The marker verified the original library mount, not arbitrary mounts
    // below it. Only accept a renumbered child on that same current mount.
    let device_matches = if library_remounted {
        location.marker.is_some() && row["device"].as_u64().is_some()
            && row["device"] == row["library"]["device"]
            && info.dev() == root_device && evidence::mount_id(&dir)? == evidence::mount_id(&location.dir)?
    } else {
        row["device"].as_u64() == Some(info.dev())
    };
    if row["inode"].as_u64() != Some(info.ino()) || !device_matches {
        return Err(invalid("The install directory was replaced"));
    }
    if (row["schema"] == NAMED_BASE_SCHEMA || library_remounted)
        && fs::read_link(beneath(&dir))? != location.path.join(leaf) {
        return Err(invalid("The install directory changed"));
    }
    Ok(dir)
}

fn resumable(dir: &File, owner: u32, leaf: &str, row: &Value) -> bool {
    matches!(row["schema"].as_u64(),Some(2|3|4|NAMED_BASE_SCHEMA)) && row["state"] == "prepared"
        && checked_stage(dir, owner, leaf, row).and_then(|stage| regular(&stage, ".nexus-streaming-v1.jsonl", owner, 16 * 1024 * 1024)).is_ok()
}

/// Stable version of one receipt instance; a retry's atomic replacement is new.
pub(crate) fn receipt_version(profile:&File,owner:u32,leaf:&str)->io::Result<String>{
    if !valid_leaf(leaf){return Err(invalid("Invalid queue identity"));}
    let file=regular(profile,&format!("{PREFIX}{leaf}.json"),owner,RECORD_LIMIT)?;let m=file.metadata()?;
    Ok(format!("{}:{}:{}:{}:{}:{}:{}",m.dev(),m.ino(),m.ctime(),m.ctime_nsec(),m.mtime(),m.mtime_nsec(),m.len()))
}

/// A receipt is sufficient for browsing a partial stage, not for executing it.
pub(crate) fn folder(profile:&Path,leaf:&str)->io::Result<(std::path::PathBuf,File)>{
    if !valid_leaf(leaf){return Err(invalid("Invalid download identity"));}
    let owner=fs::metadata("/proc/self")?.uid();let dir=crate::core::profile_directory(profile,owner)?;
    let row=read_json(&dir,&format!("{PREFIX}{leaf}.json"),owner)?;
    if !matches!(row["schema"].as_u64(),Some(1|2|3|4|NAMED_BASE_SCHEMA))||!matches!(row["state"].as_str(),Some("prepared"|"complete")){return Err(invalid("No owned installation folder is recorded"));}
    let stage=checked_stage(&dir,owner,leaf,&row)?;let path=fs::read_link(beneath(&stage))?;Ok((path,stage))
}

/// Launch only a completed base receipt and keep the spelling that existing
/// library bindings project, even on a case-insensitive volume.
pub(crate) fn complete_folder(profile: &Path, id: &str) -> io::Result<(PathBuf,File)> {
    if !valid_leaf(id) { return Err(invalid("Invalid game identity")); }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile,owner)?;
    let row = read_json(&dir,&format!("{PREFIX}{id}.json"),owner)?;
    if row["installFormat"] == "MSIXVC2" { return Err(invalid("This MSIXVC2 installation cannot be launched yet")); }
    if row["state"] != "complete" || !row["kind"].is_null() || !row["parentInstall"].is_null() {
        return Err(invalid("No completed base installation is recorded"));
    }
    let stage = checked_stage(&dir,owner,id,&row)?;
    Ok((projected_destination(profile,id,&row)?,stage))
}

/// Only an unfinished standalone install with a matching owned receipt is deletable.
pub(crate) fn discard_target(profile:&File,owner:u32,id:&str)->io::Result<(PathBuf,File,String)> {
    let stamp=receipt_version(profile,owner,id)?;
    let row=read_json(profile,&format!("{PREFIX}{id}.json"),owner)?;
    if !matches!(row["schema"].as_u64(),Some(2|3|NAMED_BASE_SCHEMA)) || row["state"]!="prepared" || !row["parentInstall"].is_null() || row["adoptedLegacy"]==true {
        return Err(invalid("Only a new incomplete installation can be deleted"));
    }
    let folder=checked_stage(profile,owner,id,&row)?;
    let path=fs::read_link(beneath(&folder))?;
    Ok((path,folder,stamp))
}
pub(crate) fn mark_discarded(profile:&File,owner:u32,id:&str,stamp:&str)->io::Result<()> {
    if receipt_version(profile,owner,id)?!=stamp {return Err(invalid("The installation record changed"));}
    let mut row=read_json(profile,&format!("{PREFIX}{id}.json"),owner)?;
    if row["state"]!="prepared" {return Err(invalid("The installation is no longer incomplete"));}
    row["state"]="discarded".into();
    save(profile,id,&row,false)
}

pub(crate) fn recovery_selection(profile: &Path, leaf: &str) -> io::Result<Value> {
    if !valid_leaf(leaf) { return Err(invalid("Invalid install name")); }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    let row = match read_json(&dir, &format!("{PREFIX}{leaf}.json"), owner) {
        Ok(row)=>row,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return pending_selection(&dir,owner,leaf)?.ok_or_else(||invalid("No saved add-on selection")),
        Err(e)=>return Err(e)
    };
    if !resumable(&dir, owner, leaf, &row) { return Err(invalid("No owned checkpoint available")); }
    Ok(json!({"productId":row["offer"],"selectedContentId":row["content"],"selectionMarket":row["market"],"selectedAddons":row["selectedAddons"],"parentInstall":row["parentInstall"]}))
}

fn pending_selection(dir:&File,owner:u32,wanted:&str)->io::Result<Option<Value>> {
    for (i,entry) in fs::read_dir(beneath(dir))?.enumerate(){
        if i>=2048{return Err(invalid("Too many profile entries"));}let entry=entry?;let name=entry.file_name();
        let Some((name,parent))=name.to_str().and_then(|s|Some((s,s.strip_prefix(PREFIX)?.strip_suffix(".json")?))).filter(|(_,s)|valid_leaf(s))else{continue};
        let row=read_json(dir,name,owner)?;if row["kind"]=="content"||row["state"]!="complete"{continue;}
        let addons=crate::core_content_install::Addon::parse(&row["selectedAddons"]).ok_or_else(||invalid("Invalid saved add-on selection"))?;
        for addon in addons {if format!("{parent}-{}",addon.product)==wanted{
            parent_game(dir,owner,parent)?;
            return Ok(Some(json!({"productId":addon.product,"selectedContentId":addon.content,"selectionMarket":row["market"],"parentInstall":parent,"pendingContent":true})));
        }}
    }
    Ok(None)
}

pub(crate) fn projection(profile: &Path, dir: &File, owner: u32) -> io::Result<(Vec<Value>,Vec<Value>)> {
    let (mut games,mut downloads)=(Vec::new(),Vec::new());
    let mut pending=Vec::new();
    for (n,file) in fs::read_dir(beneath(dir))?.enumerate() {
        if n >= 2048 { return Err(invalid("Too many profile entries")); }
        let file=file?;
        let name=file.file_name();
        let Some((name,leaf))=name.to_str().and_then(|name|Some((name,name.strip_prefix(PREFIX)?.strip_suffix(".json")?))).filter(|(_,leaf)|valid_leaf(leaf)) else {continue};
        let row=read_json(dir,name,owner)?;
        if row["state"]=="discarded" {continue;}
        let offer=row["offer"].as_str().filter(|id|product_id(id)).ok_or_else(||invalid("Invalid saved offer"))?;
        let base=row["base"].as_str().filter(|id|product_id(id)).ok_or_else(||invalid("Invalid saved base"))?;
        let title=row["title"].as_str().filter(|s|!s.is_empty()&&s.len()<=500&&!s.chars().any(char::is_control)).ok_or_else(||invalid("Invalid saved title"))?;
        let schema = row["schema"].as_u64();
        if matches!(schema,Some(2|3|4|NAMED_BASE_SCHEMA)) && (!row["content"].as_str().is_some_and(content_id) || !row["market"].as_str().is_some_and(market_code)) {
            return Err(invalid("Invalid saved package binding"));
        }
        let mut completed=false;
        let destination=projected_destination(profile, leaf, &row)?;
        let bytes=row["bytes"].as_u64().filter(|n| *n > 0 || (matches!(schema,Some(2|3|4|NAMED_BASE_SCHEMA)) && row["recovered"] == true));
        if schema==Some(4) && row["kind"]!="content"{return Err(invalid("Invalid content receipt kind"));}
        if schema==Some(4) && row["state"]=="complete" && bytes.is_some(){
            completed=checked_stage(dir,owner,leaf,&row).and_then(|stage|verify_content(dir,owner,&stage,&row)).is_ok();
        }
        if row["installFormat"] == "MSIXVC2" {
            if schema == Some(NAMED_BASE_SCHEMA) && row["state"] == "complete" && bytes.is_some()
                && row["content"].as_str().is_some_and(|content| {
                    checked_stage(dir, owner, leaf, &row)
                        .and_then(|stage| msixvc2_receipt::verified(&stage, owner, base, content))
                        .is_ok_and(|digest| row["msixvc2ReceiptSha256"].as_str() == Some(digest.as_str()))
                })
            {
                completed = true;
                let mut game = json!({"id":leaf,"title":title,"path":destination,"storeId":base,"library":row["library"],
                    "offerProductId":offer,"installFormat":"MSIXVC2","installState":"staged",
                    "launchAvailable":false,"installMessage":"Installed. Playing is not supported for this package yet."});
                if let Some(account) = crate::core_saved_accounts::license_account(&row["licenseAccount"]) {
                    game["licenseAccount"] = account.into();
                }
                games.push(game);
            }
        } else if schema!=Some(4) && row["state"]=="complete" && bytes.is_some() {
            if let Ok((package,executable))=checked_stage(dir,owner,leaf,&row).and_then(|stage|verified_game(&stage,base,owner)) {
                completed=true;
                let addons=crate::core_content_install::Addon::parse(&row["selectedAddons"]).ok_or_else(||invalid("Invalid saved add-on selection"))?;
                for (index, addon) in addons.iter().enumerate() {
                    let child = format!("{leaf}-{}", addon.product);
                    if !valid_leaf(&child) { return Err(invalid("Invalid saved add-on stage")); }
                    pending.push(json!({"id":child,"title":addon.product,"productId":addon.product,"baseProductId":base,
                        "kind":"content","gameId":leaf,"status":"paused","downloadedBytes":0,
                        "destination":destination.parent().unwrap().join(&child),"recovered":true,"canResumeRecovered":true,
                        "pendingContent":true,"contentStep":index+1,"contentCount":addons.len(),"phase":"addon-not-started"}));
                }
                let interrupted = fs::symlink_metadata(destination.join(".nexus-update-incomplete-v1")).is_ok();
                let mut game=json!({"id":leaf,"title":title,"path":destination,"storeId":base,"library":row["library"],
                    "offerProductId":offer,"packageName":package,"executable":executable,"installState":if interrupted {"incomplete"} else {"ready"},"updateIncomplete":interrupted});
                if let Some(account)=crate::core_saved_accounts::license_account(&row["licenseAccount"]) {game["licenseAccount"]=account.into();}
                games.push(game);
            }
        }
        let recover = !completed && resumable(dir, owner, leaf, &row);
        let mut download = json!({"id":leaf,"title":title,"productId":offer,"baseProductId":base,"kind":if schema==Some(4){"content"}else{"install"},"gameId":row["parentInstall"],
            "status":if completed {"completed"} else if recover {"paused"} else {"failed"},"downloadedBytes":bytes.unwrap_or(0),
            "destination":destination,"recovered":recover,"canResumeRecovered":recover,
            "error":if completed || recover {None} else {Some("The install was interrupted or its files could not be verified.")}});
        if completed && row["installFormat"] == "MSIXVC2" {
            download["installFormat"] = "MSIXVC2".into();
            download["totalBytes"] = bytes.into();
            download["declaredLogicalBytes"] = row["declaredLogicalBytes"].clone();
        }
        downloads.push(download);
    }
    for row in pending{if !downloads.iter().any(|d|d["id"]==row["id"]||(d["kind"]=="content"&&d["gameId"]==row["gameId"]&&d["productId"]==row["productId"])){downloads.push(row);}}
    games.sort_by(|a,b|a["id"].as_str().cmp(&b["id"].as_str()));
    downloads.sort_by(|a,b|a["id"].as_str().cmp(&b["id"].as_str()));
    Ok((games,downloads))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_finalizes_with_windows_manifest_and_executable_names() {
        let profile = tempfile::tempdir().unwrap();
        let lease = File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let library = crate::core_game_libraries::selected(profile.path(), &lease, owner, "default", true).unwrap();
        let base = "AAA000000001";
        let content = "12345678-1234-abcd-9876-123456789abc";
        let done = br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
        for (leaf, config, appx, declared, actual) in [
            ("flight", "MicrosoftGame.Config", "APPXMANIFEST.XML", "FlightSimulator.exe", "FlightSimulator.exe"),
            ("dungeon", "MicrosoftGame.config", "appxmanifest.xml", "blooddungeon.exe", "BloodDungeon.exe"),
        ] {
            let path = library.path.join(leaf);
            fs::create_dir(&path).unwrap();
            let stage = File::open(&path).unwrap();
            let receipt = Receipt::begin_named(&lease, owner, leaf, base, base, content, "CZ", "Fixture",
                &library, leaf, &stage, "store-a@example.invalid", &[]).unwrap();
            let xml = format!(r#"<Game><Identity Name="Fixture.Game"/><StoreId>{base}</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="{declared}"/></ExecutableList></Game>"#);
            fs::write(path.join(config), &xml).unwrap();
            fs::write(path.join(appx), b"<Package/>").unwrap();
            fs::write(path.join(actual), b"MZ inert fixture").unwrap();
            assert_eq!(receipt.finish(done).unwrap(), 10, "{leaf}");
            let (games, downloads) = projection(profile.path(), &lease, owner).unwrap();
            let game = games.iter().find(|row| row["id"] == leaf).unwrap();
            assert_eq!(game["installState"], "ready");
            assert_eq!(game["executable"], actual);
            assert!(downloads.iter().any(|row| row["id"] == leaf && row["status"] == "completed"));
            assert_eq!(fs::read_to_string(path.join(config)).unwrap(), xml);
            assert_eq!(fs::read(path.join(actual)).unwrap(), b"MZ inert fixture");
        }
    }

    #[test]
    fn install_case_fallback_rejects_ambiguous_names_and_unsafe_files() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let dir = File::open(root.path()).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let path = root.path();
        let verify = || verified_game(&dir, "AAA000000001", owner);
        let xml = br#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="game\blooddungeon.exe"/></ExecutableList></Game>"#;
        fs::write(path.join("MicrosoftGame.Config"), xml).unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        fs::create_dir(path.join("Game")).unwrap();
        fs::create_dir(path.join("game")).unwrap(); // An exact directory can be a dead end.
        let actual = path.join("Game/BloodDungeon.exe");
        fs::write(&actual, b"not an executable").unwrap();
        assert!(verify().is_err());
        fs::write(&actual, b"MZ inert fixture").unwrap();
        assert_eq!(verify().unwrap().1, "Game/BloodDungeon.exe");

        let other_branch = path.join("game/BloodDUNGEON.exe");
        fs::write(&other_branch, b"MZ other fixture").unwrap();
        assert!(verify().is_err(), "two full fallback paths are ambiguous");
        fs::remove_file(other_branch).unwrap();
        let ambiguous = path.join("Game/BLOODDUNGEON.exe");
        fs::write(&ambiguous, b"MZ other fixture").unwrap();
        assert!(verify().is_err());
        fs::remove_file(ambiguous).unwrap();
        let exact = path.join("game/blooddungeon.exe");
        fs::write(&exact, b"MZ exact fixture").unwrap();
        assert_eq!(verify().unwrap().1, "game/blooddungeon.exe");
        fs::write(&exact, b"not an executable").unwrap();
        assert!(verify().is_err(), "an unsafe exact entry must not fall back");
        fs::remove_file(exact).unwrap();
        let duplicate_manifest = path.join("MICROSOFTGAME.CONFIG");
        fs::write(&duplicate_manifest, xml).unwrap();
        assert!(verify().is_err());
        fs::remove_file(duplicate_manifest).unwrap();
        fs::hard_link(&actual, path.join("hardlink.exe")).unwrap();
        assert!(verify().is_err());
        fs::remove_file(path.join("hardlink.exe")).unwrap();
        fs::rename(&actual, path.join("target.exe")).unwrap();
        symlink("../target.exe", &actual).unwrap();
        assert!(verify().is_err());
        fs::remove_file(&actual).unwrap();
        fs::rename(path.join("target.exe"), &actual).unwrap();
        fs::rename(path.join("Game"), path.join("target-dir")).unwrap();
        symlink("target-dir", path.join("GAME")).unwrap();
        assert!(verify().is_err());
    }

    #[test]
    fn install_evidence_never_overflows_the_existing_receipt_limit() {
        let mut row=json!({"existing":"x".repeat(RECORD_LIMIT as usize-18)});
        let original=row.clone();
        assert!(serde_json::to_vec(&row).unwrap().len() as u64<=RECORD_LIMIT);
        attach_install_payload(&mut row,json!({"schema":1,"fileStampSha256":"a".repeat(64)}));
        assert_eq!(row,original);
    }

    #[test]
    fn game_license_binding_comes_from_successful_install_or_resume() {
        use std::os::unix::fs::DirBuilderExt;
        let slot=tempfile::Builder::new().prefix("license-binding-test-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let lease=File::open(&profile).unwrap();
        let owner=lease.metadata().unwrap().uid();
        let base="AAA000000001";let content="12345678-1234-abcd-9876-123456789abc";
        let initial="store-a@example.invalid";let resumed="store-b@example.invalid";
        let done=br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
        let games=profile.join("Games");fs::create_dir(&games).unwrap();
        for leaf in ["fresh","resumed","legacy"] {
            let stage=games.join(leaf);fs::create_dir(&stage).unwrap();
            fs::write(stage.join("MicrosoftGame.config"),format!(r#"<Game><Identity Name="Fixture.Base"/><StoreId>{base}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#)).unwrap();
            fs::write(stage.join("Game.exe"),b"MZ inert fixture").unwrap();
            fs::write(stage.join("appxmanifest.xml"),b"<Package/>").unwrap();
        }
        let begin=|leaf,account|Receipt::begin_bound_in(&lease,owner,leaf,base,base,content,"CZ","Fixture",Value::Null,account);
        assert!(begin("fresh",Some("bad\naccount")).is_err());
        begin("fresh",Some(initial)).unwrap().finish(done).unwrap();
        begin("legacy",None).unwrap().finish(done).unwrap();
        drop(begin("resumed",Some(initial)).unwrap());
        let receipt=Receipt::recover(&lease,owner,"resumed",base,base,content,"CZ").unwrap().bind_resumed_account(resumed).unwrap();
        assert_eq!(read_json(&lease,"rust-install-resumed.json",owner).unwrap()["licenseAccount"],initial);
        assert_eq!(projection(&profile,&lease,owner).unwrap().0.len(),2);
        receipt.finish(done).unwrap();
        let (rows,downloads)=projection(&profile,&lease,owner).unwrap();
        assert_eq!(rows.iter().map(|value|(value["id"].as_str().unwrap(),value["licenseAccount"].as_str())).collect::<Vec<_>>(),vec![("fresh",Some(initial)),("legacy",None),("resumed",Some(resumed))]);
        assert!(downloads.iter().all(|value|value.get("licenseAccount").is_none()));
        assert_eq!(fs::read(games.join("fresh/Game.exe")).unwrap(),b"MZ inert fixture");
    }

    #[test]
    fn named_install_keeps_task_id_and_binds_resume_launch_update_and_discard() {
        use std::os::unix::fs::{symlink, DirBuilderExt};
        let slot = tempfile::Builder::new().prefix("named-install-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let lease = File::open(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let library = crate::core_game_libraries::selected(&profile, &lease, owner, "default", true).unwrap();
        let id = "AAA000000001-1234567890abcdef1234567890abcdef";
        let offer = "AAA000000001";
        let base = "AAA000000002";
        let content = "12345678-1234-abcd-9876-123456789abc";
        let name = "Fixture-Game-2";
        let path = library.path.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let stage = File::open(&path).unwrap();
        let receipt = Receipt::begin_named(&lease, owner, id, offer, base, content, "CZ", "Fixture Game",
            &library, name, &stage, "store-a@example.invalid", &[]).unwrap();
        assert_eq!(receipt.streaming_destination().unwrap(), path);
        assert!(!library.path.join(id).exists());
        assert!(receipt.arm_spawn_destination(&mut std::process::Command::new("/bin/false")).is_err());
        let writer = slot.path().join("cwd-fixture");
        fs::write(&writer,b"#!/bin/sh\ntest \"$7\" = . || exit 31\nprintf pinned > \"$7/cwd-test\"\n").unwrap();
        fs::set_permissions(&writer, <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700)).unwrap();
        let executable = File::open(&writer).unwrap();
        let portable = crate::core_account::portable_command(&profile,&executable);
        let mut command = std::process::Command::new(&writer);
        command.env_clear().current_dir(&path).args(portable.get_args()).args(["streaming",offer,"."]);
        receipt.arm_spawn_destination(&mut command).unwrap();
        let moved = library.path.join("original-inode-test");
        fs::rename(&path, &moved).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        assert!(command.status().unwrap().success());
        assert_eq!(fs::read(moved.join("cwd-test")).unwrap(), b"pinned");
        assert!(!path.join("cwd-test").exists());
        fs::remove_dir(&path).unwrap();
        fs::rename(&moved, &path).unwrap();
        drop(receipt);
        let record = record_path(&lease, id);
        let original = fs::read(&record).unwrap();
        let mut row: Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(row["schema"], NAMED_BASE_SCHEMA);
        assert_eq!(row["directoryName"], name);
        row["directoryName"] = "../Other".into();
        assert!(projected_destination(&profile, id, &row).is_err());
        row["schema"] = 3.into();
        assert!(projected_destination(&profile, id, &row).is_err(), "old schemas never reinterpret a saved path field");

        fs::write(path.join(".nexus-streaming-v1.jsonl"), b"inert checkpoint marker").unwrap();
        let (paused, _, market) = crate::core_install_queue::Queue::checkpoint(&profile, id).unwrap();
        assert_eq!(paused["id"], id);
        assert_eq!(paused["destination"], json!(path));
        assert_eq!(market, "CZ");
        assert_eq!(discard_target(&lease, owner, id).unwrap().0, path);
        assert_eq!(fs::read(&record).unwrap(), original, "read-only recovery and review never rewrite the receipt");

        fs::write(path.join("MicrosoftGame.config"), format!(r#"<Game><Identity Name="Fixture.Base"/><StoreId>{base}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#)).unwrap();
        fs::write(path.join("Game.exe"), b"MZ inert fixture").unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        let receipt = Receipt::recover(&lease, owner, id, offer, base, content, "CZ").unwrap()
            .bind_resumed_account("store-b@example.invalid").unwrap();
        assert_eq!(receipt.streaming_destination().unwrap(), path);
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":0,"totalBytes":0}"#).unwrap();
        let (games, downloads) = projection(&profile, &lease, owner).unwrap();
        let game = &games[0];
        assert_eq!(game["id"], id);
        assert_eq!(game["path"], json!(path));
        assert_eq!(game["storeId"], base);
        assert_eq!(game["offerProductId"], offer);
        assert_eq!(game["licenseAccount"], "store-b@example.invalid");
        assert_eq!(downloads[0]["id"], id);
        assert_eq!(downloads[0]["status"], "completed");
        assert_eq!(update_target(&profile, &lease, owner, id).unwrap()["path"], game["path"]);
        assert_eq!(crate::core_play::game_path(&profile, game).unwrap(), (id, path.clone()));
        let mut forged = game.clone();
        forged["path"] = json!(library.path.join(id));
        assert!(crate::core_play::game_path(&profile, &forged).is_err());

        let retained = library.path.join("Retained-Game");
        assert_eq!(path.canonicalize().unwrap(), path);
        assert!(!retained.exists());
        fs::rename(&path, &retained).unwrap();
        symlink(&retained, &path).unwrap();
        assert!(crate::core_play::game_path(&profile, game).is_err());
        assert!(folder(&profile, id).is_err());
        assert!(update_target(&profile, &lease, owner, id).is_err());
        assert_eq!(fs::read(retained.join("Game.exe")).unwrap(), b"MZ inert fixture");
    }

    #[test]
    fn concurrent_update_rejects_replaced_receipt_even_with_unchanged_files() {
        let slot=tempfile::Builder::new().prefix("version-receipt-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");fs::create_dir(&profile).unwrap();
        let lease=File::open(&profile).unwrap();let owner=lease.metadata().unwrap().uid();
        let p=crate::core_game_libraries::selected(&profile,&lease,owner,"default",true).unwrap();
        let id="fixture";let base=p.path.join(id);fs::create_dir(&base).unwrap();
        let product="AAA000000001";let cid="12345678-1234-abcd-9876-123456789abc";
        let manifest=format!(r#"<Game><Identity Name="Fixture.Base" Publisher="CN=Fixture" Version="1.0.0.0"/><StoreId>{product}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#);
        fs::write(base.join("MicrosoftGame.config"),&manifest).unwrap();
        fs::write(base.join("Game.exe"),b"MZ fixture only").unwrap();fs::write(base.join("appxmanifest.xml"),"<Package/>").unwrap();
        fs::write(base.join(".xodus-streaming.msixvc"),b"inert completed container").unwrap();
        let done=br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
        Receipt::begin_in(&lease,owner,id,product,product,cid,"CZ","Fixture",p.binding().unwrap()).unwrap().finish(done).unwrap();
        let (games,_) = projection(&profile,&lease,owner).unwrap();
        let target=crate::core_game_update_plan::Target::capture_concurrent(&profile,&games[0]).unwrap();
        target.assert_current(&profile).unwrap();
        let (mut receipt, _) = parent_game(&lease,owner,id).unwrap();
        receipt["content"]="22345678-1234-abcd-9876-123456789abc".into();
        save(&lease,id,&receipt,false).unwrap();
        assert!(target.assert_current(&profile).is_err());
        assert_eq!(fs::read_to_string(base.join("MicrosoftGame.config")).unwrap(),manifest);
        receipt["state"]="prepared".into();
        save(&lease,id,&receipt,false).unwrap();
        assert!(crate::core_game_update_plan::Target::capture_concurrent(&profile,&games[0]).is_err());
    }

    #[test]
    fn native_post_install_content_queue_seals_parent_binding() {
        let slot=tempfile::Builder::new().prefix("native-dlc-parent-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");fs::create_dir(&profile).unwrap();
        let lease=File::open(&profile).unwrap();let owner=lease.metadata().unwrap().uid();
        let p=crate::core_game_libraries::selected(&profile,&lease,owner,"default",true).unwrap();
        let id="base-fixture";let base=p.path.join(id);fs::create_dir(&base).unwrap();
        let product="AAA000000001";let addon="AAA000000002";let cid="12345678-1234-abcd-9876-123456789abc";
        fs::write(base.join("MicrosoftGame.config"),format!(r#"<Game><Identity Name="Fixture.Base" Publisher="CN=Fixture" Version="1.0.0.0"/><StoreId>{product}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#)).unwrap();
        fs::write(base.join("Game.exe"),b"MZ fixture only").unwrap();fs::write(base.join("appxmanifest.xml"),"<Package/>").unwrap();
        let done=br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
        Receipt::begin_in(&lease,owner,id,product,product,cid,"CZ","Fixture",p.binding().unwrap()).unwrap().finish(done).unwrap();
        let (key,imported)=crate::core_game_content::queued_target(&profile,id).unwrap();assert!(!imported);
        let mut waiting=crate::core_install_queue::waiting::Waiting::default();waiting.attach(&profile).unwrap();
        assert!(waiting.enqueue_content(&profile,id,addon,"CZ","owner",None,None,&[]).is_err());
        assert!(waiting.enqueue_content(&profile,id,addon,"CZ","owner",Some(("wrong",cid)),None,&[]).is_err());
        let added=waiting.enqueue_content(&profile,id,addon,"CZ","owner",Some((&key,cid)),None,&[]).unwrap();
        assert_eq!(added["gameId"],id);assert_eq!(added["kind"],"content");
        fs::write(base.join(".nexus-update-incomplete-v1"),b"incomplete").unwrap();
        assert!(crate::core_game_content::queued_target(&profile,id).is_err());
        assert_eq!(fs::read(base.join("Game.exe")).unwrap(),b"MZ fixture only");
    }

    #[test]
    fn content_feature_publishes_only_parent_bound_complete_payloads() {
        use std::os::unix::fs::DirBuilderExt;
        let profile=tempfile::tempdir().unwrap();let library=tempfile::tempdir().unwrap();
        let lease=File::open(profile.path()).unwrap();let owner=lease.metadata().unwrap().uid();
        let root=crate::core_game_libraries::Location{id:format!("library-{:x}",Sha256::digest(library.path().as_os_str().as_encoded_bytes())),path:library.path().into(),dir:File::open(library.path()).unwrap(),marker:None};
        let base_id="AAA000000001";let addon_id="AAA000000002";let cid="12345678-1234-abcd-9876-123456789abc";
        let base=library.path().join("Fixture-Game");let addon=library.path().join("addon-fixture");
        for path in [&base,&addon]{fs::DirBuilder::new().mode(0o700).create(path).unwrap();}
        let base_xml=format!("<Game><Identity Name=\"Fixture.Base\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>{base_id}</StoreId><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>");
        fs::write(base.join("MicrosoftGame.config"),base_xml).unwrap();fs::write(base.join("Game.exe"),b"MZ fixture only").unwrap();fs::write(base.join("appxmanifest.xml"),"<Package/>").unwrap();
        let done=br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
        let stage = File::open(&base).unwrap();
        let next_id = "AAA000000003";
        Receipt::begin_named(&lease, owner, "base-fixture", base_id, base_id, cid, "CZ", "Fixture Game", &root,
            "Fixture-Game", &stage, "inert", &[
                crate::core_content_install::Addon { product: addon_id.into(), content: cid.into() },
                crate::core_content_install::Addon { product: next_id.into(), content: "22345678-1234-abcd-9876-123456789abc".into() },
            ])
            .unwrap().finish(done).unwrap();
        let pending_id=format!("base-fixture-{addon_id}");
        let pending=pending_selection(&lease,owner,&pending_id).unwrap().unwrap();assert_eq!(pending["pendingContent"],true);assert_eq!(pending["parentInstall"],"base-fixture");
        let (_, mut waiting) = projection(profile.path(), &lease, owner).unwrap();
        let paused = waiting.iter().find(|r| r["id"] == pending_id).unwrap();
        assert_eq!(paused["phase"], "addon-not-started");
        assert_eq!(paused["canResumeRecovered"], true);
        assert!(paused["error"].is_null());
        let active = json!({"id":pending_id,"kind":"content","gameId":"base-fixture","status":"running","contentStep":1,"contentCount":2});
        assert!(crate::core_install_queue::project_bundle_followups(&mut waiting, &active));
        let following = waiting.iter().find(|r| r["productId"] == next_id).unwrap();
        assert_eq!(following["status"], "queued");
        assert_eq!(following["phase"], "addon-waiting");
        assert_eq!(following["canResumeRecovered"], false);
        assert!(following["error"].is_null());
        assert!(!crate::core_install_queue::project_bundle_followups(&mut waiting, &active));
        let (_, after_worker) = projection(profile.path(), &lease, owner).unwrap();
        let persisted = after_worker.iter().find(|r| r["productId"] == next_id).unwrap();
        assert_eq!(persisted["status"], "paused");
        assert_eq!(persisted["canResumeRecovered"], true);
        let addon_xml=format!("<Game><Identity Name=\"Fixture.Addon\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>{addon_id}</StoreId><AllowedProducts><AllowedProduct>{base_id}</AllowedProduct></AllowedProducts><DesktopRegistration><MainPackageDependency Name=\"Fixture.Base\"/></DesktopRegistration></Game>");
        fs::write(addon.join("MicrosoftGame.config"),&addon_xml).unwrap();
        fs::write(addon.join("appxmanifest.xml"),"<Package><Identity Name=\"Fixture.Addon\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><Dependencies><MainPackageDependency Name=\"Fixture.Base\"/></Dependencies></Package>").unwrap();
        fs::write(addon.join(format!("layout_{cid}.xml")),"<Package><FileGroup SourcePath=\".\" DestinationPath=\".\" Include=\"MicrosoftGame.config\"/><FileGroup SourcePath=\"Data\" Include=\"*.pak\"/></Package>").unwrap();
        fs::create_dir(addon.join("Data")).unwrap();fs::write(addon.join("Data/content.pak"),b"fixture payload").unwrap();
        let metadata=json!({"productId":addon_id,"contentId":cid,"parentProductId":base_id,"packageFamilyName":"Fixture.Addon_publisher","title":"Fixture add-on","installable":true});
        Receipt::begin_content(&lease,owner,"addon-fixture","base-fixture",&metadata,"CZ",root.binding().unwrap()).unwrap().finish(done).unwrap();
        let (games,downloads)=projection(profile.path(),&lease,owner).unwrap();assert_eq!(games.len(),1);assert_eq!(downloads.len(),3);assert!(downloads.iter().any(|r|r["productId"]==addon_id&&r["kind"]=="content"&&r["status"]=="completed"));
        let (roots,physical)=content_roots(profile.path(),&lease,owner,"base-fixture").unwrap();assert_eq!(roots.len(),1);assert!(roots[0].starts_with("Z:"));assert!(physical[0].is_dir());
        fs::write(addon.join("MicrosoftGame.config"),addon_xml.replace("CN=Fixture","CN=Other")).unwrap();
        assert!(content_roots(profile.path(),&lease,owner,"base-fixture").is_err());
        let (games,downloads)=projection(profile.path(),&lease,owner).unwrap();assert_eq!(games.len(),1);assert!(downloads.iter().any(|r|r["kind"]=="content"&&r["status"]=="failed"));
        assert_eq!(fs::read(base.join("Game.exe")).unwrap(),b"MZ fixture only");
    }

    #[test]
    fn nested_encrypted_checkpoint_accepts_windows_separators_only_for_exact_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = File::open(root.path()).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let write = |name: &str, bytes: &[u8]| fs::write(root.path().join(name), bytes).unwrap();
        fs::create_dir_all(root.path().join("Game/Binaries")).unwrap();
        write("MicrosoftGame.config", br#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game\Binaries\Shipping.exe"/></ExecutableList></Game>"#);
        write("appxmanifest.xml", b"<Package/>");
        write(".xodus-streaming.msixvc", b"inert fixture");
        fs::set_permissions(root.path().join(".xodus-streaming.msixvc"), fs::Permissions::from_mode(0o664)).unwrap();
        assert!(has_update_container(root.path(), owner).unwrap());
        let mut payload = vec![73u8; 8192];
        let logical = 8192 - 1024;
        let journal = |name: &str| format!("{}\n", json!({"schema":1,"file":name,"checkpoint":{"offset":logical,"tailSha256":format!("{:x}",Sha256::digest(&payload[..logical]))}}));
        write("Game/Binaries/Shipping.exe", &payload);
        for name in ["Game/Binaries/Shipping.exe", r"Game\Binaries\Shipping.exe"] {
            write(".nexus-streaming-v1.jsonl", journal(name).as_bytes());
            let proof = root.path().join(".nexus-streaming-v1.jsonl");
            fs::set_permissions(&proof, fs::Permissions::from_mode(0o664)).unwrap();
            assert!(verified_game(&dir,"AAA000000001",owner).is_err());
            fs::set_permissions(&proof, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(verified_game(&dir,"AAA000000001",owner).unwrap().1,"Game/Binaries/Shipping.exe");
        }
        for name in [r"Game\Binaries\Other.exe", r"Game\Binaries\shipping.exe", r"Game\Binaries\.\Shipping.exe", r"Game\\Binaries\Shipping.exe"] {
            write(".nexus-streaming-v1.jsonl", journal(name).as_bytes());
            assert!(verified_game(&dir,"AAA000000001",owner).is_err(),"{name}");
        }
        write("MicrosoftGame.config", br#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="game\binaries\shipping.exe"/></ExecutableList></Game>"#);
        write(".nexus-streaming-v1.jsonl", journal(r"game\binaries\shipping.exe").as_bytes());
        assert!(verified_game(&dir,"AAA000000001",owner).is_err());
        write(".nexus-streaming-v1.jsonl", journal(r"Game\Binaries\Shipping.exe").as_bytes());
        assert_eq!(verified_game(&dir,"AAA000000001",owner).unwrap().1,"Game/Binaries/Shipping.exe");
        payload[logical-1] ^= 1;
        write("Game/Binaries/Shipping.exe", &payload);
        assert!(verified_game(&dir,"AAA000000001",owner).is_err());
    }

    #[test]
    fn implicit_pc_executable_requires_matching_desktop_manifest() {
        let root = tempfile::tempdir().unwrap();
        let dir = File::open(root.path()).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let manifest = |identity: &str, family: &str, exe: &str| format!(r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"><Identity Name="{identity}"/><Dependencies><TargetDeviceFamily Name="{family}"/></Dependencies><Applications><Application Executable="{exe}"/></Applications></Package>"#);
        let config = |entries: &str| format!(r#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList>{entries}</ExecutableList></Game>"#);
        let store = "AAA000000001";
        let entries = r#"<Executable Name="Game\Release.exe"/>"#;
        fs::create_dir(root.path().join("Game")).unwrap();
        fs::write(root.path().join("Game/Release.exe"),b"MZ inert fixture").unwrap();
        fs::write(root.path().join("Game/Explicit.exe"),b"MZ inert fixture").unwrap();
        let set_appx = |x: String| fs::write(root.path().join("appxmanifest.xml"),x).unwrap();
        let set_config = |x: &str| fs::write(root.path().join("MicrosoftGame.config"),config(x)).unwrap();
        set_config(entries);
        set_appx(manifest("Fixture.Game","Windows.Desktop","Game/Release.exe"));
        assert_eq!(verified_game(&dir,store,owner).unwrap().1,"Game/Release.exe");
        for bad in [manifest("Fixture.Game","Windows.Xbox","Game/Release.exe"),
                    manifest("Fixture.Other","Windows.Desktop","Game/Release.exe"),
                    manifest("Fixture.Game","Windows.Desktop","Game/Explicit.exe")] {
            set_appx(bad);
            assert!(verified_game(&dir,store,owner).is_err());
        }
        set_appx(manifest("Fixture.Game","Windows.Desktop",r"GAME\release.exe"));
        assert_eq!(verified_game(&dir,store,owner).unwrap().1,"Game/Release.exe");
        let collision = root.path().join("Game/release.exe");
        fs::write(&collision,b"MZ other fixture").unwrap();
        assert!(verified_game(&dir,store,owner).is_err(), "mismatched casing must not corroborate two different files");
        fs::remove_file(collision).unwrap();
        set_config(&format!(r#"{entries}<Executable Name="Game/Explicit.exe"/>"#));
        set_appx(manifest("Fixture.Game","Windows.Desktop","Game/Release.exe").replace("</Applications>",
            r#"<Application Executable="Game/EXPLICIT.EXE"/></Applications>"#));
        assert_eq!(verified_game(&dir,store,owner).unwrap().1,"Game/Release.exe", "exact manifest agreement takes precedence");
        set_config(entries);
        set_appx(manifest("Fixture.Game","Windows.Desktop","Game/Release.exe"));
        for attribute in [r#"TargetDeviceFamily="XboxOne""#,r#"TargetDeviceFamily="""#,r#"IsDevOnly="1""#,r#"IsDevOnly=" true ""#] {
            set_config(&format!(r#"<Executable Name="Game/Release.exe" {attribute}/>"#));
            assert!(verified_game(&dir,store,owner).is_err());
        }
        set_config(&format!(r#"{entries}<Executable Name="Game/Explicit.exe" TargetDeviceFamily="PC"/>"#));
        assert_eq!(verified_game(&dir,store,owner).unwrap().1,"Game/Explicit.exe");
    }

    #[test]
    fn desktop_package_resumes_existing_files_with_its_manifest_default() {
        use std::os::unix::fs::DirBuilderExt;

        let root = tempfile::tempdir().unwrap();
        let profile = File::open(root.path()).unwrap();
        let owner = profile.metadata().unwrap().uid();
        let path = root.path().join("Games/inert");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(path.join("Bin")).unwrap();
        let dir = File::open(&path).unwrap();
        let offer = "AAA000000001";
        let content = "12345678-1234-abcd-9876-123456789abc";
        drop(Receipt::begin(&profile, owner, "inert", offer, offer, content, "CZ", "Fixture Game").unwrap());

        let config = r#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList>
            <Executable Id="Alternate" Name="Bin\Extra.exe" IsDevOnly="false" OverrideDisplayName="Fixture Game (Alternate)"/>
            <Executable Id="Default" Name="Launch.exe" IsDevOnly="false"/>
            </ExecutableList><ShellVisuals DefaultDisplayName="Fixture Game"/></Game>"#;
        let appx = r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
            <Identity Name="Fixture.Game"/><Properties><DisplayName>Fixture Game</DisplayName></Properties>
            <Dependencies><TargetDeviceFamily Name="Windows.Desktop"/></Dependencies><Applications>
            <Application Id="Alternate" Executable="Bin/Extra.exe" EntryPoint="Windows.FullTrustApplication"><uap:VisualElements DisplayName="Fixture Game (Alternate)"/></Application>
            <Application Id="Default" Executable="Launch.exe" EntryPoint="Windows.FullTrustApplication"><uap:VisualElements DisplayName="Fixture Game"/></Application>
            </Applications></Package>"#;
        let payload = vec![0x4d; 4096];
        let logical = 4078;
        let checkpoint = json!({"schema":1,"file":"Launch.exe","checkpoint":{
            "offset":logical,"tailSha256":format!("{:x}",Sha256::digest(&payload[..logical]))
        }}).to_string();
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(path.join(".nexus-streaming-v1.jsonl")).unwrap();
        file.write_all(checkpoint.as_bytes()).unwrap();
        fs::write(path.join(".xodus-streaming.msixvc"), b"fixture container").unwrap();
        fs::write(path.join("Bin/Extra.exe"), b"MZ inert alternate").unwrap();
        fs::write(path.join("Launch.exe"), &payload).unwrap();
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        fs::write(path.join("appxmanifest.xml"), appx).unwrap();
        assert_eq!(verified_game(&dir, offer, owner).unwrap().1, "Launch.exe");

        for bad in [
            appx.replace("Id=\"Default\"", "Id=\"Other\""),
            appx.replace("Id=\"Default\"", "Id=\"alternate\""),
            appx.replace("<DisplayName>Fixture Game</DisplayName>", "<DisplayName>Other Game</DisplayName>"),
            appx.replace("<DisplayName>Fixture Game</DisplayName>", "<DisplayName>Fixture Game<x/>Other Game</DisplayName>"),
            appx.replace("DisplayName=\"Fixture Game (Alternate)\"", "DisplayName=\"Fixture Game\""),
        ] {
            fs::write(path.join("appxmanifest.xml"), bad).unwrap();
            assert!(verified_game(&dir, offer, owner).is_err());
        }
        let rival_config = config.replace("</ExecutableList>", r#"<Executable Id="Rival" Name="Rival.exe"/></ExecutableList>"#);
        let rival_appx = appx.replace("</Applications>", r#"<Application Id="Rival" Executable="RIVAL.EXE" EntryPoint="Windows.FullTrustApplication"><uap:VisualElements DisplayName="Fixture Game"/></Application></Applications>"#);
        fs::write(path.join("Rival.exe"), b"MZ inert rival").unwrap();
        fs::write(path.join("MicrosoftGame.config"), rival_config).unwrap();
        fs::write(path.join("appxmanifest.xml"), rival_appx).unwrap();
        assert!(verified_game(&dir, offer, owner).is_err());
        fs::write(path.join("appxmanifest.xml"), appx).unwrap();
        fs::write(path.join("MicrosoftGame.config"), config.replace(" OverrideDisplayName=\"Fixture Game (Alternate)\"", "")).unwrap();
        assert!(verified_game(&dir, offer, owner).is_err());
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        fs::write(path.join("Launch.exe"), vec![0x4e; payload.len()]).unwrap();
        assert!(verified_game(&dir, offer, owner).is_err(), "do not fall back to the alternate when the default is invalid");
        fs::write(path.join("Launch.exe"), &payload).unwrap();

        let (games, rows) = projection(root.path(), &profile, owner).unwrap();
        assert!(games.is_empty());
        assert_eq!(rows[0]["canResumeRecovered"], true);
        let receipt = Receipt::recover(&profile, owner, "inert", offer, offer, content, "CZ").unwrap();
        assert_eq!(receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":0,"totalBytes":0}"#).unwrap(), 0);
        let (games, rows) = projection(root.path(), &profile, owner).unwrap();
        assert_eq!(games[0]["executable"], "Launch.exe");
        assert_eq!(games[0]["installState"], "ready");
        assert_eq!(rows[0]["status"], "completed");
        assert_eq!(fs::read(path.join("Launch.exe")).unwrap(), payload);
        assert_eq!(fs::read_to_string(path.join(".nexus-streaming-v1.jsonl")).unwrap(), checkpoint);
    }

    #[test]
    #[ignore = "explicit read-only confirmation on existing Minecraft Dungeons; does not download or write"]
    fn verifies_existing_dungeons_without_changing_install_state() {
        let root = std::env::var_os("NEXUS_DUNGEONS_VERIFY_ONLY_ROOT").unwrap();
        let dir = crate::core::directory(Path::new(&root)).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(verified_game(&dir,"9P8MK4NC0LJB",owner).unwrap().1,"Dungeons/Binaries/Win64/Dungeons.exe");
    }

    #[test]
    #[ignore = "explicit read-only confirmation on the existing ASTRONEER stage; does not download or write"]
    fn verifies_existing_astroneer_without_changing_install_state() {
        let root = std::env::var_os("NEXUS_ASTRONEER_VERIFY_ONLY_ROOT").unwrap();
        let dir = crate::core::directory(Path::new(&root)).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(verified_game(&dir,"9NBLGGH43KZB",owner).unwrap().1,"Astro/Binaries/WinGDK/Astro-WinGDK-Shipping.exe");
    }

    #[test]
    #[ignore = "reads the real isolated stage from the previous DOOM 64 transfer; does not download or write"]
    fn validates_real_encrypted_entry_and_keeps_interrupted_row_unready() {
        let root = std::env::var_os("NEXUS_RUST_INSTALL_STATE_TEST_ROOT").unwrap();
        let profile = Path::new(&root);
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let dir = crate::core::profile_directory(profile, owner).unwrap();
        let package = stage(&dir,"doom64-stage",owner).unwrap();
        assert_eq!(verified_game(&package,"9MXND4PQLK3W",owner).unwrap().1,"DOOM64_x64.exe");
        assert!(verified_game(&package,"000000000000",owner).is_err());
        let snapshot = crate::core::snapshot(profile).unwrap();
        assert!(snapshot["games"].as_array().unwrap().is_empty());
        assert_eq!(snapshot["downloads"][0]["status"],"failed");
        println!("PASS: real encrypted files validate at their logical checkpoint; an interrupted record remains non-playable.");
    }
}
