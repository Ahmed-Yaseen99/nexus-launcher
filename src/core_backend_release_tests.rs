use super::*;
use lzma_rust2::{XzOptions, XzWriter};
use sha2::Sha512;
use std::io::{Read, Write};

const VERSION: &str = "1.2.3";
const TAG: &str = "nexus-backend-v1.2.3";
const PACKAGE: &str = "nexus-backend-1.2.3-linux-x86_64";
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn asset(name: &str, bytes: &[u8]) -> Value {
    json!({"name":name,"size":bytes.len(),"state":"uploaded","digest":format!("sha256:{}",hash(bytes)),
       "browser_download_url":format!("https://github.com/{REPO}/releases/download/{TAG}/{name}")})
}
fn fixture(extra: bool, corrupt_cli: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut cli = [0u8; 64];
    cli[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    cli[16] = 3;
    cli[18] = 62;
    let service = cli;
    if corrupt_cli {
        cli[18] = 183;
    }
    let license = b"License text fixture";
    let mut tar = tar::Builder::new(Vec::new());
    let mut add = |name: &str, kind: tar::EntryType, bytes: &[u8]| {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_size(bytes.len() as u64);
        h.set_mode(0o755);
        tar.append_data(&mut h, name, bytes).unwrap();
    };
    add(PACKAGE, tar::EntryType::Directory, b"");
    for (name, bytes) in FILES.into_iter().zip([&cli[..], &service, license]) {
        add(&format!("{PACKAGE}/{name}"), tar::EntryType::Regular, bytes);
    }
    if extra {
        add(
            &format!("{PACKAGE}/extra"),
            tar::EntryType::Regular,
            b"other",
        );
    }
    let mut xz = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
    xz.write_all(&tar.into_inner().unwrap()).unwrap();
    let archive = xz.finish().unwrap();
    let base = format!("{PACKAGE}.tar.xz");
    let sha512 = format!("{:x}", Sha512::digest(&archive));
    let raw=serde_json::to_vec(&json!({"schema":2,"sourceRepository":REPO,"version":VERSION,"commit":"a".repeat(40),
        "recipeSha256":"b".repeat(64),"compatibility":"linux-run-v25","authUi":"external-stdio-v1","platform":"linux","arch":"x64",
        "archive":base,"archiveSha512":sha512,"files":{"xodus-cli":hash(&cli),"xodus-service":hash(&service),"LICENSE":hash(license)},
        "credentialFormat":"nexus-portable-v1","minimumLauncher":"0.5.0","sdkBaseVersion":"0.2.15","accountStatus":"read-only-stdio-v1"})).unwrap();
    let sum = format!("{sha512}  {base}\n").into_bytes();
    let rows = json!([{"tag_name":TAG,"draft":false,"prerelease":false,"immutable":true,"assets":[
        asset(&format!("{PACKAGE}.manifest.json"),&raw),asset(&base,&archive),asset(&format!("{PACKAGE}.sha512sum"),&sum),
        asset(&format!("{PACKAGE}-source.tar.xz"),b"source fixture"),asset(&format!("{PACKAGE}-source.sha512sum"),b"source digest fixture")]}]);
    (serde_json::to_vec(&rows).unwrap(), raw, sum, archive)
}
fn metadata<'a>(
    rows: &'a [u8],
    manifest: &'a [u8],
    sum: &'a [u8],
) -> impl FnMut(&str, u64) -> io::Result<Vec<u8>> + 'a {
    move |url, max| {
        let raw = if url == LIST {
            rows
        } else if url.ends_with(".manifest.json") {
            manifest
        } else if url.ends_with(".sha512sum") && !url.ends_with("-source.sha512sum") {
            sum
        } else {
            panic!("unexpected metadata: {url}")
        };
        assert!(max >= raw.len() as u64);
        Ok(raw.to_vec())
    }
}

#[test]
fn backend_first_install_selects_only_immutable_native_candidate() {
    let (rows, manifest, sum, _) = fixture(false, false);
    let current = first_install_with(metadata(&rows, &manifest, &sum)).unwrap();
    assert_eq!(current.version, VERSION);
    assert_eq!(current.sdk, "0.2.15");
    let legacy = String::from_utf8(rows.clone())
        .unwrap()
        .replace(TAG, "backend-v9.9.9");
    let missing = first_install_with(|url, _| {
        assert_eq!(url, LIST);
        Ok(legacy.clone().into_bytes())
    })
    .err()
    .unwrap();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    let unsafe_row = String::from_utf8(rows)
        .unwrap()
        .replace("\"immutable\":true", "\"immutable\":false");
    assert!(first_install_with(metadata(unsafe_row.as_bytes(), &manifest, &sum)).is_err());
}

#[test]
fn backend_release_ignores_electron_and_prepublication_tag_names() {
    let (rows, manifest, sum, _) = fixture(false, false);
    let canonical: Vec<Value> = serde_json::from_slice(&rows).unwrap();
    let mut mixed = Vec::new();
    for tag in ["backend-v9.9.9", "native-backend-v9.9.9"] {
        let mut alternate = canonical[0].clone();
        alternate["tag_name"] = tag.into();
        for asset in alternate["assets"].as_array_mut().unwrap() {
            asset["browser_download_url"] = asset["browser_download_url"]
                .as_str()
                .unwrap()
                .replace(TAG, tag)
                .into();
        }
        mixed.push(alternate);
    }
    let legacy = serde_json::to_vec(&mixed).unwrap();
    assert_eq!(
        discover("0.5.1", |url, _| {
            assert_eq!(url, LIST, "no asset requests for unselected tags");
            Ok(legacy.clone())
        })
        .unwrap()["state"],
        "no-native-release"
    );
    mixed.extend(canonical);
    let mixed = serde_json::to_vec(&mixed).unwrap();
    let selected = lookup("0.5.1", metadata(&mixed, &manifest, &sum))
        .unwrap()
        .unwrap();
    assert!(selected
        .archive
        .url
        .contains(&format!("/releases/download/{TAG}/")));
}

#[test]
fn backend_release_verifies_package_only_after_exact_review() {
    let (rows, manifest, sum, archive) = fixture(false, false);
    let read = || metadata(&rows, &manifest, &sum);
    let view = discover("0.5.1", read()).unwrap();
    assert_eq!(view["state"], "metadata-verified");
    assert_eq!(
        discover("0.4.9", read()).unwrap()["launcherCompatible"],
        false
    );
    let token = view["review"].as_str().unwrap();
    let cancel = AtomicBool::new(false);
    for (launcher, review) in [("0.5.1", "stale"), ("0.4.9", token)] {
        assert!(
            verify_with::<&[u8]>(launcher, review, &cancel, read(), |_| panic!(
                "unapproved download"
            ))
            .is_err()
        );
    }
    assert_eq!(
        verify_with("0.5.1", token, &cancel, read(), |url| {
            assert_eq!(
                url,
                format!("https://github.com/{REPO}/releases/download/{TAG}/{PACKAGE}.tar.xz")
            );
            Ok(archive.as_slice())
        })
        .unwrap()["state"],
        "archive-verified"
    );
    let mut changed = archive.clone();
    changed[10] ^= 1;
    assert!(
        verify_with("0.5.1", token, &cancel, read(), |_| Ok(changed.as_slice()))
            .unwrap_err()
            .to_string()
            .contains("checksum")
    );
    assert!(verify_with("0.5.1", token, &cancel, read(), |_| Ok(
        &archive[..archive.len() - 1]
    ))
    .unwrap_err()
    .to_string()
    .contains("checksum"));
    assert!(
        verify_with::<&[u8]>("0.5.1", token, &AtomicBool::new(true), read(), |_| panic!(
            "cancelled"
        ))
        .is_err()
    );
}

#[test]
fn backend_release_refuses_bad_members_even_with_consistent_metadata() {
    for (extra, elf, expected) in [
        (true, false, "Unexpected backend archive member"),
        (false, true, "wrong executable format"),
    ] {
        let (rows, manifest, sum, archive) = fixture(extra, elf);
        let read = || metadata(&rows, &manifest, &sum);
        let view = discover("0.5.1", read()).unwrap();
        let err = verify_with(
            "0.5.1",
            view["review"].as_str().unwrap(),
            &AtomicBool::new(false),
            read(),
            |_| Ok(archive.as_slice()),
        )
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn backend_release_refuses_mutable_foreign_or_mismatched_metadata() {
    let (rows, manifest, sum, _) = fixture(false, false);
    for field in ["immutable", "url", "checksum"] {
        let mut changed: Value = serde_json::from_slice(&rows).unwrap();
        let mut checksum = sum.clone();
        match field {
            "immutable" => changed[0]["immutable"] = false.into(),
            "url" => {
                changed[0]["assets"][1]["browser_download_url"] =
                    "https://example.invalid/archive".into()
            }
            _ => {
                checksum[0] = b'!';
                changed[0]["assets"][2]["digest"] = format!("sha256:{}", hash(&checksum)).into();
            }
        }
        let raw = serde_json::to_vec(&changed).unwrap();
        assert!(
            discover("0.5.1", metadata(&raw, &manifest, &checksum)).is_err(),
            "{field}"
        );
    }
}

#[test]
#[ignore = "requires captured public GitHub package, never executes it"]
fn backend_release_real_archive_matches_shape_but_is_not_native_compatible() {
    let root =
        std::path::PathBuf::from(std::env::var_os("NEXUS_BACKEND_RELEASE_TEST_ROOT").unwrap());
    let list = std::fs::read(root.join("public-release-list.json")).unwrap();
    let manifest =
        std::fs::read(root.join("xodus-nexus-backend-0.2.16-linux-x86_64.manifest.json")).unwrap();
    let archive = root.join("xodus-nexus-backend-0.2.16-linux-x86_64.tar.xz");
    let package = "xodus-nexus-backend-0.2.16-linux-x86_64";
    assert_eq!(
        discover("0.5.1", |url, _| {
            assert_eq!(url, LIST);
            Ok(list.clone())
        })
        .unwrap()["state"],
        "no-native-release"
    );
    let m = parse_manifest(&manifest, "0.2.16", package).unwrap();
    assert_eq!(m.auth_ui, "electron");
    assert!(m.credential_format.is_none());
    let rows: Value = serde_json::from_slice(&list).unwrap();
    let release = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["tag_name"] == "backend-v0.2.16")
        .unwrap();
    let a = exact_asset(release, "backend-v0.2.16", &m.archive, ARCHIVE_CAP).unwrap();
    let f = std::fs::File::open(archive).unwrap();
    payload::verify(package, &m, &a, f.take(a.size + 1), &AtomicBool::new(false)).unwrap();
}
