//! Runtime-requested recipient selection. The launcher never sends this invite.
use super::{valid_id, ABORT, INVALID, OK, PENDING};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const MAX_REQUESTS: usize = 16;
const CHOICE_WINDOW: Duration = Duration::from_secs(180);
const RESULT_WINDOW: Duration = Duration::from_secs(10);

enum Phase {
    Choosing,
    Selected { recipient: String, handed_off: bool },
    Sent,
    Failed,
    Cancelled,
}
impl Phase {
    fn name(&self) -> &'static str {
        match self {
            Self::Choosing => "choosing",
            Self::Selected { .. } => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
    fn pending(&self) -> bool {
        matches!(self, Self::Choosing | Self::Selected { .. })
    }
}

struct Request {
    id: String,
    phase: Phase,
    deadline: Instant,
}
impl Request {
    fn settle(&mut self, phase: Phase, now: Instant) {
        self.phase = phase;
        self.deadline = now + RESULT_WINDOW;
    }
}

#[derive(Default)]
pub(super) struct Picker(Vec<Request>);
impl Picker {
    pub(super) fn prune(&mut self, now: Instant) {
        self.0.retain_mut(|row| {
            if row.deadline > now {
                return true;
            }
            if row.phase.pending() {
                row.settle(Phase::Cancelled, row.deadline);
                return row.deadline > now;
            }
            false
        });
    }
    pub(super) fn revoke(&mut self) {
        self.0.clear();
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.0.iter().any(|row| row.id.eq_ignore_ascii_case(id))
    }

    fn row(&mut self, id: &str) -> Option<&mut Request> {
        self.0
            .iter_mut()
            .find(|row| row.id.eq_ignore_ascii_case(id))
    }

    pub(super) fn present(&mut self, operation: &str, args: &[&str], now: Instant) -> bool {
        let id = match (operation, args) {
            ("present-activity", [id]) => id,
            ("present", [id, scid, template, session, a, b])
                if valid_id(scid)
                    && !template.is_empty()
                    && template.encode_utf16().count() <= 100
                    && !session.is_empty()
                    && session.encode_utf16().count() <= 100
                    && [template, session, a, b].iter().all(|text| {
                        text.encode_utf16().count() <= 1024
                            && !text.bytes().any(|b| b < b' ' || b == 0x7f)
                    }) =>
            {
                id
            }
            _ => return false,
        };
        if !valid_id(id) || self.0.len() >= MAX_REQUESTS || self.contains(id) {
            return false;
        }
        // Session namespace fields are validated only to recognize the runtime
        // contract. They are never kept or forwarded to the UI.
        self.0.push(Request {
            id: id.to_ascii_lowercase(),
            phase: Phase::Choosing,
            deadline: now + CHOICE_WINDOW,
        });
        true
    }

    pub(super) fn choose(&mut self, id: &str, recipient: &str, player: &str) -> bool {
        if !crate::core_social::xuid(recipient) || recipient == player {
            return false;
        }
        let Some(row) = self
            .row(id)
            .filter(|row| matches!(row.phase, Phase::Choosing))
        else {
            return false;
        };
        row.phase = Phase::Selected {
            recipient: recipient.into(),
            handed_off: false,
        };
        true
    }

    pub(super) fn selection(&mut self, id: &str) -> (u32, Vec<String>) {
        let Some(row) = self.row(id) else {
            return (INVALID, Vec::new());
        };
        match &mut row.phase {
            Phase::Choosing => (PENDING, Vec::new()),
            Phase::Selected {
                recipient,
                handed_off,
            } => {
                *handed_off = true;
                // Polls for the same request may read only the same recipient.
                // The runtime owns the actual send and reports its result.
                (OK, vec![recipient.clone()])
            }
            _ => (ABORT, Vec::new()),
        }
    }

    pub(super) fn complete(&mut self, id: &str, result: u32, now: Instant) -> bool {
        let Some(row) = self.row(id).filter(|row| {
            matches!(
                row.phase,
                Phase::Selected {
                    handed_off: true,
                    ..
                }
            )
        }) else {
            return false;
        };
        row.settle(
            if result == OK {
                Phase::Sent
            } else {
                Phase::Failed
            },
            now,
        );
        true
    }

    pub(super) fn cancel(&mut self, id: &str, runtime: bool, now: Instant) -> bool {
        let Some(row) = self.row(id) else {
            return false;
        };
        if matches!(row.phase, Phase::Choosing)
            || runtime && matches!(row.phase, Phase::Selected { .. })
        {
            row.settle(Phase::Cancelled, now);
            return true;
        }
        runtime && matches!(row.phase, Phase::Cancelled)
    }

    pub(super) fn project(&self) -> Vec<Value> {
        self.0
            .iter()
            .map(|row| json!({"id":row.id,"phase":row.phase.name()}))
            .collect()
    }
}
