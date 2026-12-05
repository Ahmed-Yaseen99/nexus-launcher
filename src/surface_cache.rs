//! Small disposable UI cache. Not a source of entitlement or launch state.
use crate::core::{beneath, descend, profile_directory};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}, path::Path, time::{Duration,SystemTime}};

fn directory(profile:&Path, create:bool)->io::Result<File> {
    let uid=fs::metadata("/proc/self")?.uid();
    let root=profile_directory(profile,uid)?;
    if create {
        match fs::DirBuilder::new().mode(0o700).create(beneath(&root).join("surface-cache-v1")) {
            Ok(())=>(), Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>(), Err(e)=>return Err(e),
        }
    }
    let dir=descend(root,Path::new("surface-cache-v1"),Some(uid))?;
    if dir.metadata()?.mode()&0o077!=0 {return Err(io::Error::other("Cache must be private"));}
    Ok(dir)
}

// Fixed slots bound both the directory size and bytes on disk. The exact key
// stays bound in each record. Collisions are ordinary cache misses.
fn location(kind:&str, key:&str, slots:u8)->(String,[u8;32]) {
    let digest:[u8;32]=Sha256::digest(key.as_bytes()).into();
    (format!("{kind}-{:02x}",digest[0]%slots),digest)
}

pub(crate) fn read(profile:&Path, kind:&str,key:&str,slots:u8,max:usize,ttl:Duration)->Option<Vec<u8>> {
    let (name,digest)=location(kind,key,slots);
    let dir=directory(profile,false).ok()?;
    let mut file=OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK).open(beneath(&dir).join(name)).ok()?;
    let meta=file.metadata().ok()?;
    if !meta.is_file() || meta.nlink()!=1 || meta.uid()!=dir.metadata().ok()?.uid() || meta.mode()&0o077!=0
        || meta.len()<32 || meta.len()>32+max as u64 || SystemTime::now().duration_since(meta.modified().ok()?).ok()?>ttl {return None;}
    let mut stamp=[0;32];file.read_exact(&mut stamp).ok()?;
    if stamp!=digest {return None;}
    let mut bytes=Vec::new();file.take(max as u64+1).read_to_end(&mut bytes).ok()?;
    (bytes.len()<=max && bytes.len() as u64+32==meta.len()).then_some(bytes)
}

pub(crate) fn write(profile:&Path,kind:&str,key:&str,slots:u8,bytes:&[u8])->io::Result<()> {
    let (name,digest)=location(kind,key,slots);
    let dir=directory(profile,true)?;
    let path=beneath(&dir);
    let mut tmp=tempfile::NamedTempFile::new_in(&path)?;
    tmp.write_all(&digest)?;tmp.write_all(bytes)?;
    // Same owned directory, fixed basename. Persist replaces a directory entry,
    // never follows an existing destination link or changes its target.
    tmp.persist(path.join(name)).map_err(|e|e.error)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn fast_surface_cache_reopens_exact_scope_and_refuses_collisions() {
    let (_root,profile)=test_profile();
    write(&profile,"history","player-one",1,b"three recent cards").unwrap();
    let get=|key,max,ttl|read(&profile,"history",key,1,max,ttl);
    assert_eq!(get("player-one",100,Duration::from_secs(60)).as_deref(),Some(&b"three recent cards"[..]));
    assert!(get("player-two",100,Duration::from_secs(60)).is_none());
    assert!(get("player-one",4,Duration::from_secs(60)).is_none());
    assert!(get("player-one",100,Duration::ZERO).is_none());
    write(&profile,"history","player-two",1,b"other account").unwrap();
    assert!(get("player-one",100,Duration::from_secs(60)).is_none());
}

#[cfg(test)]
pub(crate) fn test_profile()->(tempfile::TempDir,std::path::PathBuf) {
    let root=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
    let profile=root.path().join("service");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    (root,profile)
}
