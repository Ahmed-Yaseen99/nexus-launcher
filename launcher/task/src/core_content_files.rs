//! Validate downloaded add-ons against their installed parent before publication.
use crate::core::{beneath, descend, invalid};
use nix::fcntl::OFlag;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

fn text(dir: &File, name: &str, owner: u32) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(name))?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.uid() != owner
        || m.nlink() != 1
        || m.mode() & 0o022 != 0
        || m.len() > 1024 * 1024
    {
        return Err(invalid("Unsafe content manifest"));
    }
    let mut value = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut value)?;
    if value.len() > 1024 * 1024 {
        return Err(invalid("Content manifest too large"));
    }
    Ok(value)
}
fn named(dir: &File, name: &str, owner: u32) -> io::Result<String> {
    let names: Vec<_> = fs::read_dir(beneath(dir))?
        .take(4097)
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        })
        .collect();
    if names.len() != 1 {
        return Err(invalid("Missing or ambiguous package manifest"));
    }
    text(
        dir,
        names[0]
            .file_name()
            .to_str()
            .ok_or_else(|| invalid("Invalid content filename"))?,
        owner,
    )
}
#[derive(Clone)]
struct Manifest {
    store: String,
    name: String,
    publisher: String,
    version: String,
    allowed: Vec<String>,
    related:Vec<String>,
    dependency: Option<String>,
}
pub(crate) fn base_metadata(dir:&File,owner:u32,expected:&str)->io::Result<Value>{let base=manifest(&named(dir,"MicrosoftGame.config",owner)?)?;if base.store!=expected{return Err(invalid("The installed base Store identity changed"));}Ok(json!({"storeId":base.store,"name":base.name,"related":base.related}))}
fn manifest(xml: &str) -> io::Result<Manifest> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|_| invalid("Invalid content manifest XML"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "Game" {
        return Err(invalid("Expected Microsoft Game manifest"));
    }
    let one = |name: &str| {
        let mut nodes = root.children().filter(|n| n.has_tag_name(name));
        let first = nodes
            .next()
            .ok_or_else(|| invalid("Missing game identity"))?;
        if nodes.next().is_some() {
            return Err(invalid("Ambiguous game identity"));
        }
        Ok(first)
    };
    let identity = one("Identity")?;
    let field = |name: &str| {
        identity
            .attribute(name)
            .filter(|s| !s.is_empty() && s.len() <= 200 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| invalid("Invalid package identity"))
    };
    let name = field("Name")?;
    if !name
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Err(invalid("Invalid package name"));
    }
    let publisher = field("Publisher")?;
    let version = field("Version")?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 4
        || parts.iter().any(|s| {
            s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.parse::<u16>().is_err()
        })
    {
        return Err(invalid("Invalid package version"));
    }
    let store = one("StoreId")?.text().unwrap_or("").trim().to_owned();
    if !crate::core_entitlements::product_id(&store) {
        return Err(invalid("Invalid content Store ID"));
    }
    let mut allowed = Vec::new();
    let mut related=Vec::new();let sections:Vec<_>=root.children().filter(|n|n.has_tag_name("RelatedProducts")).collect();if sections.len()>1{return Err(invalid("Ambiguous related products"));}
    for section in sections{for node in section.children().filter(|n|n.has_tag_name("RelatedProduct")){let id=node.text().unwrap_or("").trim();if !crate::core_entitlements::product_id(id)||related.len()>=128{return Err(invalid("Invalid related product identity"));}if !related.iter().any(|v|v==id){related.push(id.to_owned());}}}
    let mut dependency = None;
    let sections: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("AllowedProducts"))
        .collect();
    if sections.len() > 1 {
        return Err(invalid("Ambiguous allowed products"));
    }
    for section in sections {
        for node in section
            .children()
            .filter(|n| n.has_tag_name("AllowedProduct"))
        {
            let id = node.text().unwrap_or("").trim();
            if !crate::core_entitlements::product_id(id) || allowed.len() >= 128 {
                return Err(invalid("Invalid content relationships"));
            }
            allowed.push(id.to_owned());
        }
    }
    let registrations: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("DesktopRegistration"))
        .collect();
    if registrations.len() > 1 {
        return Err(invalid("Ambiguous desktop registration"));
    }
    for registration in registrations {
        for node in registration
            .children()
            .filter(|n| n.has_tag_name("MainPackageDependency"))
        {
            if dependency.is_some() {
                return Err(invalid("Ambiguous content dependency"));
            }
            dependency = Some(
                node.attribute("Name")
                    .ok_or_else(|| invalid("Missing content dependency"))?
                    .to_owned(),
            );
        }
    }
    Ok(Manifest {
        store,
        name,
        publisher,
        version,
        allowed,
        related,
        dependency,
    })
}
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<_> = pattern.to_lowercase().chars().collect();
    let n: Vec<_> = name.to_lowercase().chars().collect();
    if p.len() > 260 || n.len() > 260 {
        return false;
    }
    let mut previous = vec![false; n.len() + 1];
    previous[0] = true;
    for c in p {
        let mut next = vec![false; n.len() + 1];
        if c == '*' {
            next[0] = previous[0];
        }
        for j in 1..=n.len() {
            next[j] = if c == '*' {
                previous[j] || next[j - 1]
            } else {
                previous[j - 1] && (c == '?' || c == n[j - 1])
            };
        }
        previous = next;
    }
    previous[n.len()]
}
fn entry(dir: &File, wanted: &str) -> io::Result<Option<String>> {
    let mut found = None;
    for (i, row) in fs::read_dir(beneath(dir))?.enumerate() {
        if i >= 4096 {
            return Err(invalid("Content directory too large"));
        }
        let row = row?;
        let name = row.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.eq_ignore_ascii_case(wanted) {
            if found.is_some() {
                return Err(invalid("Ambiguous content filename"));
            }
            found = Some(name.to_owned());
        }
    }
    Ok(found)
}
fn configuration(dir:&File,owner:u32,allow_source_only:bool)->io::Result<(String,Vec<String>)>{
 let root=entry(dir,"MicrosoftGame.config")?.map(|name|text(dir,&name,owner).map(|xml|(xml,vec![name]))).transpose()?;let mut source=None;
 if let Some(src)=entry(dir,"SRC")?{let folder=descend(dir.try_clone()?,Path::new(&src),Some(owner))?;if let Some(config)=entry(&folder,"MicrosoftGame.config")?{source=Some((text(&folder,&config,owner)?,vec![src,config]));}}
 match (root,source){(Some((a,_)),Some((b,physical)))=>{if a!=b{return Err(invalid("Root and SRC content metadata disagree"));}Ok((b,physical))},(Some(root),None)=>Ok(root),(None,Some(source))if allow_source_only=>Ok(source),_=>Err(invalid("Missing or ambiguous package manifest"))}
}

struct Group {
    source: Option<Vec<String>>,
    destination: Vec<String>,
    prefix: Vec<String>,
    pattern: String,
    exclude: Option<Vec<String>>,
    optional_windows_registration:bool,
}
fn parts(value: &str, optional: bool) -> io::Result<Vec<String>> {
    if (!optional && value.is_empty())
        || value.starts_with("//")
        || value.starts_with("\\\\")
        || value.chars().any(|c| c == ':' || c.is_control())
    {
        return Err(invalid("Unsupported content layout path"));
    }
    let parts: Vec<_> = value
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_owned)
        .collect();
    if parts.iter().any(|p| p == "..") {
        return Err(invalid("Content layout escapes the package"));
    }
    Ok(parts)
}
fn same(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
}
fn excluded(group: &Group, relative: &[String]) -> bool {
    group.exclude.as_ref().is_some_and(|exclude| {
        exclude.len() == relative.len() && exclude.iter().zip(relative).all(|(p, n)| glob(p, n))
    })
}
fn payload(dir: &File, owner: u32, groups: &[Group], source: bool) -> io::Result<()> {
    'groups: for group in groups {
        let leading = if source {
            group
                .source
                .as_ref()
                .ok_or_else(|| invalid("Host build source is not a package directory"))?
        } else {
            &group.destination
        };
        let mut folder = dir.try_clone()?;
        for part in leading.iter().chain(&group.prefix) {
            let name=match entry(&folder,part)?{Some(name)=>name,None if group.optional_windows_registration=>continue 'groups,None=>return Err(invalid("A declared content directory is missing"))};
            folder = descend(folder, Path::new(&name), Some(owner))?;
        }
        let mut found = false;
        for (i, row) in fs::read_dir(beneath(&folder))?.enumerate() {
            if i >= 4096 {
                return Err(invalid("Content directory too large"));
            }
            let row = row?;
            let name = row.file_name();
            let Some(name) = name.to_str() else { continue };
            let mut relative = group.prefix.clone();
            relative.push(name.into());
            if !glob(&group.pattern, name) || excluded(group, &relative) {
                continue;
            }
            let m = fs::symlink_metadata(row.path())?;
            if group.optional_windows_registration&&(!m.is_file()||m.uid()!=owner||m.mode()&0o022!=0){return Err(invalid("Unsafe Windows registration resource"));}
            if m.is_file() && m.uid() == owner && m.mode() & 0o022 == 0 {
                found = true;
            }
        }
        if !found && !group.optional_windows_registration {
            return Err(invalid("A declared content file group is missing"));
        }
    }
    Ok(())
}
fn layout(dir: &File, owner: u32, physical: &[String]) -> io::Result<()> {
    let mut names = Vec::new();
    for (i, row) in fs::read_dir(beneath(dir))?.enumerate() {
        if i >= 4096 {
            return Err(invalid("Content directory too large"));
        }
        let row = row?;
        if let Some(name) = row.file_name().to_str() {
            let lower = name.to_ascii_lowercase();
            if lower
                .strip_prefix("layout_")
                .and_then(|n| n.strip_suffix(".xml"))
                .is_some_and(crate::core_package_plan::content_id)
            {
                names.push(name.to_owned());
            }
        }
    }
    if names.len() != 1 {
        return Err(invalid("Missing or ambiguous content layout"));
    }
    let xml = text(dir, &names[0], owner)?;
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid("Invalid content layout"))?;
    if doc.root_element().tag_name().name() != "Package" {
        return Err(invalid("Unsupported content layout"));
    }
    let mut groups = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "FileGroup")
    {
        if groups.len() >= 256 || node.ancestors().count() > 18 {
            return Err(invalid("Content layout limit exceeded"));
        }
        let source = node
            .attribute("SourcePath")
            .ok_or_else(|| invalid("Missing content source path"))?;
        if source.is_empty() || source.contains(['*', '?']) || source.chars().any(char::is_control)
        {
            return Err(invalid("Unsupported content source path"));
        }
        let host = source.starts_with("//")
            || source.starts_with("\\\\")
            || (source
                .as_bytes()
                .get(0)
                .is_some_and(u8::is_ascii_alphabetic)
                && source.as_bytes().get(1) == Some(&b':')
                && source
                    .as_bytes()
                    .get(2)
                    .is_some_and(|c| matches!(c, b'/' | b'\\')));
        // A leading parent-relative build path is declaration-only, just like
        // an absolute build path. Never use either as an on-disk coordinate.
        let mut suffix = source;
        while let Some(rest) = suffix.strip_prefix("../").or_else(|| suffix.strip_prefix("..\\")) {
            suffix = rest;
        }
        let parent_relative = suffix != source;
        if parent_relative && (suffix.starts_with(['/', '\\']) || parts(suffix, false)?.is_empty()) {
            return Err(invalid("Unsupported content source path"));
        }
        let destination = node.attribute("DestinationPath");
        if (host || parent_relative) && destination.is_none_or(str::is_empty) {
            return Err(invalid("Build source requires an explicit destination"));
        }
        let source = if host || parent_relative {
            None
        } else {
            Some(parts(source, false)?)
        };
        let destination = parts(destination.unwrap_or(""), true)?;
        let mut include = parts(
            node.attribute("Include")
                .ok_or_else(|| invalid("Missing content include"))?,
            false,
        )?;
        let pattern = include
            .pop()
            .ok_or_else(|| invalid("Missing content filename"))?;
        if destination
            .iter()
            .chain(&include)
            .any(|p| p.contains(['*', '?']))
        {
            return Err(invalid("Unsupported content directory wildcard"));
        }
        let exclude = node
            .attribute("Exclude")
            .filter(|s| !s.is_empty())
            .map(|s| parts(s, false))
            .transpose()?;
        // The pinned Linux streaming SDK can omit Windows PRI/localized shell
        // registration resources. Never exempt Game chunks, config, arbitrary
        // destinations, host paths or any payload group from validation.
        let registration=node.ancestors().any(|n|n.has_tag_name("Chunk")&&n.attribute("Id")==Some("Registration"));
        let optional_windows_registration=registration&&include.is_empty()&&source.as_ref().is_some_and(|s|same(s,&destination))&&((destination.is_empty()&&pattern.eq_ignore_ascii_case("resources.pri"))||(same(&destination,&["resources".into()])&&pattern=="*.*"));
        groups.push(Group {
            optional_windows_registration,
            source,
            destination,
            prefix: include,
            pattern,
            exclude,
        });
    }
    if groups.is_empty() {
        return Err(invalid("Content layout has no file groups"));
    }
    let config = vec!["MicrosoftGame.config".to_owned()];
    let mut declarations = Vec::new();
    for group in &groups {
        if !glob(&group.pattern, &config[0]) {
            continue;
        }
        let mut relative = group.prefix.clone();
        relative.extend(config.clone());
        if excluded(group, &relative) {
            continue;
        }
        let source = group
            .source
            .as_ref()
            .map(|source| source.iter().chain(&relative).cloned().collect::<Vec<_>>());
        let destination = group
            .destination
            .iter()
            .chain(&relative)
            .cloned()
            .collect::<Vec<_>>();
        if source.as_ref().is_some_and(|source| same(source, physical))
            || same(&destination, physical)
        {
            declarations.push((source, destination));
        }
    }
    if declarations.len() != 1 {
        return Err(invalid(
            "Content metadata must have exactly one layout mapping",
        ));
    }
    let (source, destination) = &declarations[0];
    let source_coordinate =
        source.as_ref().is_some_and(|source| same(source, physical)) && same(destination, &config);
    let destination_coordinate = same(destination, physical);
    match (source_coordinate, destination_coordinate) {
        (true, true) => {
            if groups
                .iter()
                .all(|g| g.source.as_ref().is_some_and(|s| same(s, &g.destination)))
            {
                return payload(dir, owner, &groups, true);
            }
            let source = payload(dir, owner, &groups, true);
            let destination = payload(dir, owner, &groups, false);
            match (source, destination) {
                (Ok(()), Ok(())) => {
                    Err(invalid("Content layout has two distinct valid coordinates"))
                }
                (Ok(()), Err(_)) | (Err(_), Ok(())) => Ok(()),
                (Err(e), Err(_)) => Err(e),
            }
        }
        (true, false) => payload(dir, owner, &groups, true),
        (false, true) => payload(dir, owner, &groups, false),
        _ => Err(invalid(
            "Content metadata is not at a declared layout location",
        )),
    }
}
fn verify_inner(
    base: &File,
    addon: &File,
    owner: u32,
    base_id: &str,
    addon_id: &str,
    family: Option<&str>,
    allow_source_only:bool,
) -> io::Result<Value> {
    let base = manifest(&named(base, "MicrosoftGame.config", owner)?)?;
    let (configuration, physical) = configuration(addon, owner,allow_source_only)?;
    let content = manifest(&configuration)?;
    let xml = named(addon, "appxmanifest.xml", owner)?;
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid("Invalid appx manifest"))?;
    let root = doc.root_element();
    let identities: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("Identity"))
        .collect();
    let dependencies: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("Dependencies"))
        .flat_map(|n| {
            n.children()
                .filter(|c| c.has_tag_name("MainPackageDependency"))
        })
        .collect();
    if root.tag_name().name() != "Package"
        || identities.len() != 1
        || dependencies.len() != 1
        || base.store != base_id
        || content.store != addon_id
        || content.publisher != base.publisher
        || content.dependency.as_deref() != Some(&base.name)
        || !content.allowed.iter().any(|p| p == base_id)
        || family.is_some_and(|family| !family.starts_with(&format!("{}_", content.name)))
    {
        return Err(invalid(
            "Downloaded content does not belong to this base game",
        ));
    }
    let identity = identities[0];
    if identity.attribute("Name") != Some(&content.name)
        || identity.attribute("Publisher") != Some(&content.publisher)
        || identity.attribute("Version") != Some(&content.version)
        || dependencies[0].attribute("Name") != Some(&base.name)
    {
        return Err(invalid("Content package identities disagree"));
    }
    layout(addon, owner, &physical)?;
    Ok(
        json!({"name":content.name,"version":content.version,"productId":content.store,"parent":base.store}),
    )
}

/// Only call after full payload validation in an owned, stopped transfer stage.
/// Preserve the exact source XML bytes, never invent or rewrite package identity.
pub(crate) fn materialize_configuration(addon:&File,owner:u32)->io::Result<()>{
    let (configuration,_)=configuration(addon,owner,true)?;if entry(addon,"MicrosoftGame.config")?.is_some(){return Ok(());}
    let mut file=OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags((OFlag::O_NOFOLLOW|OFlag::O_NONBLOCK).bits()).open(beneath(addon).join("MicrosoftGame.config"))?;std::io::Write::write_all(&mut file,configuration.as_bytes())?;file.sync_all()?;addon.sync_all()
}

/// Private incoming stages may have only the layout-declared SRC metadata.
/// Completed legacy/native discovery retains its existing root requirement.
pub(crate) fn verify_staged(base:&File,addon:&File,owner:u32,base_id:&str,addon_id:&str,family:&str)->io::Result<Value>{verify_inner(base,addon,owner,base_id,addon_id,Some(family),true)}
/// Native receipts retain their exact package-family admission.
pub(crate) fn verify(
    base: &File,
    addon: &File,
    owner: u32,
    base_id: &str,
    addon_id: &str,
    family: &str,
) -> io::Result<Value> {
    verify_inner(base, addon, owner, base_id, addon_id, Some(family),false)
}
/// Original completion markers do not contain a package-family claim. Validate
/// all actual package identities/relationships instead of fabricating a receipt.
pub(crate) fn verify_legacy(
    base: &File,
    addon: &File,
    owner: u32,
    base_id: &str,
    addon_id: &str,
) -> io::Result<Value> {
    verify_inner(base, addon, owner, base_id, addon_id, None,false)
}
