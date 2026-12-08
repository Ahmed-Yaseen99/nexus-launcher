use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::{symlink, PermissionsExt}, path::PathBuf};
const BASE: &str = "BASE00000001";
const ADDON: &str = "ADDON0000001";
const CONTENT: &str = "12345678-1234-abcd-9876-123456789abc";
const SOURCE_LAYOUT: &str = r#"<Package><FileGroup SourcePath="SRC" Include="MicrosoftGame.config"/><FileGroup SourcePath="SRC" Include="*.pak"/></Package>"#;
struct Fixture {
    _root: tempfile::TempDir,
    game: Value,
    base: PathBuf,
    addon: PathBuf,
}
impl Fixture {
    fn new(layout: &str, src_config: bool, payload: &[&str]) -> Self {
        let root = tempfile::Builder::new()
            .prefix("legacy-content-check-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private"))
            .unwrap();
        let base = root.path().join("base");
        let data = root.path().join("data");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&data).unwrap();
        let game = json!({"origin":"import","id":"fixture-parent","path":base,"storeId":BASE,"importedRuntimeContext":{"dataRoot":data}});
        let mut hash = Sha256::new();
        hash.update(b"fixture-parent\0");
        hash.update(base.to_str().unwrap().as_bytes());
        let key = format!("{:x}", hash.finalize())[..32].to_owned();
        let addon = data.join("content").join(key).join(ADDON);
        fs::create_dir_all(&addon).unwrap();
        let base_xml=format!("<Game><Identity Name=\"Fixture.Base\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>{BASE}</StoreId></Game>");
        let xml=format!("<Game><Identity Name=\"Fixture.Content\" Publisher=\"CN=Fixture\" Version=\"1.2.3.4\"/><StoreId>{ADDON}</StoreId><AllowedProducts><AllowedProduct>{BASE}</AllowedProduct></AllowedProducts><DesktopRegistration><MainPackageDependency Name=\"Fixture.Base\"/></DesktopRegistration></Game>");
        fs::write(base.join("MicrosoftGame.config"), base_xml).unwrap();
        fs::write(base.join("original.sav"), b"original base bytes").unwrap();
        fs::write(addon.join("MicrosoftGame.config"), &xml).unwrap();
        if src_config {
            fs::create_dir_all(addon.join("SRC")).unwrap();
            fs::write(addon.join("SRC/MicrosoftGame.config"), &xml).unwrap();
        }
        fs::write(addon.join("appxmanifest.xml"),"<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\"><Identity Name=\"Fixture.Content\" Publisher=\"CN=Fixture\" Version=\"1.2.3.4\"/><Dependencies><MainPackageDependency Name=\"Fixture.Base\"/></Dependencies></Package>").unwrap();
        fs::write(addon.join(format!("layout_{CONTENT}.xml")), layout).unwrap();
        fs::write(addon.join(MARKER),serde_json::to_vec(&json!({"schema":1,"productId":ADDON,"contentId":CONTENT,"parent":BASE,"name":"Fixture.Content","version":"1.2.3.4"})).unwrap()).unwrap();
        for file in payload {
            let path = addon.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture payload").unwrap();
        }
        Self {
            _root: root,
            game,
            base,
            addon,
        }
    }
    fn preserved(&self) {
        assert_eq!(
            fs::read(self.base.join("original.sav")).unwrap(),
            b"original base bytes"
        );
    }
}

#[test]
fn legacy_dlc_accepts_group_writable_containers_but_requires_protected_marker() {
    let f = Fixture::new(SOURCE_LAYOUT, true, &["SRC/data.pak"]);
    let marker = f.addon.join(MARKER);
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    let data = Path::new(f.game["importedRuntimeContext"]["dataRoot"].as_str().unwrap());
    for path in f.addon.ancestors().take_while(|path| path.starts_with(data)) {
        fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
    }
    assert_eq!(roots(&f.game).unwrap().products, vec![ADDON]);
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o664)).unwrap();
    assert!(roots(&f.game).unwrap().products.is_empty());
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(data.join("content"), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(roots(&f.game).is_err());
    f.preserved();
}
#[test]
fn legacy_content_completed_markers_supply_only_scoped_discovery_roots() {
    let f = Fixture::new(SOURCE_LAYOUT, true, &["SRC/data.pak"]);
    let before = f.game.clone();
    let stamp = fs::read(f.addon.join(MARKER)).unwrap();
    let found = roots(&f.game).unwrap();
    assert_eq!(found.products, vec![ADDON]);
    assert_eq!(found.protected_bucket.as_deref(), f.addon.parent());
    assert_eq!(
        found.paths,
        vec![format!(
            "Z:{}",
            f.addon.to_str().unwrap().replace('/', "\\")
        )]
    );
    assert_eq!(f.game, before);
    assert_eq!(fs::read(f.addon.join(MARKER)).unwrap(), stamp);
    f.preserved();
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let base = directory(&f.base).unwrap();
    let addon = directory(&f.addon).unwrap();
    assert!(crate::core_content_files::verify(
        &base,
        &addon,
        owner,
        BASE,
        ADDON,
        "Other.Package_hash"
    )
    .is_err());
    assert!(crate::core_content_files::verify(
        &base,
        &addon,
        owner,
        BASE,
        ADDON,
        "Fixture.Content_hash"
    )
    .is_ok());
}

#[test]
fn legacy_content_stale_optional_directory_supplies_no_protected_bucket() {
    let mut f=Fixture::new(SOURCE_LAYOUT,true,&["SRC/data.pak"]);
    let alternative=f._root.path().join("stale-data");
    fs::create_dir(&alternative).unwrap();
    f.game["importedRuntimeContext"]["dataRoot"]=json!(alternative);
    assert!(roots(&f.game).unwrap().protected_bucket.is_none());
    fs::write(alternative.join("content"), b"not a directory").unwrap();
    assert!(roots(&f.game).ok().and_then(|roots|roots.protected_bucket).is_none());
    f.preserved();
}
#[test]
fn legacy_content_destination_coordinates_do_not_open_host_build_paths() {
    let layout = r#"<Package><FileGroup SourcePath="D:\build\metadata" DestinationPath="." Include="MicrosoftGame.config"/><FileGroup SourcePath="D:\build\payload" DestinationPath="Data" Include="*.pak"/></Package>"#;
    let f = Fixture::new(layout, false, &["Data/data.pak"]);
    assert_eq!(roots(&f.game).unwrap().products, vec![ADDON]);
    f.preserved();
}
const PARENT_BUILD_LAYOUT: &str = r#"<Package><FileGroup SourcePath="." DestinationPath="." Include="MicrosoftGame.config"/><FileGroup SourcePath="..\..\Stalker2\Plugins\gamefeatures\S2_DLC1\Content\Paks\WinGDK" DestinationPath="\Stalker2\Plugins\gamefeatures\S2_DLC1\Content\Paks\WinGDK" Include="S2_DLC1Stalker2-WinGDK.pak"/></Package>"#;
const DEPLOYED_PAK: &str = "Stalker2/Plugins/gamefeatures/S2_DLC1/Content/Paks/WinGDK/S2_DLC1Stalker2-WinGDK.pak";

fn verify_stage(f: &Fixture) -> io::Result<Value> {
    crate::core_content_files::verify_staged(
        &directory(&f.base)?, &directory(&f.addon)?, fs::metadata("/proc/self")?.uid(),
        BASE, ADDON, "Fixture.Content_hash",
    )
}

#[test]
fn legacy_content_parent_build_source_uses_only_deployed_coordinates() {
    for layout in [PARENT_BUILD_LAYOUT.to_owned(), PARENT_BUILD_LAYOUT.replace('\\', "/")] {
        let f = Fixture::new(&layout, false, &[DEPLOYED_PAK]);
        assert_eq!(verify_stage(&f).unwrap()["productId"], ADDON);
        assert_eq!(roots(&f.game).unwrap().products, vec![ADDON]);
        assert_eq!(fs::read_to_string(f.addon.join(format!("layout_{CONTENT}.xml"))).unwrap(), layout);
        assert_eq!(fs::read(f.addon.join(DEPLOYED_PAK)).unwrap(), b"fixture payload");
        f.preserved();
    }
}

#[test]
fn legacy_content_parent_build_source_cannot_escape_or_substitute_payload() {
    let destination = r#" DestinationPath="\Stalker2\Plugins\gamefeatures\S2_DLC1\Content\Paks\WinGDK""#;
    let include = r#"Include="S2_DLC1Stalker2-WinGDK.pak""#;
    let invalid = [
        PARENT_BUILD_LAYOUT.replace(destination, ""),
        PARENT_BUILD_LAYOUT.replace(destination, r#" DestinationPath="""#),
        PARENT_BUILD_LAYOUT.replace(destination, r#" DestinationPath="..\WinGDK""#),
        PARENT_BUILD_LAYOUT.replace(include, r#"Include="..\S2_DLC1Stalker2-WinGDK.pak""#),
        PARENT_BUILD_LAYOUT.replace(include, &format!(r#"{include} Exclude="..\other.pak""#)),
        PARENT_BUILD_LAYOUT.replace(r"..\..\Stalker2", r"..\D:\Stalker2"),
        PARENT_BUILD_LAYOUT.replace(r"..\..\Stalker2", r"..\\Stalker2"),
        PARENT_BUILD_LAYOUT.replace(r"..\..\Stalker2", r"other\..\Stalker2"),
    ];
    for layout in invalid {
        let f = Fixture::new(&layout, false, &[DEPLOYED_PAK]);
        assert!(verify_stage(&f).is_err(), "{layout}");
        assert!(roots(&f.game).unwrap().paths.is_empty(), "{layout}");
        f.preserved();
    }
    let f = Fixture::new(PARENT_BUILD_LAYOUT, false, &[]);
    let outside = f.addon.parent().unwrap().parent().unwrap().join(DEPLOYED_PAK);
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, b"source-only data outside the package").unwrap();
    assert!(verify_stage(&f).is_err());
    fs::create_dir_all(f.addon.join(DEPLOYED_PAK).parent().unwrap()).unwrap();
    symlink(&outside, f.addon.join(DEPLOYED_PAK)).unwrap();
    assert!(verify_stage(&f).is_err());
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
}

#[test]
fn legacy_content_never_mixes_coordinates_or_accepts_two_valid_interpretations() {
    let mixed = r#"<Package><FileGroup SourcePath="SRC" Include="MicrosoftGame.config"/><FileGroup SourcePath="SRC" DestinationPath="Data" Include="one.pak"/><FileGroup SourcePath="Second" DestinationPath="Data" Include="two.pak"/></Package>"#;
    let f = Fixture::new(mixed, true, &["SRC/one.pak", "Data/two.pak"]);
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
    let ambiguous = r#"<Package><FileGroup SourcePath="." DestinationPath="." Include="MicrosoftGame.config"/><FileGroup SourcePath="SRC" DestinationPath="Data" Include="*.pak"/></Package>"#;
    let f = Fixture::new(ambiguous, false, &["SRC/data.pak", "Data/data.pak"]);
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
}
#[test]
fn legacy_content_incomplete_foreign_conflicting_or_excluded_payload_stays_uninstalled() {
    let f = Fixture::new(SOURCE_LAYOUT, true, &["SRC/data.pak"]);
    let mut stamp: Value =
        serde_json::from_slice(&fs::read(f.addon.join(MARKER)).unwrap()).unwrap();
    stamp["parent"] = "OTHER0000001".into();
    fs::write(f.addon.join(MARKER), serde_json::to_vec(&stamp).unwrap()).unwrap();
    assert!(roots(&f.game).unwrap().paths.is_empty());
    stamp["parent"] = BASE.into();
    stamp["version"] = "9.0.0.0".into();
    fs::write(f.addon.join(MARKER), serde_json::to_vec(&stamp).unwrap()).unwrap();
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
    let f = Fixture::new(SOURCE_LAYOUT, true, &["SRC/data.pak"]);
    fs::write(
        f.addon.join("SRC/MicrosoftGame.config"),
        b"conflicting metadata",
    )
    .unwrap();
    assert!(roots(&f.game).unwrap().paths.is_empty());
    let layout = r#"<Package><FileGroup SourcePath="SRC" Include="MicrosoftGame.config"/><FileGroup SourcePath="SRC" Include="*.pak" Exclude="*.pak"/></Package>"#;
    let f = Fixture::new(layout, true, &["SRC/data.pak"]);
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
}
#[test]
#[ignore = "explicit existing-profile read-only check; no launch or license request"]
fn legacy_content_actual_imported_registry_read_only() {
    let profile = std::path::PathBuf::from(
        std::env::var_os("NEXUS_CONTENT_PROFILE").expect("explicit profile required"),
    );
    let id = std::env::var("NEXUS_CONTENT_GAME").expect("explicit game required");
    let before = crate::core::snapshot(&profile).unwrap();
    let game = before["games"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == id)
        .unwrap();
    let found = roots(game).unwrap();
    let after = crate::core::snapshot(&profile).unwrap();
    assert_eq!(before["games"], after["games"]);
    assert_eq!(before["settings"], after["settings"]);
    assert_eq!(found.paths.len(), found.products.len());
    eprintln!("[native-content-readonly] validated-file-roots={} metadata-hints={} game-or-license-started=false",found.paths.len(),found.products.len());
}
#[test]
fn legacy_content_directory_symlinks_and_other_game_namespaces_cannot_leak_roots() {
    let layout = r#"<Package><FileGroup SourcePath="SRC" Include="MicrosoftGame.config"/><FileGroup SourcePath="Escape" Include="*.pak"/></Package>"#;
    let f = Fixture::new(layout, true, &[]);
    let outside = f._root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("data.pak"), b"not admitted").unwrap();
    symlink(&outside, f.addon.join("Escape")).unwrap();
    assert!(roots(&f.game).unwrap().paths.is_empty());
    f.preserved();
    let f = Fixture::new(SOURCE_LAYOUT, true, &["SRC/data.pak"]);
    let mut other = f.game.clone();
    other["id"] = "other-game".into();
    assert!(roots(&other).unwrap().paths.is_empty());
    assert_eq!(roots(&f.game).unwrap().products, vec![ADDON]);
    f.preserved();
}
