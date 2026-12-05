//! Fixed diagnostics from the pinned SDK, not provider bodies or raw error text.
use std::{fmt, io};

const PREFIX: &[u8] = b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 ";
const MAX_LINE: usize = 128;
const TAIL_LINES: u16 = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    DeviceLimit,
    NotEntitled,
    Http(u16),
    Timeout,
    Request,
    Size,
    InvalidResponse,
    CacheMissing,
    CacheExpired,
    CacheInvalid,
    CacheAccount,
    CacheClock,
    CachePurged,
    DownloadHttp(u16),
    DownloadTimeout,
    PackageMetadata,
    Msixvc2Unsupported,
    DownloadInterrupted,
    DownloadIo,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use Failure::*;
        f.write_str(match *self {
            DeviceLimit => "Microsoft Store device limit reached. Open https://account.microsoft.com/devices/content, unlink an old device you no longer use, then try again. You do not need to sign out or reset the wallet.",
            NotEntitled => "Microsoft did not grant a license for this account and package. Check the purchased edition, subscription and Store region.",
            Http(401) => "Microsoft rejected content licensing sign-in (HTTP 401). Sign in again in Settings.",
            Http(403) => "Microsoft denied this content-license request (HTTP 403). Check the account, purchased edition and Store region.",
            Http(429) => "Microsoft content licensing is rate-limiting requests (HTTP 429). Wait before trying again.",
            Http(code @ 500..=599) => return write!(f, "Microsoft content licensing returned a server error (HTTP {code}). Try again later."),
            Http(_) => "Microsoft content licensing returned an unexpected HTTP status. Share the backend diagnostic log.",
            DownloadHttp(code) => return write!(f, "The download server returned HTTP {code}. Resume to request a new download link."),
            DownloadTimeout => "The download server timed out. Resume to try again.",
            PackageMetadata => "The package metadata could not be read. The update could not continue.",
            Msixvc2Unsupported => "This game uses the new MSIXVC2 package format. This version of Nexus cannot install or update it yet.",
            DownloadInterrupted => "The download was interrupted or the server returned incomplete data. Resume to try again.",
            DownloadIo => "The installer could not read or write download data. Check drive access and free space.",
            Timeout => "Microsoft content licensing timed out. Check your connection and try again.",
            Request => "The Microsoft content-license request could not be completed. Check your connection and try again.",
            Size => "The content-license response exceeded the safety limit. Share the backend diagnostic log.",
            InvalidResponse => "Microsoft returned an invalid or unsupported content-license response. Share the backend diagnostic log.",
            CacheMissing => "Microsoft content licensing is unreachable and no offline license is stored for this game. Offline play needs this device set as the account's offline device, then one launch while online.",
            CacheExpired => "Microsoft content licensing is unreachable and the stored offline license for this game has expired. Connect to the internet and play it once to renew offline play.",
            CacheInvalid => "Microsoft content licensing is unreachable and the stored offline license for this game is not valid on this device. Connect to the internet and play it once to renew offline play.",
            CacheAccount => "Microsoft content licensing is unreachable and the stored offline licenses belonged to another account, so they were removed. Connect to the internet and play once with this account to enable offline play.",
            CacheClock => "Microsoft content licensing is unreachable and the system clock is earlier than the stored offline license was last used, so it was not used. Correct the date and time, or connect to the internet.",
            CachePurged => "Microsoft did not grant a license for this account and package, so its offline license was removed. Check the purchased edition, subscription and Store region.",
        })
    }
}
impl std::error::Error for Failure {}
impl Failure {
    pub(crate) fn from_io(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref::<Self>().copied()
    }
}

/// `Some(None)` supersedes an earlier event without claiming a failure.
fn record(line: &[u8]) -> Option<Option<Failure>> {
    use Failure::*;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.len() > MAX_LINE {
        return None;
    }
    let transfer = line.strip_prefix(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 ");
    let raw = transfer.or_else(||line.strip_prefix(PREFIX))?;
    let split = raw.iter().position(|&byte| byte == b' ')?;
    let code = match &raw[split + 1..] {
        b"0" => 0,
        &[a @ b'1'..=b'5', b @ b'0'..=b'9', c @ b'0'..=b'9'] => {
            ((a - b'0') as u16) * 100 + ((b - b'0') as u16) * 10 + (c - b'0') as u16
        }
        _ => return None,
    };
    if transfer.is_some() {
        return Some(Some(match &raw[..split] {
            b"metadata-http" | b"transfer-http" if (400..=599).contains(&code) => DownloadHttp(code),
            b"metadata-headers-timeout" | b"transfer-headers-timeout" | b"transfer-idle-timeout" => DownloadTimeout,
            b"metadata-invalid" | b"metadata-encoding" => PackageMetadata,
            b"msixvc2-unsupported" if code == 0 => Msixvc2Unsupported,
            b"metadata-request" | b"transfer-eof" | b"transfer-range" | b"transfer-encoding" | b"transfer-size" => DownloadInterrupted,
            b"transfer-io" => DownloadIo,
            _ => return None,
        }));
    }
    Some(match &raw[..split] {
        b"content-parsed"
        | b"content-cache-used"
        | b"content-cache-stored"
        | b"content-cache-skipped"
        | b"content-cache-write-failed"
        | b"content-cache-revoked" => None,
        b"content-device-limit" if (200..=299).contains(&code) => Some(DeviceLimit),
        b"content-not-entitled" => Some(NotEntitled),
        b"content-http" => Some(Http(code)),
        b"content-timeout" => Some(Timeout),
        b"content-request" | b"content-read" => Some(Request),
        b"content-size" => Some(Size),
        b"content-json"
        | b"content-schema"
        | b"content-empty-keys"
        | b"content-base64"
        | b"content-utf8"
        | b"content-xml"
        | b"content-license-blob" => Some(InvalidResponse),
        b"content-cache-missing" => Some(CacheMissing),
        b"content-cache-expired" => Some(CacheExpired),
        b"content-cache-invalid" => Some(CacheInvalid),
        b"content-cache-account" => Some(CacheAccount),
        b"content-cache-clock" => Some(CacheClock),
        b"content-cache-purged" => Some(CachePurged),
        _ => return None,
    })
}

/// Tracks the last recognized diagnostic in the bounded terminal log tail.
#[derive(Default)]
pub(crate) struct Trail {
    failure: Option<Failure>,
    skipped: u16,
}
impl Trail {
    pub(crate) fn observe(&mut self, line: &[u8]) {
        if let Some(event) = record(line) {
            self.failure = event;
            self.skipped = 0;
        } else if self.failure.is_some() {
            self.skipped += 1;
            if self.skipped >= TAIL_LINES {
                self.clear();
            }
        }
    }
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(crate) fn failure(&self) -> Option<Failure> {
        self.failure
    }
}

/// Framing for the installer's diagnostic pipe, separate from protocol stdout.
/// No raw output is collected, and even a non-terminated line is bounded.
#[derive(Default)]
pub(crate) struct Pipe {
    pending: Vec<u8>,
    discard: bool,
    pub(crate) trail: Trail,
}
impl Pipe {
    pub(crate) fn consume(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            if byte == b'\n' {
                self.flush();
            } else if !self.discard {
                if self.pending.len() > MAX_LINE {
                    self.pending.clear();
                    self.discard = true;
                } else {
                    self.pending.push(byte);
                }
            }
        }
    }
    fn flush(&mut self) {
        self.trail.observe(&self.pending);
        self.pending.clear();
        self.discard = false;
    }
    pub(crate) fn finish(&mut self) {
        if self.discard || !self.pending.is_empty() {
            self.flush();
        }
    }
}

#[cfg(test)]
#[path = "core_content_license_tests.rs"]
mod tests;
