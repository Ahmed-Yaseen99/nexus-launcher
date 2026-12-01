use super::*;
use lzma_rust2::{XzOptions, XzWriter};
use tar::{Builder, EntryType, Header};

const TOP: &str = "runtime-fixture";
const LIMIT: u64 = 1024 * 1024;

fn add(builder: &mut Builder<Vec<u8>>, path: &str, entry_type: EntryType, bytes: &[u8], mode: u32) {
    let mut header = Header::new_gnu();
    header.set_mode(mode);
    header.set_size(bytes.len() as u64);
    header.set_entry_type(entry_type);
    builder.append_data(&mut header, path, bytes).unwrap();
}

fn link(builder: &mut Builder<Vec<u8>>, path: &str, target: &str, entry_type: EntryType) {
    let mut header = Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(0);
    header.set_entry_type(entry_type);
    if target.len() > 100 {
        builder.append_link(&mut header, path, target).unwrap();
    } else {
        // The tar builder treats `/` as both a root component and a trailing
        // slash, emitting `//`. Use the producer's literal link spelling.
        header.set_link_name_literal(target).unwrap();
        builder.append_data(&mut header, path, io::empty()).unwrap();
    }
}

fn tar() -> Builder<Vec<u8>> {
    let mut builder = Builder::new(Vec::new());
    add(&mut builder, TOP, EntryType::Directory, b"", 0o755);
    builder
}

fn encode(bytes: &[u8]) -> Vec<u8> {
    let mut writer = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap()
}

fn stage(compressed: &[u8]) -> (tempfile::TempDir, File, File) {
    let root = tempfile::Builder::new()
        .prefix("archive-owner-check-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let archive = root.path().join("fixture.tar.xz");
    let stage = root.path().join("stage");
    fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
    fs::write(&archive, compressed).unwrap();
    (
        root,
        File::open(archive).unwrap(),
        directory(&stage).unwrap(),
    )
}

fn unpack(archive: &File, stage: &File, limit: u64) -> io::Result<PathBuf> {
    materialize(archive, stage, TOP, limit, &AtomicBool::new(false))
}

fn no_writes(builder: Builder<Vec<u8>>, limit: u64) {
    let (_root, archive, stage) = stage(&encode(&builder.into_inner().unwrap()));
    assert!(unpack(&archive, &stage, limit).is_err());
    assert_eq!(fs::read_dir(beneath(&stage)).unwrap().count(), 0);
}

#[test]
fn runtime_archive_native_gnu_and_pax_restore_modes_and_copy_hardlinks() {
    let mut builder = tar();
    add(
        &mut builder,
        "runtime-fixture/dir/marker",
        EntryType::Regular,
        b"owned fixture",
        0o755,
    );
    link(
        &mut builder,
        "runtime-fixture/forward",
        "runtime-fixture/copied",
        EntryType::Link,
    );
    link(
        &mut builder,
        "runtime-fixture/copied",
        "runtime-fixture/dir/marker",
        EntryType::Link,
    );
    link(
        &mut builder,
        "runtime-fixture/literal",
        "dir",
        EntryType::Symlink,
    );
    link(
        &mut builder,
        "runtime-fixture/chain",
        "literal/marker",
        EntryType::Symlink,
    );
    link(
        &mut builder,
        "runtime-fixture/files/share/default_pfx/dosdevices/z:",
        "/",
        EntryType::Symlink,
    );
    let long = format!("runtime-fixture/{}", "long-".repeat(40));
    add(&mut builder, &long, EntryType::Regular, b"GNU", 0o644);
    link(
        &mut builder,
        "runtime-fixture/gnu-link",
        long.strip_prefix("runtime-fixture/").unwrap(),
        EntryType::Symlink,
    );
    builder
        .append_pax_extensions([
            ("path", b"runtime-fixture/pax-name".as_slice()),
            ("mtime", b"123.0".as_slice()),
        ])
        .unwrap();
    add(
        &mut builder,
        "runtime-fixture/pax-placeholder",
        EntryType::Regular,
        b"PAX",
        0o644,
    );
    builder
        .append_pax_extensions([("linkpath", b"dir/marker".as_slice())])
        .unwrap();
    link(
        &mut builder,
        "runtime-fixture/pax-link",
        "not-present",
        EntryType::Symlink,
    );
    let (root, archive, stage) = stage(&encode(&builder.into_inner().unwrap()));
    let payload = unpack(&archive, &stage, LIMIT).unwrap();
    for file in ["dir/marker", "copied", "forward", "chain", "pax-link"] {
        assert_eq!(fs::read(payload.join(file)).unwrap(), b"owned fixture");
    }
    assert_eq!(fs::metadata(payload.join("copied")).unwrap().nlink(), 1);
    // Like the original extractor, file creation retains the process umask.
    let reference = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(root.path().join("mode-reference"))
        .unwrap();
    let permissions = fs::metadata(payload.join("dir/marker")).unwrap().mode() & 0o777;
    assert_eq!(permissions, reference.metadata().unwrap().mode() & 0o777);
    assert_ne!(permissions & 0o100, 0);
    assert_eq!(
        fs::read_link(payload.join("literal")).unwrap(),
        Path::new("dir")
    );
    assert_eq!(
        fs::read_link(payload.join("files/share/default_pfx/dosdevices/z:")).unwrap(),
        Path::new("/")
    );
    assert_eq!(
        fs::read(payload.join(long.strip_prefix("runtime-fixture/").unwrap())).unwrap(),
        b"GNU"
    );
    assert_eq!(fs::read(payload.join("gnu-link")).unwrap(), b"GNU");
    assert_eq!(fs::read(payload.join("pax-name")).unwrap(), b"PAX");
    assert!(!payload.join("pax-placeholder").exists());
}

#[test]
fn runtime_archive_unsafe_links_and_other_arch_template_abort_before_materialization() {
    for kind in [
        "write-through-link",
        "other-template",
        "follow-template",
        "cycle",
        "hard-cycle",
        "physical-escape",
        "dangling",
        "outside",
        "duplicate",
        "fifo",
    ] {
        let mut builder = tar();
        match kind {
            "write-through-link" => {
                add(
                    &mut builder,
                    "runtime-fixture/inside",
                    EntryType::Directory,
                    b"",
                    0o755,
                );
                link(
                    &mut builder,
                    "runtime-fixture/alias",
                    "inside",
                    EntryType::Symlink,
                );
                add(
                    &mut builder,
                    "runtime-fixture/alias/unexpected",
                    EntryType::Regular,
                    b"never materialize",
                    0o644,
                );
            }
            "other-template" => link(
                &mut builder,
                "runtime-fixture/files/share/default_pfx_arm64/dosdevices/z:",
                "/",
                EntryType::Symlink,
            ),
            "follow-template" => {
                link(
                    &mut builder,
                    "runtime-fixture/files/share/default_pfx/dosdevices/z:",
                    "/",
                    EntryType::Symlink,
                );
                link(
                    &mut builder,
                    "runtime-fixture/escape",
                    "files/share/default_pfx/dosdevices/z:/etc/passwd",
                    EntryType::Symlink,
                );
            }
            "cycle" => {
                link(&mut builder, "runtime-fixture/a", "b", EntryType::Symlink);
                link(&mut builder, "runtime-fixture/b", "a", EntryType::Symlink);
            }
            "hard-cycle" => {
                link(
                    &mut builder,
                    "runtime-fixture/a",
                    "runtime-fixture/b",
                    EntryType::Link,
                );
                link(
                    &mut builder,
                    "runtime-fixture/b",
                    "runtime-fixture/a",
                    EntryType::Link,
                );
            }
            "physical-escape" => {
                add(
                    &mut builder,
                    "runtime-fixture/shallow",
                    EntryType::Directory,
                    b"",
                    0o755,
                );
                add(
                    &mut builder,
                    "runtime-fixture/outer/marker",
                    EntryType::Regular,
                    b"present",
                    0o644,
                );
                link(
                    &mut builder,
                    "runtime-fixture/outer/deep/pivot",
                    "../../shallow",
                    EntryType::Symlink,
                );
                link(
                    &mut builder,
                    "runtime-fixture/outer/deep/escape",
                    "pivot/../../marker",
                    EntryType::Symlink,
                );
            }
            "dangling" => link(
                &mut builder,
                "runtime-fixture/a",
                "not-archived",
                EntryType::Symlink,
            ),
            "outside" => add(
                &mut builder,
                "foreign/marker",
                EntryType::Regular,
                b"x",
                0o644,
            ),
            "duplicate" => add(&mut builder, TOP, EntryType::Directory, b"", 0o755),
            "fifo" => add(
                &mut builder,
                "runtime-fixture/fifo",
                EntryType::Fifo,
                b"",
                0o644,
            ),
            _ => unreachable!(),
        }
        no_writes(builder, LIMIT);
    }
}

#[test]
fn runtime_archive_bounds_hardlink_copies_and_rejects_truncated_xz_or_trailing_tar() {
    let mut builder = tar();
    add(
        &mut builder,
        "runtime-fixture/file",
        EntryType::Regular,
        &[7; 4608],
        0o644,
    );
    link(
        &mut builder,
        "runtime-fixture/copy1",
        "runtime-fixture/file",
        EntryType::Link,
    );
    link(
        &mut builder,
        "runtime-fixture/copy2",
        "runtime-fixture/file",
        EntryType::Link,
    );
    no_writes(builder, 8192);

    let mut bytes = tar().into_inner().unwrap();
    let mut truncated = encode(&bytes);
    truncated.truncate(truncated.len() - 8);
    bytes.extend_from_slice(b"unexpected second tar after terminator");
    for bad in [truncated, encode(&bytes)] {
        let (_root, archive, stage) = stage(&bad);
        assert!(unpack(&archive, &stage, LIMIT).is_err());
        assert_eq!(fs::read_dir(beneath(&stage)).unwrap().count(), 0);
    }
}

#[test]
fn runtime_archive_cancel_invalid_limits_and_nonempty_staging_are_rejected() {
    let (_root, archive, stage) = stage(&encode(&tar().into_inner().unwrap()));
    assert_eq!(
        materialize(&archive, &stage, TOP, LIMIT, &AtomicBool::new(true))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    assert!(materialize(
        &archive,
        &stage,
        "../outside",
        LIMIT,
        &AtomicBool::new(false)
    )
    .is_err());
    assert!(unpack(&archive, &stage, 0).is_err());
    assert_eq!(fs::read_dir(beneath(&stage)).unwrap().count(), 0);
    fs::write(beneath(&stage).join("keep"), b"original").unwrap();
    assert!(unpack(&archive, &stage, LIMIT).is_err());
    assert_eq!(fs::read(beneath(&stage).join("keep")).unwrap(), b"original");
}
