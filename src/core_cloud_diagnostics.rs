//! The original provider-scoped cloud diagnostics. One successful provider
//! must never clear another provider's failure or imply a whole-session ack.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};
#[derive(Clone, Copy, PartialEq, Eq)]
enum Problem {
    Conflict,
    Unavailable,
    Interrupted,
    Upload,
}
#[derive(Default)]
pub(crate) struct Diagnostics {
    problem: Option<Problem>,
    resolver_seen: bool,
}
fn result_after<'a>(line: &'a str, marker: &str) -> Option<(u32, &'a str)> {
    let at = line.find(marker)? + marker.len();
    let tail = &line[at..];
    let tail = tail.strip_prefix("0x").unwrap_or(tail);
    let count = tail.bytes().take_while(|c| c.is_ascii_hexdigit()).count();
    if count == 0 || count > 8 {
        return None;
    }
    Some((
        u32::from_str_radix(&tail[..count], 16).ok()?,
        &tail[count..],
    ))
}
impl Diagnostics {
    pub(crate) fn status(&self) -> Option<&'static str> {
        match self.problem? {
            Problem::Conflict if self.resolver_seen => Some("conflict-with-resolver"),
            Problem::Conflict => Some("conflict"),
            Problem::Unavailable => Some("unavailable"),
            Problem::Interrupted | Problem::Upload => Some("upload-unconfirmed"),
        }
    }
    pub fn message(&self) -> Option<&'static str> {
        match self.problem{
        Some(Problem::Conflict)if self.resolver_seen=>Some("Cloud sync is paused. Close the game, then start it again and choose a save in the conflict dialog. Keep your local saves until your choice succeeds."),
        Some(Problem::Conflict)=>Some("Local and cloud saves conflict. Cloud sync is paused to protect your progress. Keep your local saves; this runtime did not offer a save-selection dialog."),
        Some(Problem::Unavailable)=>Some("Cloud sync is unavailable for this session. Progress may only be saved on this device. Keep your local saves."),
        Some(Problem::Interrupted)=>Some("The game was forcibly stopped. Cloud upload completion could not be confirmed. Keep your local saves."),
        Some(Problem::Upload)=>Some("Cloud sync reported an error while finishing. The latest progress may not be available on other devices. Keep your local saves."),None=>None,
    }
    }
    pub fn forced_stop(&mut self) {
        if matches!(self.problem, None | Some(Problem::Unavailable)) {
            self.problem = Some(Problem::Interrupted);
        }
    }
    pub fn unavailable(&mut self) {
        if self.problem.is_none() {
            self.problem = Some(Problem::Unavailable);
        }
    }
    pub fn cleanup_failed(&mut self) {
        if self.problem != Some(Problem::Conflict) {
            self.problem = Some(Problem::Upload);
        }
    }
    pub fn observe(&mut self, line: &str) -> bool {
        let line = line.trim().to_ascii_lowercase();
        if result_after(&line, "nexus-saves: conflict-resolution hr=")
            .is_some_and(|(hr, tail)| hr == 0x8083000a && tail == " backups=retained")
        {
            let changed = self.problem != Some(Problem::Conflict) || !self.resolver_seen;
            self.problem = Some(Problem::Conflict);
            self.resolver_seen = true;
            return changed;
        }
        let mut problem = None;
        if let Some((hr, ".")) =
            result_after(&line, "gdkc:initialize_provider cloud sync failed, hr ")
        {
            problem = Some(if hr == 0x8083000a {
                Problem::Conflict
            } else {
                Problem::Unavailable
            });
        } else if line.contains("gdkc:cloud_disable cloud saves disabled for this session") {
            problem = Some(Problem::Unavailable);
        } else if let Some((_, tail)) = line.split_once("xodus-savesync: cloud 0 downloaded ") {
            if tail.split_once(" uploaded ").is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && a.bytes().all(|c| c.is_ascii_digit())
                    && b.bytes().all(|c| c.is_ascii_digit())
            }) {
                problem = Some(Problem::Unavailable);
            }
        } else if let Some((_, tail)) = line.split_once("gdkc:") {
            if let Some((name, text)) = tail.split_once(' ') {
                if !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    && [
                        "final cloud upload failed",
                        "cloud save session release failed",
                        "file save provider failed",
                    ]
                    .iter()
                    .any(|prefix| text.starts_with(prefix))
                {
                    problem = Some(Problem::Upload);
                }
            }
        }
        if problem.is_none() {
            if result_after(&line, "nexus-files: final-sync hr=").is_some_and(|(hr, tail)| {
                hr >> 31 == 1
                    && tail
                        .strip_prefix(" uploaded=")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            }) {
                problem = Some(Problem::Upload);
            }
            for stage in [
                "session setup",
                "final upload",
                "session closed",
                "runtime drain complete",
            ] {
                if result_after(&line, &format!("nexus cloud saves: {stage} hr="))
                    .is_some_and(|(hr, tail)| hr >> 31 == 1 && tail.is_empty())
                {
                    problem = Some(if stage == "session setup" {
                        Problem::Unavailable
                    } else {
                        Problem::Upload
                    });
                }
            }
        }
        let Some(problem) = problem else {
            return false;
        };
        if self.problem == Some(problem)
            || self.problem == Some(Problem::Conflict)
            || matches!(self.problem, Some(Problem::Upload | Problem::Interrupted))
                && problem == Problem::Unavailable
        {
            return false;
        }
        self.problem = Some(problem);
        true
    }
}
pub(crate) struct Log {
    file: File,
    pending: Vec<u8>,
    discarding: bool,
    pub diagnostics: Diagnostics,
    pub(crate) license: crate::core_content_license::Trail,
}
impl Log {
    pub fn new(file: File) -> Self {
        Self {
            file,
            pending: Vec::new(),
            discarding: false,
            diagnostics: Diagnostics::default(),
            license: crate::core_content_license::Trail::default(),
        }
    }
    /// Bounded work per frame; raw output and credentials never enter snapshots.
    pub fn scan(&mut self, final_chunk: bool) -> io::Result<bool> {
        let mut bytes = [0; 65536];
        let count = self.file.read(&mut bytes)?;
        self.consume(&bytes[..count], count == 0 && final_chunk);
        Ok(count == 0)
    }
    /// The game and service have exited. A verbose log backlog is not an
    /// active cloud upload: read the final provider messages without waiting
    /// one Core tick for every 64 KiB of unrelated output.
    pub fn finish(&mut self) -> io::Result<()> {
        const TAIL: u64 = 512 * 1024;
        let end = self.file.metadata()?.len();
        let position = self.file.stream_position()?;
        if position > end || end - position > TAIL {
            let start = end.saturating_sub(TAIL);
            self.file.seek(SeekFrom::Start(start))?;
            self.pending.clear();
            self.license.clear();
            self.discarding = start != 0;
        }
        let remaining = end.saturating_sub(self.file.stream_position()?);
        let mut bytes = Vec::with_capacity(remaining as usize);
        (&mut self.file).take(remaining).read_to_end(&mut bytes)?;
        self.consume(&bytes, true);
        Ok(())
    }
    fn consume(&mut self, bytes: &[u8], end: bool) {
        for byte in bytes {
            if *byte == b'\n' {
                self.license.observe(&self.pending);
                if !self.discarding {
                    self.diagnostics
                        .observe(&String::from_utf8_lossy(&self.pending));
                }
                self.pending.clear();
                self.discarding = false;
            } else if !self.discarding {
                if self.pending.len() >= 16384 {
                    self.pending.clear();
                    self.discarding = true;
                } else {
                    self.pending.push(*byte);
                }
            }
        }
        if end && (self.discarding || !self.pending.is_empty()) {
            self.license.observe(&self.pending);
            if !self.discarding {
                self.diagnostics
                    .observe(&String::from_utf8_lossy(&self.pending));
            }
            self.pending.clear();
            self.discarding = false;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_log_backlog_is_bounded_and_still_reads_latest_provider_outcome() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&vec![b'A'; 2 * 1024 * 1024]).unwrap();
        file.write_all(b"\nNexus cloud saves: final upload hr=80004005").unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut log = Log::new(file);
        log.finish().unwrap();
        assert!(log.diagnostics.message().unwrap().contains("finishing"));
    }
    #[test]
    fn provider_failures_are_not_cleared_by_another_providers_success() {
        let mut state = Diagnostics::default();
        assert!(!state.observe("unrelated HRESULT 8083000a"));
        assert!(state.observe("gdkc:initialize_provider cloud sync failed, hr 80004005."));
        assert!(state.message().unwrap().contains("unavailable"));
        assert!(state.observe("Nexus cloud saves: final upload hr=80004005"));
        assert!(state.message().unwrap().contains("finishing"));
        assert!(!state.observe("Nexus cloud saves: final upload hr=00000000"));
        assert!(!state.observe("gdkc:cloud_disable cloud saves disabled for this session"));
        assert!(state.observe("gdkc:initialize_provider cloud sync failed, hr 8083000a."));
        assert!(state.message().unwrap().contains("conflict"));
        assert!(state.observe("nexus-saves: conflict-resolution hr=8083000a backups=retained"));
        assert!(state.message().unwrap().contains("choose a save"));
        state.cleanup_failed();
        assert!(state.message().unwrap().contains("choose a save"));
    }
}
