//! Backend package verification. An anonymous temp file holds the compressed
//! transfer; archive members are never extracted or executed.
use super::{Asset, Manifest, FILES};
use crate::core::invalid;
use lzma_rust2::XzReader;
use sha2::{Digest, Sha256, Sha512};
use std::{
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    sync::atomic::{AtomicBool, Ordering},
};

const BLOCK: usize = 512;
const FILE_MAX: u64 = 256 * 1024 * 1024;
const ZERO_PAD_MAX: u64 = 1024 * 1024;

pub(super) fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Backend verification cancelled",
        ))
    } else {
        Ok(())
    }
}

pub(super) fn verify(
    package: &str,
    m: &Manifest,
    asset: &Asset,
    input: impl Read,
    cancel: &AtomicBool,
) -> io::Result<()> {
    verify_into(package,m,asset,input,cancel,None)
}

pub(super) fn verify_into(
    package:&str,m:&Manifest,asset:&Asset,mut input:impl Read,cancel:&AtomicBool,
    stage:Option<&std::fs::File>,
)->io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    check(cancel)?;
    let mut scratch = tempfile::tempfile()?;
    let mut buf = [0u8; 64 * 1024];
    let mut remaining = asset.size;
    let (mut sha256, mut sha512) = (Sha256::new(), Sha512::new());
    loop {
        check(cancel)?;
        let n = input.read(&mut buf)?;
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or_else(|| invalid("Backend archive exceeds the published size"))?;
        if n == 0 {
            break;
        }
        scratch.write_all(&buf[..n])?;
        sha256.update(&buf[..n]);
        sha512.update(&buf[..n]);
    }
    if remaining != 0
        || format!("{:x}", sha256.finalize()) != asset.sha256
        || format!("{:x}", sha512.finalize()) != m.archive_sha512
    {
        return Err(invalid("Backend archive size or checksum mismatch"));
    }
    check(cancel)?;
    scratch.seek(SeekFrom::Start(0))?;
    let mut decompressed = XzReader::new_mem_limit(BufReader::new(scratch), true, 128 * 1024);
    let dirs = [format!("{package}/"), package.to_owned()];
    let files = FILES.map(|name| format!("{package}/{name}"));
    let mut seen = [false; 3];
    let mut root = false;
    let mut record = [0u8; BLOCK];
    for _ in 0..=4 {
        check(cancel)?;
        decompressed.read_exact(&mut record)?;
        if record.iter().all(|b| *b == 0) {
            if !root || !seen.into_iter().all(|v| v) {
                return Err(invalid("Incomplete backend archive"));
            }
            // Require both EOF records and check XZ end/CRC and any tar padding.
            decompressed.read_exact(&mut record)?;
            if record.iter().any(|b| *b != 0) {
                return Err(invalid("Invalid backend archive terminator"));
            }
            let mut extra = 0u64;
            loop {
                check(cancel)?;
                let n = decompressed.read(&mut buf)?;
                if n == 0 {
                    return check(cancel);
                }
                extra += n as u64;
                if extra > ZERO_PAD_MAX || buf[..n].iter().any(|b| *b != 0) {
                    return Err(invalid("Unexpected data after backend archive terminator"));
                }
            }
        }
        let header = tar::Header::from_byte_slice(&record);
        let checksum = record
            .iter()
            .enumerate()
            .map(|(i, b)| u32::from(if (148..156).contains(&i) { b' ' } else { *b }))
            .sum::<u32>();
        if checksum != header.cksum()?
            || !(header.as_ustar().is_some() || header.as_gnu().is_some())
        {
            return Err(invalid("Invalid backend tar header"));
        }
        let path = header.path_bytes();
        let size = header.entry_size()?;
        let kind = header.entry_type();
        if dirs.iter().any(|d| d.as_bytes() == path.as_ref()) {
            if root || !kind.is_dir() || size != 0 {
                return Err(invalid("Invalid backend package directory"));
            }
            root = true;
            continue;
        }
        let index = files
            .iter()
            .position(|f| f.as_bytes() == path.as_ref())
            .ok_or_else(|| invalid("Unexpected backend archive member"))?;
        if seen[index]
            || !kind.is_file()
            || !(1..=if index == 2 { 1024 * 1024 } else { FILE_MAX }).contains(&size)
        {
            return Err(invalid("Invalid or repeated backend archive member"));
        }
        seen[index] = true;
        let mut output=stage.map(|dir| std::fs::OpenOptions::new().write(true).create_new(true)
            .mode(if index==2{0o400}else{0o500}).open(crate::core::beneath(dir).join(FILES[index]))).transpose()?;
        let mut sha = Sha256::new();
        let mut left = size;
        let mut first = true;
        while left != 0 {
            check(cancel)?;
            let n = left.min(buf.len() as u64) as usize;
            decompressed.read_exact(&mut buf[..n])?;
            if first && index != 2 && !elf_x64(&buf[..n]) {
                return Err(invalid("Backend binary has the wrong executable format"));
            }
            first = false;
            sha.update(&buf[..n]);
            if let Some(file)=output.as_mut(){file.write_all(&buf[..n])?;}
            left -= n as u64;
        }
        if format!("{:x}", sha.finalize()) != m.files.digests()[index] {
            return Err(invalid("Backend member SHA-256 mismatch"));
        }
        if let Some(file)=output {file.sync_all()?;}
        let pad = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
        decompressed.read_exact(&mut record[..pad])?;
    }
    Err(invalid("Unexpected backend archive layout"))
}

fn elf_x64(bytes: &[u8]) -> bool {
    bytes.len() >= 64
        && bytes.starts_with(b"\x7fELF\x02\x01\x01")
        && matches!(u16::from_le_bytes([bytes[16], bytes[17]]), 2 | 3)
        && u16::from_le_bytes([bytes[18], bytes[19]]) == 62
}
