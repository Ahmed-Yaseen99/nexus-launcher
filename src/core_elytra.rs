//! An allowlisted standalone Elytra prerequisite declared by a game package.
//! No general manifest command execution, driver control, or online verdict.
use crate::{
    core::{beneath, descend, descend_game_data, directory, invalid, open_windows_package_path, owned_game_data},
    core_install_state::evidence::mount_id,
    core_runtime::Context,
    core_vc_runtime::{Progress, phase, run_quiet_prefix_installer},
    play_context::Shared,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const INSTALLER: &str = "Elytra-Setup.exe";
// First verified self-contained vendor bundle. Pins describe the bundle and
// its output, not the identity of the game that ships the same bytes.
const INSTALLER_SHA256: &str = "eebd0ea0b6d056881132ec41618575283333ab9d0b255a9e40802c8ddb3952f8";
const SERVICE_SHA256: &str = "6f05af8fbe882696b09df55baaee0a342db29aa0799d7aff370b3666262dde7f";
const INSTALLER_LIMIT: u64 = 16 * 1024 * 1024;
const REGISTRY_LIMIT: u64 = 64 * 1024 * 1024;
const WAIT_FOR_DOWNLOAD: &str = "Finish the current download before installing Elytra.";

fn only_child<'a, 'input>(parent: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
    let mut nodes = parent.children().filter(|n| n.has_tag_name(name));
    let first = nodes.next();
    if nodes.next().is_none() { first } else { None }
}

fn plain_attribute<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    let mut matching = node.attributes().filter(|attr| attr.name() == name);
    let attr = matching.next()?;
    if attr.namespace().is_none() && matching.next().is_none() { Some(attr.value()) } else { None }
}

enum Declaration {
    Absent,
    Unsupported,
    Standalone(String),
}

fn elytra_action(node: roxmltree::Node<'_, '_>) -> bool {
    node.has_tag_name("InstallAction") && (
        node.attribute("File").and_then(|file| file.rsplit(['/', '\\']).next())
            .is_some_and(|name| name.eq_ignore_ascii_case(INSTALLER))
        || node.attribute("Name").is_some_and(|name| {
            ["Elytra", "Elytra Anti Cheat", "Elytra Anti-Cheat", "Elytra AntiCheat"]
                .iter().any(|known| name.trim().eq_ignore_ascii_case(known))
        })
    )
}

fn installer_path(folder: &str) -> Option<String> {
    let folder = folder.trim().replace('\\', "/");
    if folder.len() > 400 || folder.split('/').count() > 12 || folder.split('/').any(|p| {
        p.is_empty() || matches!(p, "." | "..") || p.ends_with(['.', ' '])
            || p.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    }) { return None; }
    Some(format!("{folder}/{INSTALLER}"))
}

fn declaration(xml: &str) -> io::Result<Declaration> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| invalid("The game dependency manifest is invalid."))?;
    let root = doc.root_element();
    // Do not consider repair/uninstall entries, arbitrary nested nodes or
    // loose files that happen to have the expected installer name.
    if !root.has_tag_name("Game") || !root.children().filter(|n| n.has_tag_name("DesktopRegistration"))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("CustomInstallActions")))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("InstallActionList")))
        .flat_map(|n| n.children()).any(elytra_action) {
        return Ok(Declaration::Absent);
    }
    let validate = || -> Option<String> {
        let registration = only_child(root, "DesktopRegistration")?;
        let actions = only_child(registration, "CustomInstallActions")?;
        let list = only_child(actions, "InstallActionList")?;
        let folder = only_child(actions, "Folder")?;
        let mut matching = list.children().filter(|n| elytra_action(*n));
        let action = matching.next()?;
        if [root, registration, actions, list, folder, action].iter().any(|n| n.tag_name().namespace().is_some())
            || folder.children().any(|n| n.is_element())
            || action.children().any(|n| n.is_element() || (n.is_text() && !n.text().unwrap_or_default().trim().is_empty()))
            || matching.next().is_some() || !plain_attribute(action, "File")?.eq_ignore_ascii_case(INSTALLER)
            || !plain_attribute(action, "Arguments")?.split_ascii_whitespace().eq(["/install", "/quiet", "/norestart"])
        { return None; }
        let mut folder_text = folder.children().filter(|n| n.is_text());
        let value = folder_text.next()?.text()?;
        if folder_text.next().is_some() { return None; }
        installer_path(value)
    };
    Ok(validate().map_or(Declaration::Unsupported, Declaration::Standalone))
}

fn regular(parent: &File, leaf: &str, owner: u32, mount: u64, limit: u64) -> io::Result<File> {
    let file = OpenOptions::new().read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(parent).join(leaf))?;
    let meta = file.metadata()?;
    if !meta.is_file() || !owned_game_data(&meta, owner) || meta.nlink() != 1
        || meta.len() == 0 || meta.len() > limit || mount_id(&file)? != mount
    {
        return Err(invalid("An Elytra file is outside the verified prefix or game package."));
    }
    Ok(file)
}

struct Installer(Vec<u8>);
pub(crate) struct Preparation(Option<Installer>);

fn probe(path: &Path) -> io::Result<(File, Declaration)> {
    let root = directory(path)?;
    let declared = match crate::core_import::xml(&root, "MicrosoftGame.config")? {
        Some(xml) => declaration(&xml)?,
        None => Declaration::Absent,
    };
    if !matches!(declared, Declaration::Absent) && fs::read_link(beneath(&root))? != path {
        return Err(invalid("The game folder for the Elytra prerequisite changed."));
    }
    Ok((root, declared))
}

fn verified_installer(root: &File, relative: &str) -> io::Result<Installer> {
    let owner = fs::metadata("/proc/self")?.uid();
    if !owned_game_data(&root.metadata()?, owner) {
        return Err(invalid("The game folder for the Elytra prerequisite is not owned or is writable by everyone."));
    }
    let mount = mount_id(root)?;
    let (_, file) = open_windows_package_path(root, relative, owner, true,
        |dir, name| regular(dir, name, owner, mount, INSTALLER_LIMIT))
        .map_err(|_| invalid("The Elytra installer is missing or unsafe. Verify the game installation."))?;
    let mut bytes = Vec::new();
    file.take(INSTALLER_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > INSTALLER_LIMIT || !bytes.starts_with(b"MZ")
        || format!("{:x}", Sha256::digest(&bytes)) != INSTALLER_SHA256
    {
        return Err(invalid("The bundled Elytra installer is not a verified version. Update Nexus or verify the game installation. No installer was run."));
    }
    Ok(Installer(bytes))
}

fn registry_value<'a>(registry: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let (mut found_section, mut in_section, mut value) = (false, false, None);
    for line in registry.lines() {
        let line = line.trim();
        if let Some((name, _)) = line.strip_prefix('[').and_then(|name| name.split_once(']')) {
            in_section = name.eq_ignore_ascii_case(section);
            if in_section && std::mem::replace(&mut found_section, true) { return None; }
        } else if in_section {
            if let Some((name, data)) = line.split_once('=') {
                if name.eq_ignore_ascii_case(key) && value.replace(data).is_some() { return None; }
            }
        }
    }
    value
}

fn registry_ready(registry: &str) -> bool {
    if !registry.starts_with("WINE REGISTRY Version 2\n") { return false; }
    let Some(active) = registry_value(registry, r"System\\Select", r#""Current""#)
        .and_then(|s| s.strip_prefix("dword:"))
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .filter(|id| (1..=999).contains(id)) else { return false; };
    let service = format!(r"System\\ControlSet{active:03}\\Services\\Elytra.Service");
    let image = registry_value(registry, &service, r#""ImagePath""#).is_some_and(|s| {
        let s = s.strip_prefix("str(2):").unwrap_or(s);
        s.eq_ignore_ascii_case(r#""C:\\Program Files\\Elytra\\service.exe""#)
            || s.eq_ignore_ascii_case(r#""\"C:\\Program Files\\Elytra\\service.exe\"""#)
    });
    let certs = r"Software\\Elytra\\TrustedCerts";
    image && registry_value(registry, &service, r#""Start""#) == Some("dword:00000003")
        && registry_value(registry, certs, r#""01937144928E202ACC64D3431D790D297E65FC7F""#)
            .is_some_and(|s| s.starts_with(r#""CN=Embark Studios AB,"#))
        && registry_value(registry, certs, r#""AB9527FA0A67115A28799C0D7551BBE42190A0EE""#)
            .is_some_and(|s| s.starts_with(r#""CN=Vaiiya Corporate Limited,"#))
}

fn installed_with_service_hash(compat: &Path, service_sha256: &str) -> io::Result<bool> {
    let ready = || -> io::Result<bool> {
        let owner = fs::metadata("/proc/self")?.uid();
        let compat = directory(compat)?;
        let meta = compat.metadata()?;
        if meta.uid() != owner || meta.mode() & 0o022 != 0 { return Err(invalid("The Elytra prefix could not be verified.")); }
        let prefix = descend(compat, Path::new("pfx"), Some(owner))?;
        let mount = mount_id(&prefix)?;
        let service = descend_game_data(prefix.try_clone()?, Path::new("drive_c/Program Files/Elytra"), owner)?;
        let file = regular(&service, "service.exe", owner, mount, INSTALLER_LIMIT)?;
        let mut service_bytes = Vec::new();
        file.take(INSTALLER_LIMIT + 1).read_to_end(&mut service_bytes)?;
        if service_bytes.len() as u64 > INSTALLER_LIMIT || !service_bytes.starts_with(b"MZ")
            || format!("{:x}", Sha256::digest(&service_bytes)) != service_sha256 { return Ok(false); }
        let mut registry = String::new();
        regular(&prefix, "system.reg", owner, mount, REGISTRY_LIMIT)?.take(REGISTRY_LIMIT+1).read_to_string(&mut registry)?;
        Ok(registry.len() as u64 <= REGISTRY_LIMIT && registry_ready(&registry))
    };
    match ready() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

fn installed(compat: &Path) -> io::Result<bool> {
    installed_with_service_hash(compat, SERVICE_SHA256)
}

pub(crate) fn status(path: &Path, context: Option<&Context>, isolated: bool) -> Option<&'static str> {
    let (root, action) = probe(path).ok()?;
    let relative = match action {
        Declaration::Absent => return None,
        Declaration::Unsupported => return Some("unavailable"),
        Declaration::Standalone(relative) => relative,
    };
    let Some(context) = context else { return Some("unavailable"); };
    if isolated || context.runtime.legacy { return Some("runtime-required"); }
    Some(match installed(&context.paths.compatibility) {
        Ok(true) => "installed",
        Ok(false) if verified_installer(&root,&relative).is_ok() => "install-on-play",
        _ => "unavailable",
    })
}

pub(crate) fn for_play(path: &Path, context: &Context, borrowed_download: bool) -> io::Result<Option<Preparation>> {
    if context.runtime.legacy { return Ok(None); }
    let (root, action) = probe(path)?;
    let relative = match action {
        Declaration::Absent => return Ok(None),
        Declaration::Unsupported => return Err(invalid("This game declares an unsupported Elytra install action. No installer was run.")),
        Declaration::Standalone(relative) => relative,
    };
    if installed(&context.paths.compatibility)? { return Ok(Some(Preparation(None))); }
    if borrowed_download { return Err(invalid(WAIT_FOR_DOWNLOAD)); }
    Ok(Some(Preparation(Some(verified_installer(&root, &relative)?))))
}

/// Called only inside Play while the captured managed runtime and exact
/// prepared prefix are locked. The original game package is read-only here.
pub(crate) fn after_prepare(
    preparation: Option<Preparation>, plan: &Shared, scratch: &Path,
    display: &[(&'static str, OsString)], borrowed_download: bool,
    cancel: &AtomicBool, progress: &Progress,
) -> io::Result<()> {
    let Some(preparation) = preparation else { return Ok(()); };
    install_if_needed(preparation, plan, scratch, display, borrowed_download, cancel, progress, installed)
}

fn install_if_needed(
    preparation: Preparation, plan: &Shared, scratch: &Path,
    display: &[(&'static str, OsString)], borrowed_download: bool,
    cancel: &AtomicBool, progress: &Progress,
    is_installed: impl Fn(&Path) -> io::Result<bool>,
) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted,"Elytra preparation cancelled."));
    }
    if is_installed(&plan.compat)? { return Ok(()); }
    if borrowed_download { return Err(invalid(WAIT_FOR_DOWNLOAD)); }
    let Preparation(Some(Installer(bytes))) = preparation else {
        return Err(invalid("Elytra changed during prefix preparation. Try Play again."));
    };
    let stage = tempfile::Builder::new().prefix("elytra-")
        .permissions(fs::Permissions::from_mode(0o700)).tempdir_in(scratch)?;
    let executable = stage.path().join(INSTALLER);
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&executable)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    let status = run_quiet_prefix_installer(plan, &executable, display, cancel, progress, "Elytra")?;
    if !status.success() {
        return Err(io::Error::other(format!("The official Elytra installer did not complete successfully ({status}). The game was not started.")));
    }
    if !is_installed(&plan.compat)? {
        return Err(invalid("Elytra exited without a complete prefix installation. The game was not started."));
    }
    phase(progress, "");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, path::PathBuf, sync::{Arc, Mutex}};

    const MANIFEST: &str = r#"<Game><Identity Name="DifferentStudio.LabGame" Publisher="CN=Different Studio"/><StoreId>OTHER0000001</StoreId><DesktopRegistration><CustomInstallActions><Folder>Redist\Services</Folder><InstallActionList><InstallAction File="AntiCheatInstaller.exe" Arguments="--no-gui --install"/><InstallAction File="Elytra-Setup.exe" Arguments="/install /quiet /norestart"/></InstallActionList><RepairActionList><RepairAction File="Elytra-Setup.exe" Arguments="/repair /quiet /norestart"/></RepairActionList></CustomInstallActions></DesktopRegistration></Game>"#;
    const REGISTRY: &str = r#"WINE REGISTRY Version 2

[Software\\Elytra\\TrustedCerts] 12345
"01937144928E202ACC64D3431D790D297E65FC7F"="CN=Embark Studios AB, O=Embark Studios AB"
"AB9527FA0A67115A28799C0D7551BBE42190A0EE"="CN=Vaiiya Corporate Limited, O=Vaiiya Corporate Limited"

[System\\ControlSet001\\Services\\Elytra.Service] 12345
"ImagePath"=str(2):"\"C:\\Program Files\\Elytra\\service.exe\""
"Start"=dword:00000003

[System\\Select] 12345
"Current"=dword:00000001
"#;

    #[test]
    fn manifest_action_drives_detection_independently_of_the_title() {
        assert!(matches!(declaration(MANIFEST).unwrap(), Declaration::Standalone(path) if path == "Redist/Services/Elytra-Setup.exe"));
        let repair_only = MANIFEST.replace(r#"<InstallAction File="Elytra-Setup.exe" Arguments="/install /quiet /norestart"/>"#, "");
        assert!(matches!(declaration(&repair_only).unwrap(), Declaration::Absent));
        assert!(matches!(declaration("<Game/>" ).unwrap(), Declaration::Absent));
        for changed in [
            MANIFEST.replace(r"<Folder>Redist\Services", "<Folder>../Installers"),
            MANIFEST.replace(r"<Folder>Redist\Services", r"<Folder>C:\Redist"),
            MANIFEST.replace(r"<Folder>Redist\Services", r"<Folder>\\server\share"),
            MANIFEST.replace("File=\"Elytra-Setup.exe\"", "File=\"../Elytra-Setup.exe\""),
            MANIFEST.replace("File=\"Elytra-Setup.exe\"", "File=\"different.exe\" Name=\"Elytra Anti Cheat\""),
            MANIFEST.replace("Arguments=\"/install /quiet /norestart\"", "Arguments=\"/uninstall /quiet /norestart\""),
            MANIFEST.replace("</InstallActionList>", r#"<InstallAction File="ELYTRA-SETUP.EXE" Arguments="/install /quiet /norestart"/></InstallActionList>"#),
            MANIFEST.replace(r"<Folder>Redist\Services", r"<Folder>Redist\Services<Extra/>"),
            MANIFEST.replace(r"<Folder>Redist\Services", r"<Folder>Redist<!-- other text -->\Services"),
            MANIFEST.replace(r"<Folder>Redist\Services", r#"<Folder xmlns="urn:not-a-gdk-manifest">Redist\Services"#),
            MANIFEST.replace(r#"Arguments="/install /quiet /norestart"/>"#, r#"Arguments="/install /quiet /norestart"><Extra/></InstallAction>"#),
            MANIFEST.replace(r#"File="Elytra-Setup.exe""#, r#"xmlns:ext="urn:foreign" ext:File="Elytra-Setup.exe""#),
            MANIFEST.replace(r#"Arguments="/install /quiet /norestart""#, r#"xmlns:ext="urn:foreign" ext:Arguments="/install /quiet /norestart""#),
            MANIFEST.replace(r#"File="Elytra-Setup.exe""#, r#"File="Elytra-Setup.exe" xmlns:ext="urn:foreign" ext:File="Other.exe""#),
        ] { assert!(matches!(declaration(&changed).unwrap(), Declaration::Unsupported), "{changed}"); }
    }

    #[test]
    fn changed_and_aliased_binaries_are_not_admitted_as_installers() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("MicrosoftGame.config"), MANIFEST).unwrap();
        fs::create_dir_all(root.path().join("redist/SERVICES")).unwrap();
        let exe = root.path().join("redist/SERVICES/elytra-setup.EXE");
        let (package, Declaration::Standalone(relative)) = probe(root.path()).unwrap() else { panic!("expected a declaration"); };
        fs::write(&exe, b"MZ not the signed game payload").unwrap();
        assert!(verified_installer(&package,&relative).err().unwrap().to_string().contains("not a verified version"));
        let alias = root.path().join("other.exe");
        fs::rename(&exe, &alias).unwrap();
        symlink(alias, &exe).unwrap();
        assert!(verified_installer(&package,&relative).err().unwrap().to_string().contains("missing or unsafe"));
    }

    #[test]
    fn presence_is_not_success_without_scoped_service_and_both_certificate_entries() {
        assert!(registry_ready(REGISTRY));
        assert!(!registry_ready(&REGISTRY.replace("Elytra.Service", "SomeOther.Service")));
        assert!(!registry_ready(&REGISTRY.replace("service.exe", "other.exe")));
        assert!(!registry_ready(&REGISTRY.replace("dword:00000003", "dword:00000004")));
        assert!(!registry_ready(&REGISTRY.replace("dword:00000001", "dword:00000002")));
        assert!(!registry_ready(&REGISTRY.replace("CN=Embark Studios AB", "CN=Not Embark")));
        assert!(!registry_ready(&REGISTRY.replace("CN=Vaiiya Corporate Limited", "CN=Not Vaiiya")));
    }

    fn write_script(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn prepare_installs_only_to_the_captured_prefix_and_warm_play_is_a_no_op() {
        let slot = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let root = slot.path().join("runtime");
        let compat = slot.path().join("game prefix");
        let home = slot.path().join("home");
        let scratch = slot.path().join("scratch");
        for path in [&root, &compat, &home, &scratch] {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let prefix = compat.join("pfx");
        let save = prefix.join("drive_c/Saves/sentinel.sav");
        fs::create_dir_all(save.parent().unwrap()).unwrap();
        fs::write(&save, b"original-save").unwrap();
        fs::create_dir_all(root.join("files/bin")).unwrap();
        write_script(&root.join("files/bin/wineserver"), "#!/bin/sh\n[ \"$1\" = -w ]\n");
        write_script(&root.join("proton"), &format!(r#"#!/bin/sh
set -eu
[ "$#" = 5 ] && [ "$1" = run ] && [ "$3" = /install ] && [ "$4" = /quiet ] && [ "$5" = /norestart ]
[ "${{2##*/}}" = Elytra-Setup.exe ] && [ "$PWD" = "${{2%/*}}" ]
[ -z "${{XODUS_ACCOUNT_HASH-}}${{LD_PRELOAD-}}" ]
/bin/grep -qx 'only the synthetic installer' "$2"
printf 'attempt\n' >> "$WINEPREFIX/calls"
if [ -f "$WINEPREFIX/return-error" ]; then exit 19; fi
if [ -f "$WINEPREFIX/would-register" ]; then
    /bin/mkdir -p "$WINEPREFIX/drive_c/Program Files/Elytra"
    printf 'MZ fixture\n' > "$WINEPREFIX/drive_c/Program Files/Elytra/service.exe"
    /bin/cat > "$WINEPREFIX/system.reg" <<'REGISTRY'
{REGISTRY}
REGISTRY
fi
"#));
        let plan = Shared::capture(&root, &compat, &home, false, String::new()).unwrap();
        let cancel = AtomicBool::new(false);
        let progress = Arc::new(Mutex::new(String::new()));
        let run = |borrowed| install_if_needed(Preparation(Some(Installer(b"only the synthetic installer\n".to_vec()))),
            &plan, &scratch, &[], borrowed, &cancel, &progress, |path| {
                installed_with_service_hash(path, &format!("{:x}", Sha256::digest(b"MZ fixture\n")))
            });
        assert!(run(true).err().unwrap().to_string().contains("Finish the current download"));
        assert!(!prefix.join("calls").exists());
        assert!(run(false).err().unwrap().to_string().contains("without a complete"));
        fs::write(prefix.join("return-error"), b"").unwrap();
        assert!(run(false).err().unwrap().to_string().contains("did not complete successfully"));
        fs::remove_file(prefix.join("return-error")).unwrap();
        fs::write(prefix.join("would-register"), b"").unwrap();
        run(false).unwrap();
        run(true).unwrap();
        assert_eq!(fs::read_to_string(prefix.join("calls")).unwrap().lines().count(), 3);
        assert_eq!(fs::read(save).unwrap(), b"original-save");
        assert_eq!(fs::read_dir(scratch).unwrap().count(), 0);
        assert!(progress.lock().unwrap().is_empty());
    }

    #[test]
    #[ignore = "requires the verified original Store package mounted read-only; never launches it"]
    fn original_store_package_supplies_verified_installer() {
        let path = PathBuf::from(std::env::var_os("NEXUS_ELYTRA_READONLY_GAME").expect("read-only package path"));
        let (package, Declaration::Standalone(relative)) = probe(&path).unwrap() else { panic!("expected a declaration"); };
        let installer = verified_installer(&package, &relative).unwrap();
        assert_eq!(installer.0.len(), 3_125_896);

        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path();
        fs::create_dir_all(path.join("redist/Services")).unwrap();
        fs::write(path.join("redist/Services/Elytra-Setup.exe"), &installer.0).unwrap();
        let context = Context {
            runtime: crate::core_runtime::Resolved {
                family: "nexus".into(), root: path.to_owned(), wine: path.join("unused"),
                source_commit: String::new(), build_id: None, manifest_sha256: String::new(),
                prefix_schema: None, legacy: false,
            },
            identity: crate::core_prefix::Identity::Game,
            paths: crate::core_prefix::Paths { compatibility: path.join("unused-prefix"), legacy_wine: path.join("unused-wine") },
            data_root: path.to_owned(), game_id: "different-game".into(), selection: "nexus".into(), managed_import: false,
        };
        // A loose file is not a declaration, even if its digest is trusted.
        assert!(for_play(path, &context, false).unwrap().is_none());
        fs::write(path.join("MicrosoftGame.config"), MANIFEST).unwrap();
        assert!(matches!(for_play(path, &context, false).unwrap(), Some(Preparation(Some(_)))));
        assert!(!context.paths.compatibility.exists(), "verification is read-only");
    }

    #[test]
    #[ignore = "requires a previously provisioned ARC prefix mounted read-only; never launches it"]
    fn original_elytra_registration_and_service_are_recognized() {
        let path = PathBuf::from(std::env::var_os("NEXUS_ELYTRA_READONLY_PREFIX").expect("read-only prefix path"));
        assert!(installed(&path).unwrap());
    }
}
