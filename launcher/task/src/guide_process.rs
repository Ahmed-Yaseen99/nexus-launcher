//! A read-only process-group identity for choosing the Guide's display. It
//! cannot authorize input, Core actions, process signalling or termination.
use nix::unistd::{getpgid, Pid};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Read;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GuideProcess {
    leader: i32,
    start_ticks: u64,
}

impl GuideProcess {
    pub(crate) fn capture(pid: u32) -> Option<Self> {
        let leader = i32::try_from(pid).ok().filter(|id| *id > 1)?;
        let stamp = Self {
            leader,
            start_ticks: start_ticks(leader)?,
        };
        stamp.live().then_some(stamp)
    }
    pub(crate) fn value(self) -> Value {
        json!({"leader": self.leader.to_string(), "startTicks": self.start_ticks.to_string()})
    }
    pub(crate) fn from_json(value: &crate::domain::json::Json) -> Option<Self> {
        let leader = value
            .get("leader")?
            .as_str()?
            .parse::<i32>()
            .ok()
            .filter(|id| *id > 1)?;
        let start_ticks = value
            .get("startTicks")?
            .as_str()?
            .parse::<u64>()
            .ok()
            .filter(|stamp| *stamp > 0)?;
        Some(Self {
            leader,
            start_ticks,
        })
    }
    pub(crate) fn live(self) -> bool {
        group(self.leader) == Some(self.leader)
            && start_ticks(self.leader) == Some(self.start_ticks)
    }
    pub(crate) fn contains(self, pid: u32) -> bool {
        i32::try_from(pid).ok().filter(|id| *id > 1).and_then(group) == Some(self.leader)
    }
}
fn group(pid: i32) -> Option<i32> {
    Some(getpgid(Some(Pid::from_raw(pid))).ok()?.as_raw())
}
fn start_ticks(pid: i32) -> Option<u64> {
    let mut bytes = Vec::new();
    File::open(format!("/proc/{pid}/stat"))
        .ok()?
        .take(4097)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    // comm may contain spaces, newlines and parentheses. No field after it can
    // contain ')'. After ')' the state is field 3 and starttime is field 22.
    let end = bytes.iter().rposition(|b| *b == b')')?;
    let mut fields = bytes[end + 1..]
        .split(|b| b.is_ascii_whitespace())
        .filter(|s| !s.is_empty());
    if matches!(fields.next()?, b"Z" | b"X" | b"x") {
        return None;
    }
    std::str::from_utf8(fields.nth(18)?)
        .ok()?
        .parse::<u64>()
        .ok()
        .filter(|stamp| *stamp > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::CommandExt, process::Command};
    #[test]
    fn guide_game_output_process_stamp_rejects_foreign_reused_and_dead_groups() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let result = (|| {
            let stamp = GuideProcess::capture(child.id()).unwrap();
            assert_eq!(
                GuideProcess::from_json(&crate::domain::json::Json::from_value(&stamp.value())),
                Some(stamp)
            );
            assert!(stamp.contains(child.id()));
            assert!(!stamp.contains(std::process::id()));
            assert!(!GuideProcess {
                start_ticks: stamp.start_ticks + 1,
                ..stamp
            }
            .live());
            stamp
        })();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!result.live());
    }
}
