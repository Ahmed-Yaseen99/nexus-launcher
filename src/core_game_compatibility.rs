//! Descriptive local metadata only. Never changes the manifest executable,
//! launch eligibility, runtime environment, or any anti-cheat setting.
use crate::{
    core::{beneath, descend, descend_game_data, directory, owned_game_data},
    core_install_state::evidence::mount_id,
};
use nix::fcntl::OFlag;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const SETTINGS_LIMIT: u64 = 64 * 1024;
const LAYOUTS: [&str; 2] = ["EasyAntiCheat", "EasyAntiCheat_EOS"];

pub(super) fn installed(profile: &Path, game: &Value, id: &str, path: &Path) -> Option<Value> {
    let owner = fs::metadata("/proc/self").ok()?.uid();
    let root = if game["origin"] == "import" {
        let root = descend(
            directory(Path::new("/")).ok()?,
            path.strip_prefix("/").ok()?,
            None,
        )
        .ok()?;
        let metadata = root.metadata().ok()?;
        if game["importIdentity"]["device"].as_u64() != Some(metadata.dev())
            || game["importIdentity"]["inode"].as_u64() != Some(metadata.ino())
        {
            return None;
        }
        root
    } else {
        let profile = crate::core::profile_directory(profile, owner).ok()?;
        let (receipt, root) = crate::core_install_state::parent_game(&profile, owner, id).ok()?;
        if receipt["base"] != game["storeId"]
            || receipt["library"] != game["library"]
            || receipt["offer"] != game["offerProductId"]
        {
            return None;
        }
        root
    };
    if fs::read_link(beneath(&root)).ok()? != path {
        return None;
    }
    inspect(&root, owner)
}

fn read_file(dir: &File, leaf: &str, owner: u32, mount: u64) -> Option<File> {
    if mount_id(dir).ok()? != mount {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(leaf))
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file()
        && owned_game_data(&meta, owner)
        && meta.nlink() == 1
        && mount_id(&file).ok()? == mount)
        .then_some(file)
}
fn relative_executable(value: &str) -> Option<String> {
    let normalized = value.replace('\\', "/");
    if normalized.len() > 512
        || normalized.split('/').count() > 16
        || !normalized.to_ascii_lowercase().ends_with(".exe")
        || normalized.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part
                    .chars()
                    .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        })
    {
        return None;
    }
    Some(normalized)
}

fn inspect(root: &File, owner: u32) -> Option<Value> {
    let info = root.metadata().ok()?;
    if !owned_game_data(&info, owner) {
        return None;
    }
    let mount = mount_id(root).ok()?;
    LAYOUTS.into_iter().find_map(|layout| {
        let directory = descend_game_data(root.try_clone().ok()?, Path::new(layout), owner).ok()?;
        let settings = read_file(&directory, "Settings.json", owner, mount)?;
        if settings.metadata().ok()?.len() > SETTINGS_LIMIT {
            return None;
        }
        let mut bytes = Vec::new();
        settings
            .take(SETTINGS_LIMIT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > SETTINGS_LIMIT {
            return None;
        }
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let relative = relative_executable(value.as_object()?.get("executable")?.as_str()?)?;
        let target = Path::new(&relative);
        let header = (|| -> Option<[u8; 2]> {
            let parents = descend_game_data(root.try_clone().ok()?, target.parent()?, owner).ok()?;
            let mut executable = read_file(&parents, target.file_name()?.to_str()?, owner, mount)?;
            let mut magic = [0; 2];
            executable.read_exact(&mut magic).ok()?;
            Some(magic)
        })();
        let status = match header {
            Some([b'M', b'Z']) => "windows-header",
            Some(_) => "non-standard-header",
            None => "unverified-target",
        };
        // No executable name, file contents, or assumptions about encryption or online support.
        Some(json!({"antiCheat":"easy-anti-cheat","target":status}))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fixture(layout: &str, target: &str) -> (tempfile::TempDir, File, u32) {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join(layout)).unwrap();
        fs::write(
            fixture.path().join(layout).join("Settings.json"),
            json!({"executable":target}).to_string(),
        )
        .unwrap();
        let root = directory(fixture.path()).unwrap();
        let owner = root.metadata().unwrap().uid();
        (fixture, root, owner)
    }

    #[test]
    fn game_compatibility_detects_both_layouts_without_claiming_online_support() {
        for (layout, magic, status) in [
            ("EasyAntiCheat", b"MZ", "windows-header"),
            ("EasyAntiCheat_EOS", b"XX", "non-standard-header"),
        ] {
            let (fixture, root, owner) = fixture(layout, "Game\\Binaries\\internal.exe");
            let dir = fixture.path().join("Game/Binaries");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("internal.exe"), magic).unwrap();
            assert_eq!(
                inspect(&root, owner).unwrap(),
                json!({"antiCheat":"easy-anti-cheat","target":status})
            );
        }
    }

    #[test]
    fn game_compatibility_refuses_escape_and_does_not_follow_a_target_link() {
        for path in [
            "../outside.exe",
            "/outside.exe",
            "C:\\outside.exe",
            "Game//outside.exe",
        ] {
            let (_fixture, root, owner) = fixture("EasyAntiCheat", path);
            assert!(inspect(&root, owner).is_none());
        }
        let (fixture, root, owner) = fixture("EasyAntiCheat_EOS", "game.exe");
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"MZ outside").unwrap();
        symlink(outside.path(), fixture.path().join("game.exe")).unwrap();
        assert_eq!(
            inspect(&root, owner).unwrap()["target"],
            "unverified-target"
        );
        assert_eq!(fs::read(outside.path()).unwrap(), b"MZ outside");
    }

    #[test]
    fn game_compatibility_is_projected_from_a_receipt_even_without_a_runtime() {
        use std::os::unix::fs::DirBuilderExt;
        let temp = tempfile::Builder::new()
            .prefix("compatibility-fixture-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = temp.path().join("service");
        let path = profile.join("Games/fixture");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        let lease = directory(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let base = "AAA000000001";
        let receipt = crate::core_install_state::Receipt::begin(
            &lease,
            owner,
            "fixture",
            base,
            base,
            "12345678-1234-abcd-9876-123456789abc",
            "US",
            "Fixture",
        )
        .unwrap();
        fs::write(path.join("MicrosoftGame.config"),br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Game"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="original.exe"/></ExecutableList></Game>"#).unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        fs::write(path.join("original.exe"), b"MZ inert").unwrap();
        fs::create_dir(path.join("EasyAntiCheat_EOS")).unwrap();
        fs::write(
            path.join("EasyAntiCheat_EOS/Settings.json"),
            br#"{"executable":"target.exe"}"#,
        )
        .unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10}"#).unwrap();
        let snapshot = crate::core::snapshot(&profile).unwrap();
        let game = &snapshot["games"][0];
        let options = crate::core_vc_runtime::options(&profile, game, false);
        assert_eq!(
            options["compatibility"],
            json!({"antiCheat":"easy-anti-cheat","target":"unverified-target"})
        );
        assert_eq!(game["executable"], "original.exe");
        assert_ne!(options["vcBlocksPlay"], true);
        let mut forged = game.clone();
        forged["offerProductId"] = "BBB000000001".into();
        assert!(crate::core_vc_runtime::options(&profile, &forged, false)
            .get("compatibility")
            .is_none());
    }

    #[test]
    fn game_compatibility_ignores_missing_or_malformed_settings() {
        let fixture = tempfile::tempdir().unwrap();
        let root = directory(fixture.path()).unwrap();
        let owner = root.metadata().unwrap().uid();
        assert!(inspect(&root, owner).is_none());
        let folder = fixture.path().join("EasyAntiCheat");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Settings.json"), b"not JSON").unwrap();
        assert!(inspect(&root, owner).is_none());
        fs::write(
            folder.join("Settings.json"),
            vec![b' '; SETTINGS_LIMIT as usize + 1],
        )
        .unwrap();
        assert!(inspect(&root, owner).is_none());
    }
}
