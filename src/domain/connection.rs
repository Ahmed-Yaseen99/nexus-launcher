//! The connection state machine the UI is allowed to show.
//!
//! Truthfulness rules from planning/IMPLEMENTATION-CONTRACT.md:
//!  * the companion's `implementedMethods` list is the only claim of what is
//!    wired. A missing method shows a typed "not implemented" error and never a
//!    fake success, and it never counts as complete in the progress record;
//!  * a dead/EOF channel makes the UI unavailable; there is no auto-restart and
//!    no replay of side effects.

/// Reserved Core startup exit status for a profile already held by another Core.
pub const PROFILE_BUSY_EXIT: i32 = 73;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    /// The companion sent `ready`, but its handshake did not match this host.
    Rejected,
    Ready,
    Closed,
}

#[derive(Clone, Debug)]
pub struct HandshakeCheck {
    pub source_commit: String,
    pub profile: String,
    pub mode: String,
    pub implemented: Vec<String>,
    pub events: Vec<String>,
    pub problem: Option<String>,
}

/// Verifies `ready` against the host expectation: exact protocol (checked by the
/// wire decoder), exact source commit and the task-owned canonical profile.
pub fn verify_handshake(
    protocol_ok: bool,
    source_commit: &str,
    profile: &str,
    mode: &str,
    expected_profile: &str,
    implemented: Vec<String>,
    events: Vec<String>,
) -> HandshakeCheck {
    let mut problem = None;
    if !protocol_ok {
        problem = Some("protocol mismatch".to_string());
    } else if source_commit != crate::wire::EXPECTED_SOURCE_COMMIT {
        problem = Some(format!(
            "the companion was built from commit {source_commit}, expected {}",
            crate::wire::EXPECTED_SOURCE_COMMIT
        ));
    } else if !same_path(profile, expected_profile) {
        problem = Some(format!("the companion opened profile {profile:?}, expected the task-private {expected_profile:?}"));
    }
    HandshakeCheck {
        source_commit: source_commit.to_string(),
        profile: profile.to_string(),
        mode: mode.to_string(),
        implemented,
        events,
        problem,
    }
}

/// Canonical comparison: resolves `.`/`..` without touching the filesystem and
/// compares the result with a trailing separator removed.
pub fn same_path(left: &str, right: &str) -> bool {
    normalize(left) == normalize(right)
}

pub fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = String::new();
    if absolute {
        out.push('/');
    }
    out.push_str(&parts.join("/"));
    if out.is_empty() {
        out = if absolute { "/".into() } else { ".".into() };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_rejects_foreign_commit_or_profile() {
        let ok = verify_handshake(true, crate::wire::EXPECTED_SOURCE_COMMIT, "/a/b", "isolated", "/a/b/", vec![], vec![]);
        assert!(ok.problem.is_none());
        let wrong_commit = verify_handshake(true, "deadbeef", "/a/b", "isolated", "/a/b", vec![], vec![]);
        assert!(wrong_commit.problem.is_some());
        let wrong_profile = verify_handshake(true, crate::wire::EXPECTED_SOURCE_COMMIT, "/home/x", "isolated", "/a/b", vec![], vec![]);
        assert!(wrong_profile.problem.is_some());
    }

    #[test]
    fn path_normalization() {
        assert_eq!(normalize("/a/./b/../c/"), "/a/c");
        assert!(same_path("/a/c", "/a//c"));
    }
}
