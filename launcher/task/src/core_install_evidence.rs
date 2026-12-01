//! Optional file provenance for a fresh, successful streaming install. The
//! pinned SDK journal names package outputs; an ordinary directory scan never
//! grants provenance to later files, saves, or mods.
use crate::core::{beneath, descend, invalid};
use nix::fcntl::OFlag;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Metadata, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    time::{Duration, Instant},
};

const JOURNAL: &str = ".nexus-streaming-v1.jsonl";
const CONTAINER: &str = ".xodus-streaming.msixvc";
const JOURNAL_LIMIT: u64 = 64 * 1024 * 1024;
const FILE_LIMIT: usize = 120_000;
const TAIL_LIMIT: usize = 256 * 1024 * 1024;
const TAIL: usize = 65_536;

pub(crate) fn mount_id(file: &File) -> io::Result<u64> {
    let mut data = String::new();
    File::open(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?
        .take(4096)
        .read_to_string(&mut data)?;
    data.lines()
        .find_map(|line| {
            line.strip_prefix("mnt_id:")
                .and_then(|id| id.trim().parse().ok())
        })
        .ok_or_else(|| invalid("Could not verify the installation mount"))
}

#[derive(PartialEq, Eq, serde::Serialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn read(info: &Metadata) -> Self {
        Self {
            dev: info.dev(),
            ino: info.ino(),
            len: info.len(),
            mode: info.mode(),
            modified: (info.mtime(), info.mtime_nsec()),
            changed: (info.ctime(), info.ctime_nsec()),
        }
    }
}
fn owned_file(root: &File, name: &str, owner: u32, mount: u64) -> io::Result<File> {
    let path = Path::new(name);
    let parent = descend(
        root.try_clone()?,
        path.parent().unwrap_or(Path::new("")),
        Some(owner),
    )?;
    if mount_id(&parent)? != mount {
        return Err(invalid("Package output crosses a mount boundary"));
    }
    let leaf = path
        .file_name()
        .ok_or_else(|| invalid("Invalid package output path"))?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(&parent).join(leaf))?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != owner
        || info.mode() & 0o022 != 0
        || info.nlink() != 1
        || mount_id(&file)? != mount
    {
        return Err(invalid("Package output is not an owned regular file"));
    }
    Ok(file)
}
fn hex(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn relative(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if name.len() > 1024
        || name.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part.chars().any(|ch| {
                    ch.is_control() || matches!(ch, ':' | '<' | '>' | '"' | '|' | '?' | '*')
                })
        })
    {
        return None;
    }
    let first = name.split('/').next()?.to_ascii_lowercase();
    (!first.starts_with(".nexus-") && !first.starts_with(".xodus-")).then_some(name)
}
struct Row {
    offset: u64,
    tail: String,
}
fn checkpoint(journal: &mut File, until: Instant) -> io::Result<(BTreeMap<String, Row>, String)> {
    let mut reader = BufReader::new(journal);
    let mut rows = BTreeMap::<String, Row>::new();
    let mut line = Vec::new();
    let mut total = 0u64;
    let mut identity = None;
    let mut digest = Sha256::new();
    loop {
        line.clear();
        if Instant::now() >= until {
            return Err(invalid("The SDK checkpoint review limit was reached"));
        }
        if reader.by_ref().take(4097).read_until(b'\n', &mut line)? == 0 {
            break;
        }
        total += line.len() as u64;
        if line.len() > 4096 || total > JOURNAL_LIMIT || line.last() != Some(&b'\n') {
            return Err(invalid("Invalid or oversized SDK checkpoint"));
        }
        digest.update(&line);
        let value: Value =
            serde_json::from_slice(&line).map_err(|_| invalid("Malformed SDK checkpoint"))?;
        let id = hex(&value["identity"])
            .filter(|id| {
                value["schema"] == 1 && identity.as_deref().is_none_or(|prior| prior == *id)
            })
            .ok_or_else(|| invalid("The SDK checkpoint contains mixed package layouts"))?;
        if identity.is_none() {
            identity = Some(id.to_owned());
        }
        let path = value["file"]
            .as_str()
            .and_then(relative)
            .ok_or_else(|| invalid("Invalid SDK checkpoint path"))?;
        let offset = value["checkpoint"]["offset"]
            .as_u64()
            .filter(|n| *n <= 4 * 1024_u64.pow(4))
            .ok_or_else(|| invalid("Invalid package output length"))?;
        let tail = hex(&value["checkpoint"]["tailSha256"])
            .ok_or_else(|| invalid("Invalid SDK checkpoint hash"))?;
        if rows.get(&path).is_some_and(|prior| {
            prior.offset > offset || (prior.offset == offset && prior.tail != tail)
        }) {
            return Err(invalid(
                "The SDK checkpoint no longer describes a fresh transfer",
            ));
        }
        rows.insert(
            path,
            Row {
                offset,
                tail: tail.into(),
            },
        );
        if rows.len() > FILE_LIMIT {
            return Err(invalid("The SDK checkpoint lists too many files"));
        }
    }
    Ok((rows, format!("{:x}", digest.finalize())))
}

struct Inspection {
    proof: Value,
    files: BTreeSet<String>,
}
fn inspect(
    root: &File,
    owner: u32,
    executable: &str,
    verify_tails: bool,
) -> io::Result<Inspection> {
    let until = Instant::now() + Duration::from_secs(5);
    let mount = mount_id(root)?;
    let root_stamp = Stamp::read(&root.metadata()?);
    let mut journal = owned_file(root, JOURNAL, owner, mount)?;
    let journal_stamp = Stamp::read(&journal.metadata()?);
    let (rows, checkpoint_sha) = checkpoint(&mut journal, until)?;
    if !rows.contains_key(executable) {
        return Err(invalid(
            "The SDK checkpoint does not include the installed executable",
        ));
    }
    let container = owned_file(root, CONTAINER, owner, mount)?;
    let container_stamp = Stamp::read(&container.metadata()?);
    if container_stamp.len == 0 {
        return Err(invalid("The SDK package container is missing"));
    }
    // Layout + ordered path/metadata stamps are compact in the existing receipt.
    // Bounded content verification is only needed at the enrollment point.
    let mut digest = Sha256::new();
    digest.update(b"nexus-install-payload-v1\0");
    let mut add = |name: &str, stamp: &Stamp| -> io::Result<()> {
        digest.update(
            serde_json::to_vec(&(name, stamp))
                .map_err(|_| invalid("Invalid package output stamp"))?,
        );
        digest.update([0]);
        Ok(())
    };
    add(JOURNAL, &journal_stamp)?;
    add(CONTAINER, &container_stamp)?;
    let mut bytes = 0u64;
    let mut tail_bytes = 0usize;
    let mut buffer = vec![0; TAIL];
    for (name, row) in &rows {
        if Instant::now() >= until {
            return Err(invalid("The package output review limit was reached"));
        }
        let mut file = owned_file(root, name, owner, mount)?;
        let stamp = Stamp::read(&file.metadata()?);
        // Ciphertext keeps the final 4 KiB page, while the checkpoint counts
        // logical bytes. Both layouts use the same logical tail hash.
        if stamp.len != row.offset && stamp.len != row.offset.div_ceil(4096) * 4096 {
            return Err(invalid("A package output does not match its final size"));
        }
        if verify_tails {
            let n = (row.offset.min(TAIL as u64)) as usize;
            tail_bytes += n;
            if tail_bytes > TAIL_LIMIT {
                return Err(invalid("The package tail review limit was reached"));
            }
            file.seek(SeekFrom::Start(row.offset - n as u64))?;
            file.read_exact(&mut buffer[..n])?;
            if format!("{:x}", Sha256::digest(&buffer[..n])) != row.tail {
                return Err(invalid(
                    "A package output does not match the SDK checkpoint",
                ));
            }
        }
        if Stamp::read(&file.metadata()?) != stamp {
            return Err(invalid("A package output changed during review"));
        }
        add(name, &stamp)?;
        bytes = bytes
            .checked_add(stamp.len)
            .ok_or_else(|| invalid("Package size overflow"))?;
    }
    if Stamp::read(&journal.metadata()?) != journal_stamp
        || Stamp::read(&container.metadata()?) != container_stamp
        || Stamp::read(&root.metadata()?) != root_stamp
    {
        return Err(invalid(
            "The installation changed during provenance capture",
        ));
    }
    let proof = json!({"schema":1,"checkpointSha256":checkpoint_sha,"fileStampSha256":format!("{:x}",digest.finalize()),
        "files":rows.len(),"logicalBytes":bytes});
    let files = rows
        .into_keys()
        .chain([JOURNAL.into(), CONTAINER.into()])
        .collect();
    Ok(Inspection { proof, files })
}

pub(crate) fn capture(root: &File, owner: u32, executable: &str) -> io::Result<Value> {
    inspect(root, owner, executable, true).map(|current| current.proof)
}
pub(crate) fn matches_receipt(root: &File, owner: u32, executable: &str, saved: &Value) -> bool {
    saved["schema"] == 1
        && hex(&saved["checkpointSha256"]).is_some()
        && hex(&saved["fileStampSha256"]).is_some()
        && inspect(root, owner, executable, false).is_ok_and(|current| current.proof == *saved)
}

pub(crate) fn trash_files(
    root: &File,
    owner: u32,
    executable: &str,
    saved: &Value,
    verify_tails: bool,
) -> io::Result<BTreeSet<String>> {
    if saved["schema"] != 1 {
        return Err(invalid(
            "This installation has no verified package file record",
        ));
    }
    let current = inspect(root, owner, executable, verify_tails)?;
    if current.proof != *saved {
        return Err(invalid("The installed package changed since installation"));
    }
    Ok(current.files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    const ID: &str = "payload-fixture";
    const EXE: &str = "Fixture.exe";
    const CONFIG:&[u8]=br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Game"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Fixture.exe"/></ExecutableList></Game>"#;
    const PAYLOAD: &[u8] = b"MZ-test-payload";
    const FINISH:&[u8]=br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":15}"#;

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let root = tempfile::Builder::new()
            .prefix("install-evidence-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = root.path().join("service");
        let path = profile.join("Games").join(ID);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        (root, profile, path)
    }
    fn row(name: &str, bytes: &[u8]) -> String {
        json!({"schema":1,"identity":"a".repeat(64),"file":name,
            "checkpoint":{"offset":bytes.len(),"tailSha256":format!("{:x}",Sha256::digest(bytes))}})
        .to_string()
            + "\n"
    }
    fn write_payload(path: &Path) {
        fs::write(path.join(EXE), PAYLOAD).unwrap();
        fs::write(path.join("MicrosoftGame.config"), CONFIG).unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        fs::write(path.join(CONTAINER), b"fixture-only container").unwrap();
        fs::write(
            path.join(JOURNAL),
            row(EXE, b"") + &row(EXE, PAYLOAD) + &row("MicrosoftGame.config", CONFIG),
        )
        .unwrap();
    }
    fn pending(profile: &File, owner: u32) -> crate::core_install_state::Receipt<'_> {
        crate::core_install_state::Receipt::begin(
            profile,
            owner,
            ID,
            "AAA000000001",
            "AAA000000001",
            "12345678-1234-abcd-9876-123456789abc",
            "US",
            "Fixture",
        )
        .unwrap()
        .with_fresh_evidence()
    }

    #[test]
    fn install_evidence_fresh_receipt_tracks_only_sdk_files_and_refuses_a_later_edit() {
        let (_root, profile, path) = setup();
        let dir = crate::core::directory(&profile).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let receipt = pending(&dir, owner);
        write_payload(&path);
        let save = path.join("unknown.save");
        fs::write(&save, b"not package output").unwrap();
        receipt.finish(FINISH).unwrap();
        let (row, game) = crate::core_install_state::parent_game(&dir, owner, ID).unwrap();
        let proof = &row["installPayload"];
        assert_eq!(proof["files"], 2);
        assert_eq!(proof["logicalBytes"], PAYLOAD.len() + CONFIG.len());
        assert!(matches_receipt(&game, owner, EXE, proof));
        fs::write(&save, b"changed save is not a package change").unwrap();
        assert!(matches_receipt(&game, owner, EXE, proof));
        fs::write(path.join(EXE), b"MZ-edit-payload").unwrap();
        assert!(!matches_receipt(&game, owner, EXE, proof));
        assert_eq!(
            fs::read(save).unwrap(),
            b"changed save is not a package change"
        );
    }

    #[test]
    fn install_evidence_never_attaches_to_an_existing_folder_or_a_bad_checkpoint() {
        let (_root, profile, path) = setup();
        let dir = crate::core::directory(&profile).unwrap();
        let owner = dir.metadata().unwrap().uid();
        write_payload(&path);
        pending(&dir, owner).finish(FINISH).unwrap();
        assert!(crate::core_install_state::parent_game(&dir, owner, ID)
            .unwrap()
            .0
            .get("installPayload")
            .is_none());
        let game = crate::core::directory(&path).unwrap();
        fs::write(path.join(JOURNAL), row(EXE, b"incorrect tail")).unwrap();
        assert!(capture(&game, owner, EXE).is_err());
        fs::write(
            path.join(JOURNAL),
            row(EXE, PAYLOAD) + &row("../saved-data", b"payload"),
        )
        .unwrap();
        assert!(capture(&game, owner, EXE).is_err());
        fs::write(path.join(JOURNAL), row(EXE, PAYLOAD) + &row(EXE, b"")).unwrap();
        assert!(capture(&game, owner, EXE).is_err());
    }
}
