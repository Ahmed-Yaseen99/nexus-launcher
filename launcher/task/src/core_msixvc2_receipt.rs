//! Read-only bridge to an MSIXVC2 stage materialized by the trusted backend.
//!
//! This is local receipt evidence for a completed staging backend exchange, not
//! license, ownership or launch proof. The stage keeps its permanent legacy
//! launch barrier, so a verified receipt never makes a game runnable. Path,
//! payload and descriptor signature verification stay with the backend; this
//! module only binds the receipt it published to the exact Store identity the
//! launcher selected and to the descriptor snapshot kept beside it.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::core::{descend, invalid};
use crate::core_entitlements::product_id;
use crate::core_install_state::evidence::mount_id;
use crate::core_package_plan::content_id;

const METADATA: &str = ".nexus-msixvc2";
const COMPLETED: &str = "completed-v1";
const RECEIPT: &str = "receipt.json";
const DESCRIPTOR_FILE: &str = "descriptor.msixvc";
// Backend-launch barrier; only proves that the generic legacy contract saw an
// incomplete installation. Its contents are never interpreted.
const BARRIER: &str = ".nexus-update-incomplete-v1";
const LEGACY_CONTAINER: &str = ".xodus-streaming.msixvc";
const RECEIPT_LIMIT: u64 = 64 * 1024 * 1024;
const DESCRIPTOR_LIMIT: u64 = 16 * 1024 * 1024;
const FILE_COUNT_LIMIT: usize = 100_000;

fn hex64(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| {
        text.len() == 64
            && text
                .bytes()
                .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
    })
}

/// Owner-private regular file in `dir`, never a link or a second hard link.
fn owned(dir: &File, name: &str, owner: u32, limit: u64) -> io::Result<File> {
    let file = super::regular(dir, name, owner, limit)?;
    if file.metadata()?.mode() & 0o077 != 0 || mount_id(&file)? != mount_id(dir)? {
        return Err(invalid("Unsafe MSIXVC2 stage file"));
    }
    Ok(file)
}

fn read_bounded(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("MSIXVC2 stage metadata is too large"));
    }
    Ok(bytes)
}

/// Owner directory inside the stage, on the stage's own mount.
fn subordinate(stage: &File, dir: &File, owner: u32) -> io::Result<()> {
    let info = dir.metadata()?;
    if !info.is_dir() || info.uid() != owner || info.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe MSIXVC2 stage directory"));
    }
    if mount_id(dir)? != mount_id(stage)? {
        return Err(invalid(
            "The MSIXVC2 stage metadata crosses a mount boundary",
        ));
    }
    Ok(())
}

/// Returns the lowercase SHA-256 receipt digest the caller persists next to the
/// completed install record. A stage without a backend completion marker, or one
/// whose marker still carries the legacy launch sentinel, is never published.
pub(super) fn verified(stage: &File, owner: u32, store: &str, content: &str) -> io::Result<String> {
    if !product_id(store) || !content_id(content) {
        return Err(invalid("Invalid MSIXVC2 stage identity"));
    }
    let metadata = descend(stage.try_clone()?, Path::new(METADATA), Some(owner))?;
    subordinate(stage, &metadata, owner)?;
    let marker = read_bounded(owned(&metadata, COMPLETED, owner, 64)?, 64)?;
    let Some(digest) = std::str::from_utf8(&marker).ok().filter(|text| {
        text.len() == 64
            && text
                .bytes()
                .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
    }) else {
        return Err(invalid("No verified MSIXVC2 completion marker"));
    };
    let receipt = read_bounded(
        owned(&metadata, RECEIPT, owner, RECEIPT_LIMIT)?,
        RECEIPT_LIMIT,
    )?;
    let digest = digest.to_owned();
    if format!("{:x}", Sha256::digest(&receipt)) != digest {
        return Err(invalid(
            "The MSIXVC2 completion marker does not match its receipt",
        ));
    }
    let descriptor = read_bounded(
        owned(&metadata, DESCRIPTOR_FILE, owner, DESCRIPTOR_LIMIT)?,
        DESCRIPTOR_LIMIT,
    )?;
    let row: Value =
        serde_json::from_slice(&receipt).map_err(|_| invalid("Invalid MSIXVC2 receipt"))?;
    let descriptor_sha = hex64(&row["descriptorSha256"])
        .filter(|saved| *saved == format!("{:x}", Sha256::digest(&descriptor)));
    let files = row["files"]
        .as_array()
        .filter(|rows| !rows.is_empty() && rows.len() <= FILE_COUNT_LIMIT);
    if row["schema"] != 1
        || row["format"] != "MSIXVC2"
        || row["state"] != "staged-launch-unavailable"
        || row["launchAvailable"] != false
        || row["storeId"].as_str() != Some(store)
        || row["contentId"].as_str() != Some(content)
        || !row["nameTables"].is_array()
        || descriptor_sha.is_none()
        || files.is_none()
    {
        return Err(invalid(
            "The MSIXVC2 receipt does not match the selected package",
        ));
    }
    // The stage must still be launch-blocked: the permanent legacy barrier is a
    // generic owned file, and the legacy transfer sentinel must be absent.
    owned(stage, BARRIER, owner, u64::MAX)?;
    match owned(stage, LEGACY_CONTAINER, owner, u64::MAX) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(digest),
        Err(error) => Err(error),
        Ok(_) => Err(invalid(
            "The MSIXVC2 stage carries a legacy transfer sentinel",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    const STORE: &str = "AAA000000001";
    const CONTENT: &str = "12345678-1234-abcd-9876-123456789abc";
    const DESCRIPTOR_BYTES: &[u8] = b"PK\x03\x04 synthetic signed descriptor";

    struct Scratch(tempfile::TempDir);

    impl Scratch {
        fn new(prefix: &str) -> Self {
            Self(tempfile::Builder::new().prefix(prefix).tempdir().unwrap())
        }
        fn root(&self) -> &Path {
            self.0.path()
        }
        fn stage(&self) -> std::path::PathBuf {
            self.root().join("stage")
        }
        fn owner(&self) -> u32 {
            fs::metadata(self.stage()).unwrap().uid()
        }
        fn check(&self, store: &str, content: &str) -> io::Result<String> {
            verified(&open(&self.stage()), self.owner(), store, content)
        }
    }

    /// Write a backend-shaped stage; returns the expected marker digest.
    fn fixture(root: &Scratch, store: &str, content: &str) -> String {
        let stage = root.stage();
        let metadata = stage.join(METADATA);
        fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&metadata).unwrap();
        fs::write(
            stage.join(BARRIER),
            br#"{"schema":1,"format":"MSIXVC2","launchAvailable":false}"#,
        )
        .unwrap();
        fs::write(stage.join("Game.bin"), b"synthetic ordinary payload").unwrap();
        fs::write(metadata.join(DESCRIPTOR_FILE), DESCRIPTOR_BYTES).unwrap();
        let receipt = serde_json::json!({"schema":1,"format":"MSIXVC2","state":"staged-launch-unavailable",
            "launchAvailable":false,"storeId":store,"contentId":content,
            "descriptorSha256":format!("{:x}",Sha256::digest(DESCRIPTOR_BYTES)),
            "files":[{"path":"Game.bin","chunkId":"a","fileId":"b","storage":"ordinary","storedPath":"Game.bin",
                "storedBytes":27,"storedSha384":"0".repeat(96),"logicalBytes":27}],
            "nameTables":[{"storedPath":format!("{METADATA}/names/0.boxdata"),"storedBytes":4,"storedSha384":"0".repeat(96)}]});
        let bytes = serde_json::to_vec(&receipt).unwrap();
        fs::write(metadata.join(RECEIPT), &bytes).unwrap();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        fs::write(metadata.join(COMPLETED), digest.as_bytes()).unwrap();
        for path in [
            stage.join(BARRIER),
            metadata.join(RECEIPT),
            metadata.join(COMPLETED),
            metadata.join(DESCRIPTOR_FILE),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        digest
    }

    fn open(stage: &std::path::Path) -> File {
        crate::core::directory(stage).unwrap()
    }

    fn rewrite_receipt(
        root: &Scratch,
        store: &str,
        content: &str,
        mutate: impl FnOnce(&mut Value),
    ) -> String {
        let metadata = root.stage().join(METADATA);
        let mut row: Value =
            serde_json::from_slice(&fs::read(metadata.join(RECEIPT)).unwrap()).unwrap();
        row["storeId"] = store.into();
        row["contentId"] = content.into();
        mutate(&mut row);
        let bytes = serde_json::to_vec(&row).unwrap();
        fs::write(metadata.join(RECEIPT), &bytes).unwrap();
        format!("{:x}", Sha256::digest(&bytes))
    }

    #[test]
    fn completed_backend_stage_publishes_its_receipt_digest_only() {
        let root = Scratch::new("msixvc2-receipt-ok-");
        let digest = fixture(&root, STORE, CONTENT);
        let stage = root.stage();
        let lease = open(&stage);
        let receipt = fs::read(stage.join(METADATA).join(RECEIPT)).unwrap();
        let saved = verified(&lease, root.owner(), STORE, CONTENT).unwrap();
        assert_eq!(saved, digest);
        assert_eq!(saved, saved.to_ascii_lowercase());
        // The bridge is read-only: the stage bytes stay untouched.
        assert_eq!(
            fs::read(stage.join(METADATA).join(RECEIPT)).unwrap(),
            receipt
        );
        assert_eq!(
            fs::read(stage.join(METADATA).join(COMPLETED)).unwrap(),
            digest.as_bytes()
        );
    }

    #[test]
    fn changed_receipt_no_longer_matches_the_completion_marker() {
        let root = Scratch::new("msixvc2-receipt-changed-");
        fixture(&root, STORE, CONTENT);
        let stage = root.stage();
        let metadata = stage.join(METADATA);
        let saved = fs::read(metadata.join(RECEIPT)).unwrap();
        let mut bytes = saved.clone();
        bytes.push(b' ');
        fs::write(metadata.join(RECEIPT), &bytes).unwrap();
        // Republishing the marker for the edited receipt does not adopt it.
        fs::write(
            metadata.join(COMPLETED),
            format!("{:x}", Sha256::digest(&bytes)),
        )
        .unwrap();
        assert!(root.check(STORE, CONTENT).is_ok());
        // A stale marker leaves the earlier receipt unusable.
        fs::write(metadata.join(RECEIPT), &saved).unwrap();
        fs::write(
            metadata.join(COMPLETED),
            format!("{:x}", Sha256::digest(&bytes)),
        )
        .unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        // A replaced descriptor snapshot no longer matches the signed digest.
        fs::write(
            metadata.join(COMPLETED),
            format!("{:x}", Sha256::digest(&saved)),
        )
        .unwrap();
        assert!(root.check(STORE, CONTENT).is_ok());
        fs::write(metadata.join(DESCRIPTOR_FILE), b"other descriptor").unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        assert_eq!(
            fs::read(stage.join("Game.bin")).unwrap(),
            b"synthetic ordinary payload"
        );
    }

    #[test]
    fn wrong_store_content_or_descriptor_snapshot_is_refused() {
        let root = Scratch::new("msixvc2-receipt-identity-");
        fixture(&root, STORE, CONTENT);
        let stage = root.stage();
        let metadata = stage.join(METADATA);
        assert!(verified(&open(&stage), root.owner(), "AAA000000002", CONTENT).is_err());
        assert!(
            verified(
                &open(&stage),
                root.owner(),
                STORE,
                "12345678-1234-abcd-9876-123456789abd"
            )
            .is_err()
        );
        assert!(verified(&open(&stage), root.owner(), "aaa000000001", CONTENT).is_err());
        assert!(verified(&open(&stage), root.owner(), STORE, &CONTENT.to_uppercase()).is_err());
        // Content mismatch inside the receipt itself is also refused.
        let digest = rewrite_receipt(&root, "AAA000000002", CONTENT, |_| {});
        fs::write(metadata.join(COMPLETED), digest).unwrap();
        assert!(verified(&open(&stage), root.owner(), STORE, CONTENT).is_err());
    }

    #[test]
    fn launch_states_and_files_are_pinned_to_the_backend_contract() {
        let root = Scratch::new("msixvc2-receipt-state-");
        let digest = fixture(&root, STORE, CONTENT);
        let stage = root.stage();
        let metadata = stage.join(METADATA);
        let original = fs::read(metadata.join(RECEIPT)).unwrap();
        for (field, value) in [
            ("state", Value::from("complete")),
            ("launchAvailable", Value::from(true)),
            ("format", Value::from("MSIXVC")),
            ("schema", Value::from(2)),
            ("files", serde_json::json!([])),
            ("descriptorSha256", Value::from("A".repeat(64))),
        ] {
            fs::write(metadata.join(RECEIPT), &original).unwrap();
            let digest = rewrite_receipt(&root, STORE, CONTENT, |row| row[field] = value);
            fs::write(metadata.join(COMPLETED), digest).unwrap();
            assert!(
                verified(&open(&stage), root.owner(), STORE, CONTENT).is_err(),
                "{field}"
            );
        }
        fs::write(metadata.join(RECEIPT), &original).unwrap();
        fs::write(metadata.join(COMPLETED), digest).unwrap();
        assert!(verified(&open(&stage), root.owner(), STORE, CONTENT).is_ok());
        // The permanent legacy launch barrier must exist as an owned regular file.
        fs::remove_file(stage.join(BARRIER)).unwrap();
        assert!(verified(&open(&stage), root.owner(), STORE, CONTENT).is_err());
        fs::write(stage.join(BARRIER), b"present").unwrap();
        fs::set_permissions(stage.join(BARRIER), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(verified(&open(&stage), root.owner(), STORE, CONTENT).is_ok());
        // A legacy transfer sentinel in the stage is never a completed MSIXVC2 stage.
        fs::write(stage.join(LEGACY_CONTAINER), b"legacy").unwrap();
        assert!(verified(&open(&stage), root.owner(), STORE, CONTENT).is_err());
    }

    #[test]
    fn links_and_missing_marker_never_resolve_into_a_receipt() {
        let root = Scratch::new("msixvc2-receipt-links-");
        let digest = fixture(&root, STORE, CONTENT);
        let stage = root.stage();
        let metadata = stage.join(METADATA);
        let receipt = fs::read(metadata.join(RECEIPT)).unwrap();
        // An owner file with a second hard link is not a single receipt.
        let shared = root.root().join("shared-receipt");
        fs::write(&shared, &receipt).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(metadata.join(RECEIPT)).unwrap();
        fs::hard_link(&shared, metadata.join(RECEIPT)).unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        // A symlinked receipt in the same directory is never followed.
        fs::remove_file(metadata.join(RECEIPT)).unwrap();
        symlink(&shared, metadata.join(RECEIPT)).unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        // Nor is a symlinked metadata directory, even though the target verifies.
        let moved = root.root().join("moved-metadata");
        fs::rename(&metadata, &moved).unwrap();
        symlink(&moved, &metadata).unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        fs::remove_file(&metadata).unwrap();
        fs::rename(&moved, &metadata).unwrap();
        fs::remove_file(metadata.join(RECEIPT)).unwrap();
        fs::write(metadata.join(RECEIPT), &receipt).unwrap();
        fs::set_permissions(metadata.join(RECEIPT), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(root.check(STORE, CONTENT).unwrap(), digest);
        // Without a completion marker nothing is published.
        fs::remove_file(metadata.join(COMPLETED)).unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
        // An externally writable stage metadata directory is refused.
        fs::write(metadata.join(COMPLETED), &digest).unwrap();
        fs::set_permissions(metadata.join(COMPLETED), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(root.check(STORE, CONTENT).unwrap(), digest);
        fs::set_permissions(
            &metadata,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o770),
        )
        .unwrap();
        assert!(root.check(STORE, CONTENT).is_err());
    }
}
