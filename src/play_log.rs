//! Quiet-mode Wine diagnostics for the captured game process only.
use nix::{
    fcntl::{fcntl, FcntlArg, OFlag},
    poll::{poll, PollFd, PollFlags},
};
use regex::Regex;
use std::{
    collections::HashMap,
    io::{self, PipeReader, Read, Write},
    os::fd::{AsFd, AsRawFd},
    process::{Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock,
    },
    time::{Duration, Instant},
};

const MAX_LINE: usize = 4096;
const MAX_SIGNATURES: usize = 512;
const REPORT_INTERVAL: Duration = Duration::from_secs(10);
static WINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:[0-9]+\.[0-9]+|[a-f0-9]{4,8}):){0,4}(fixme|info|trace):([a-z0-9_]{1,64}):(.+)$").unwrap()
});
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:0x)?[0-9a-f]{8,}\b").unwrap());

struct Repeated {
    label: String,
    first: u8,
    suppressed: u64,
    last_report: Instant,
}
impl Repeated {
    fn report(&mut self, now: Instant, output: &mut impl Write) -> io::Result<()> {
        if self.suppressed != 0 {
            writeln!(output, "[Nexus] Suppressed {} repeated {} diagnostic lines. Enable verbose logs in Settings for full output.", self.suppressed, self.label)?;
            self.suppressed = 0;
            self.last_report = now;
        }
        Ok(())
    }
}
#[derive(Default)]
struct Reducer {
    line: Vec<u8>,
    forwarding: bool,
    repeated: HashMap<String, Repeated>,
}
impl Reducer {
    fn classify(line: &[u8]) -> Option<(String, String)> {
        let text = std::str::from_utf8(line)
            .ok()?
            .trim_end_matches(['\r', '\n']);
        let captures = WINE.captures(text)?;
        let lower = text.to_ascii_lowercase();
        if ["gdkc:", "xodus-", "nexus_", "nexus-", "nexus ", "cloud"]
            .iter()
            .any(|needle| lower.contains(needle))
        {
            return None;
        }
        let label = format!(
            "{}:{}",
            captures[1].to_ascii_lowercase(),
            captures[2].to_ascii_lowercase()
        );
        let key = format!("{label}:{}", ADDRESS.replace_all(&captures[3], "<address>"));
        Some((key, label))
    }

    fn line(&mut self, now: Instant, output: &mut impl Write) -> io::Result<()> {
        if let Some((key, label)) = Self::classify(&self.line) {
            let space = self.repeated.len() < MAX_SIGNATURES;
            let state = match self.repeated.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => Some(entry.into_mut()),
                std::collections::hash_map::Entry::Vacant(entry) if space => {
                    Some(entry.insert(Repeated {
                        label,
                        first: 0,
                        suppressed: 0,
                        last_report: now,
                    }))
                }
                _ => None,
            };
            if let Some(state) = state {
                if state.first < 2 {
                    state.first += 1;
                } else {
                    state.suppressed = state.suppressed.saturating_add(1);
                    if now.duration_since(state.last_report) >= REPORT_INTERVAL {
                        state.report(now, output)?;
                    }
                    return Ok(());
                }
            }
        }
        output.write_all(&self.line)
    }

    fn push(&mut self, bytes: &[u8], now: Instant, output: &mut impl Write) -> io::Result<()> {
        for chunk in bytes.split_inclusive(|byte| *byte == b'\n') {
            let ended = chunk.ends_with(b"\n");
            if self.forwarding || self.line.len() + chunk.len() > MAX_LINE {
                output.write_all(&self.line)?;
                self.line.clear();
                output.write_all(chunk)?;
                self.forwarding = !ended;
            } else {
                self.line.extend_from_slice(chunk);
                if ended {
                    self.line(now, output)?;
                    self.line.clear();
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, now: Instant, output: &mut impl Write) -> io::Result<()> {
        // Do not append a summary in the middle of a long, unterminated line.
        if !self.forwarding {
            for entry in self.repeated.values_mut() {
                entry.report(now, output)?;
            }
        }
        output.write_all(&self.line)
    }
}

fn pipe() -> io::Result<(PipeReader, std::io::PipeWriter)> {
    let (reader, writer) = io::pipe()?;
    let flags = fcntl(reader.as_raw_fd(), FcntlArg::F_GETFL)?;
    fcntl(
        reader.as_raw_fd(),
        FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
    )?;
    Ok((reader, writer))
}

fn drain(mut readers: [PipeReader; 2], finished: &AtomicBool, mut outputs: [impl Write; 2]) {
    let mut filters = [Reducer::default(), Reducer::default()];
    let mut active = [true, true];
    let mut writable = [true, true];
    let mut settle = None;
    let mut chunk = [0u8; 8192];
    while active.iter().any(|open| *open) {
        let now = Instant::now();
        if finished.load(Ordering::Acquire) {
            settle.get_or_insert(now + Duration::from_millis(250));
        }
        if settle.is_some_and(|until| now >= until) {
            break;
        }
        let mut ready = [false; 2];
        {
            let mut fds = [
                PollFd::new(readers[0].as_fd(), PollFlags::POLLIN),
                PollFd::new(readers[1].as_fd(), PollFlags::POLLIN),
            ];
            // Exclude EOF streams so their permanent HUP does not spin the pump.
            let from = usize::from(!active[0]);
            let to = if active[1] { 2 } else { 1 };
            // Never wait on EOF from an unrelated descendant after Proton and wineserver settle.
            match poll(
                &mut fds[from..to],
                if settle.is_some() { 0u16 } else { 40u16 },
            ) {
                Ok(0) if settle.is_some() => break,
                Ok(_) => {
                    for i in from..to {
                        ready[i] = fds[i].revents().is_some_and(|flags| !flags.is_empty());
                    }
                }
                Err(nix::errno::Errno::EINTR) => continue,
                Err(_) => break,
            }
        }
        for i in 0..2 {
            if !ready[i] {
                continue;
            }
            match readers[i].read(&mut chunk) {
                Ok(0) => active[i] = false,
                Ok(n) if writable[i] => {
                    writable[i] = filters[i]
                        .push(&chunk[..n], now, &mut outputs[i])
                        .and_then(|_| outputs[i].flush())
                        .is_ok();
                }
                Ok(_) => (),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) =>
                {
                    ()
                }
                Err(_) => active[i] = false,
            }
        }
    }
    for (i, filter) in filters.iter_mut().enumerate() {
        if writable[i] {
            let _ = filter
                .finish(Instant::now(), &mut outputs[i])
                .and_then(|_| outputs[i].flush());
        }
    }
}

/// Keep the logging pump alive through the captured runner's usual finalization.
/// If optional capture cannot be allocated, run with the original inherited streams.
pub(super) fn quiet(
    mut command: Command,
    finish: impl FnOnce(ExitStatus) -> io::Result<ExitStatus>,
) -> io::Result<ExitStatus> {
    enum Output {
        Stdout(io::Stdout),
        Stderr(io::Stderr),
    }
    impl Write for Output {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Self::Stdout(out) => out.write(buf),
                Self::Stderr(out) => out.write(buf),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            match self {
                Self::Stdout(out) => out.flush(),
                Self::Stderr(out) => out.flush(),
            }
        }
    }
    quiet_with(
        &mut command,
        finish,
        [Output::Stdout(io::stdout()), Output::Stderr(io::stderr())],
    )
}

fn quiet_with(
    command: &mut Command,
    finish: impl FnOnce(ExitStatus) -> io::Result<ExitStatus>,
    outputs: [impl Write + Send + 'static; 2],
) -> io::Result<ExitStatus> {
    let capture = (|| -> io::Result<_> {
        let (stdout_read, stdout) = pipe()?;
        let (stderr_read, stderr) = pipe()?;
        let finished = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&finished);
        let pump = std::thread::Builder::new()
            .name("nexus-game-log".into())
            .spawn(move || drain([stdout_read, stderr_read], &signal, outputs))?;
        Ok((finished, pump, stdout, stderr))
    })();
    let Ok((finished, pump, stdout, stderr)) = capture else {
        return finish(command.status()?);
    };
    command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let child = command.spawn();
    command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let result = child.and_then(|mut child| child.wait()).and_then(finish);
    finished.store(true, Ordering::Release);
    let _ = pump.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_game_log_summarizes_wine_only_and_preserves_unknown_bytes() {
        let mut reducer = Reducer::default();
        let mut out = Vec::new();
        let now = Instant::now();
        for (i, address) in ["0xAABB0001", "0xAABB0002", "0xAABB0003", "0xAABB0004"]
            .into_iter()
            .enumerate()
        {
            let line = format!("001f:trace:heap:private context {address}\r\n");
            reducer.push(&line.as_bytes()[..12], now, &mut out).unwrap();
            reducer
                .push(
                    &line.as_bytes()[12..],
                    now + Duration::from_secs(if i == 3 { 11 } else { 0 }),
                    &mut out,
                )
                .unwrap();
        }
        let preserved=b"0099:err:heap:actual error\n0099:warn:heap:actual warning\n0099:trace:gdkc:Initialize_Provider cloud sync failed, hr 8083000a.\nNEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\nNexus Cloud Saves: final upload hr=8083000a\nraw \xff\n";
        for _ in 0..4 {
            reducer.push(preserved, now, &mut out).unwrap();
        }
        let mut long = vec![b'x'; MAX_LINE * 2];
        long.push(b'\n');
        reducer.push(&long[..MAX_LINE - 1], now, &mut out).unwrap();
        reducer.push(&long[MAX_LINE - 1..], now, &mut out).unwrap();
        reducer.push(b"unterminated", now, &mut out).unwrap();
        reducer.finish(now, &mut out).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.matches("private context").count(), 2);
        assert!(text.contains("Suppressed 2 repeated trace:heap"));
        assert_eq!(
            out.windows(preserved.len())
                .filter(|window| *window == preserved)
                .count(),
            4
        );
        assert!(out.ends_with(&[long.as_slice(), b"unterminated"].concat()));
    }

    #[test]
    fn quiet_game_log_handles_real_child_both_streams_and_preserves_exit_result() {
        use std::io::{Seek, SeekFrom};
        let mut stdout = tempfile::tempfile().unwrap();
        let mut stderr = tempfile::tempfile().unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear().args(["-c",r#"printf '%s\n' 'plain stdout'; for v in 00000001 00000002 00000003; do printf '005f:fixme:demo:pointer %s\n' "$v" >&2; done; printf '%s\n' 'NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200' >&2; exit 7"#]);
        let status = quiet_with(
            &mut cmd,
            |status| {
                assert_eq!(status.code(), Some(7));
                Ok(status)
            },
            [stdout.try_clone().unwrap(), stderr.try_clone().unwrap()],
        )
        .unwrap();
        assert_eq!(status.code(), Some(7));
        let read = |file: &mut std::fs::File| {
            let mut text = String::new();
            file.seek(SeekFrom::Start(0)).unwrap();
            file.read_to_string(&mut text).unwrap();
            text
        };
        assert_eq!(read(&mut stdout), "plain stdout\n");
        let text = read(&mut stderr);
        assert_eq!(text.matches("fixme:demo:pointer").count(), 2);
        assert!(text.contains("Suppressed 1 repeated fixme:demo"));
        assert!(text.contains("NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\n"));
    }

    #[test]
    fn quiet_game_log_does_not_wait_for_inherited_writers_after_settlement() {
        let (stdout_read, _stdout) = pipe().unwrap();
        let (stderr_read, _stderr) = pipe().unwrap();
        let now = Instant::now();
        drain(
            [stdout_read, stderr_read],
            &AtomicBool::new(true),
            [Vec::new(), Vec::new()],
        );
        assert!(now.elapsed() < Duration::from_secs(1));
    }
}
