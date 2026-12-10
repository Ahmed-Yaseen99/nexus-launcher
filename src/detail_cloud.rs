//! Presentation history only: no reads of save files, writes, or sync requests.
use crate::domain::{
    json::{Fields, Json},
    snapshot::AuthVm,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Finishing,
    Conflict,
    Resolver,
    Unavailable,
    Failed,
    SyncFailed,
    Upload,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub status: Status,
    pub warning: String,
    pub review: bool,
    reason: Option<&'static str>,
    code: Option<String>,
    ended: bool,
}

impl View {
    pub(crate) fn copy(&self, t: &crate::i18n::Lang) -> (String, String, String) {
        use Status::*;
        let label = match self.status {
            Finishing => t.text_cs("Finishing cloud saves…", "Dokončují se cloudové savy…"),
            Conflict | Resolver => t.text_cs("Cloud save conflict", "Konflikt cloudových savů"),
            Unavailable | Failed | SyncFailed => {
                t.text_cs("Cloud save failed", "Uložení do cloudu selhalo")
            }
            Upload | Other => {
                t.text_cs("Cloud save not confirmed", "Uložení do cloudu nepotvrzeno")
            }
        };
        let heading = match self.status {
            Conflict | Resolver => t.text_cs(
                "Local and cloud saves differ",
                "Místní a cloudový postup se liší",
            ),
            Unavailable if self.reason == Some("provider-start") => t.text_cs(
                "Cloud synchronization did not start",
                "Synchronizace s cloudem se nespustila",
            ),
            Unavailable => t.text_cs(
                "Cloud synchronization was unavailable",
                "Synchronizace s cloudem nebyla dostupná",
            ),
            Failed => t.text_cs("Final upload failed", "Závěrečné nahrání selhalo"),
            SyncFailed => t.text_cs(
                "Final cloud sync failed",
                "Závěrečná synchronizace s cloudem selhala",
            ),
            _ => label.clone(),
        };
        let mut detail=match (self.status,self.reason) {
            (Finishing,_)=>t.text_cs("Nexus is waiting for the game and cloud service to finish. The upload is not yet confirmed.","Nexus čeká na ukončení hry a cloudové služby. Nahrání ještě není potvrzené."),
            (Unavailable,Some("provider-start"))=>t.text_cs("The cloud save provider failed to start when the game opened.","Při spuštění hry se nepodařilo spustit službu cloudových savů."),
            (Unavailable,Some("provider-disabled"))=>t.text_cs("The runtime disabled the cloud save provider during play.","Runtime během hraní vypnul službu cloudových savů."),
            (Unavailable,_)=>t.text_cs("No cloud save provider was available for this play.","Během hraní nebyla dostupná služba cloudových savů."),
            (Failed,_)=>t.text_cs("The cloud save provider reported an error during the final upload.","Služba cloudových savů nahlásila chybu při závěrečném nahrávání."),
            (SyncFailed,_)=>t.text_cs("The final synchronization reported an error. Nexus could not confirm that the latest progress uploaded.","Závěrečná synchronizace nahlásila chybu. Nexus nemohl potvrdit nahrání nejnovějšího postupu."),
            (Upload,Some("file-provider"))=>t.text_cs("The file save provider reported an error. Nexus could not confirm the upload.","Poskytovatel ukládání souborů nahlásil chybu. Nexus nemohl potvrdit nahrání."),
            (Upload,Some("provider-release"))=>t.text_cs("The cloud save provider reported an error during shutdown. Nexus could not confirm the upload.","Služba cloudových savů nahlásila chybu při ukončování. Nexus nemohl potvrdit nahrání."),
            (Upload,Some("runtime-drain"))=>t.text_cs("The runtime reported an error while waiting for cloud saves to finish.","Runtime nahlásil chybu při čekání na dokončení cloudových savů."),
            (Upload,Some("finalization"))=>t.text_cs("Nexus could not verify the outcome of the cloud save operation.","Nexus nemohl ověřit výsledek ukládání do cloudu."),
            (Upload,Some("forced-stop"))=>t.text_cs("The game was forcibly stopped before Nexus could confirm the upload.","Hra byla nuceně ukončena dřív, než Nexus mohl potvrdit nahrání."),
            _=>t.text(&self.warning),
        };
        if self.ended && self.status == Unavailable {
            detail.push(' ');
            detail.push_str(&t.text_cs(
                "The latest progress may not have uploaded when the game closed.",
                "Nejnovější postup se při ukončení hry možná neodeslal.",
            ));
        }
        if let Some(code) = &self.code {
            detail.push_str("\n");
            detail.push_str(&t.text_cs("Error code: ", "Kód chyby: "));
            detail.push_str(code);
        }
        (label, heading, detail)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Scope(Option<String>, Option<String>, Option<bool>, bool);
impl Scope {
    fn from_snapshot(v: &Json) -> Self {
        let a = AuthVm::from_json(v);
        Self(a.username, a.player, a.stored, a.running)
    }
    fn signed_in(&self) -> bool {
        !self.3 && self.2 == Some(true) && self.0.as_ref().is_some_and(|s| !s.trim().is_empty())
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Install([Option<Json>; 6]);
#[derive(Default)]
pub(crate) struct History {
    scope: Option<Scope>,
    current: Option<String>,
    retired: Option<String>,
    current_install: Option<Install>,
    // Keep warnings for exact installed entries in this Launcher session,
    // not in a portable/account store. A later quiet exit does not prove sync.
    rows: Vec<(String, Install, View)>,
}
impl History {
    pub(crate) fn update(&mut self, snapshot: &Json) -> bool {
        let scope = Scope::from_snapshot(snapshot);
        let op = snapshot
            .child("gameOperation")
            .filter(|o| o.text("kind") == Some("launch"));
        let id = op
            .and_then(|o| o.text("id"))
            .filter(|id| !id.is_empty() && id.len() <= 256);
        let changed = self.scope.as_ref().is_some_and(|s| s != &scope);
        if changed {
            self.rows.clear();
            if let Some(id) = self.current.take() {
                self.retired = Some(id);
            }
            self.current_install = None;
        }
        let signed_in = scope.signed_in();
        self.scope = Some(scope);
        self.rows
            .retain(|(id, install, _)| game_install(snapshot, id).as_ref() == Some(install));
        if !signed_in {
            if let Some(id) = id {
                self.retired = Some(id.into());
            }
            self.current = None;
            self.current_install = None;
            return changed;
        }
        if id.is_some_and(|id| self.retired.as_deref() == Some(id)) {
            return changed;
        }
        let (Some(op), Some(op_id)) = (op, id) else {
            return changed;
        };
        let Some(id) = op.text("gameId") else {
            return changed;
        };
        let install = game_install(snapshot, id);
        if self.current.as_deref() == Some(op_id) && self.current_install != install {
            self.retired = self.current.take();
            self.current_install = None;
            return true;
        }
        self.current = Some(op_id.into());
        self.current_install = install.clone();
        let Some(install) = install else {
            return changed;
        };
        if let Some(view) = observed(snapshot, op) {
            self.rows.retain(|(game, _, _)| game != id);
            if self.rows.len() >= 64 {
                self.rows.remove(0);
            }
            self.rows.push((id.into(), install, view));
        }
        changed
    }

    pub(crate) fn for_game(&self, snapshot: &Json, id: &str) -> Option<View> {
        let scope = Scope::from_snapshot(snapshot);
        if !scope.signed_in() || self.scope.as_ref() != Some(&scope) {
            return None;
        }
        let install = game_install(snapshot, id)?;
        if let Some(op) = snapshot
            .child("gameOperation")
            .filter(|o| o.text("kind") == Some("launch") && o.text("gameId") == Some(id))
        {
            let current = op
                .text("id")
                .is_some_and(|id| self.current.as_deref() == Some(id));
            if current && self.current_install.as_ref() == Some(&install) {
                if let Some(view) = observed(snapshot, op) {
                    return Some(view);
                }
                if op.text("status") == Some("finalizing")
                    && op.flag("offline") == Some(false)
                    && op.flag("cloudSession") == Some(true)
                {
                    return Some(View {
                        status: Status::Finishing,
                        warning: String::new(),
                        review: false,
                        reason: None,
                        code: None,
                        ended: false,
                    });
                }
            }
        }
        self.rows
            .iter()
            .find(|(game, stored, _)| game == id && stored == &install)
            .map(|(_, _, view)| {
                let mut view = view.clone();
                view.review = false;
                view
            })
    }
}
fn game_install(snapshot: &Json, id: &str) -> Option<Install> {
    if id.is_empty() {
        return None;
    }
    let game = snapshot
        .items("games")
        .into_iter()
        .find(|g| g.text("id") == Some(id))?;
    game.text("path").filter(|p| !p.is_empty())?;
    Some(Install(
        [
            "path",
            "origin",
            "importIdentity",
            "packageName",
            "runtimePrefixIdentity",
            "storeId",
        ]
        .map(|key| game.child(key).cloned()),
    ))
}
fn observed(snapshot: &Json, op: &Json) -> Option<View> {
    let warning = op
        .text("cloudSaveWarning")
        .filter(|s| !s.trim().is_empty() && s.len() <= 2048)?;
    let status = match op.text("cloudSaveWarningKind") {
        Some("conflict-with-resolver") => Status::Resolver,
        Some("conflict") => Status::Conflict,
        Some("upload-failed") => Status::Failed,
        Some("sync-failed") => Status::SyncFailed,
        Some("upload-unconfirmed") => Status::Upload,
        Some("unavailable") => Status::Unavailable,
        _ => Status::Other,
    };
    let reason = [
        "provider-start",
        "provider-disabled",
        "provider-unavailable",
        "final-upload",
        "final-sync",
        "file-provider",
        "provider-release",
        "runtime-drain",
        "finalization",
        "forced-stop",
        "conflict",
    ]
    .into_iter()
    .find(|r| op.text("cloudSaveReason") == Some(*r));
    let code = op
        .text("cloudSaveErrorCode")
        .filter(|code| {
            code.strip_prefix("0x").is_some_and(|hex| {
                hex.len() == 8
                    && hex.as_bytes().iter().all(u8::is_ascii_hexdigit)
                    && u32::from_str_radix(hex, 16).is_ok_and(|hr| hr >> 31 == 1)
            })
        })
        .map(str::to_owned);
    let ended = matches!(op.text("status"), Some("complete" | "failed" | "cancelled"));
    Some(View {
        status,
        warning: warning.into(),
        review: ended && snapshot.flag("cloudSaveWarningAcknowledged") != Some(true),
        reason,
        code,
        ended,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(op: serde_json::Value) -> serde_json::Value {
        json!({"auth":{"stored":true,"username":"store-fixture","player":"player-fixture"},
             "games":[{"id":"one","path":"/inert/one"},{"id":"two","path":"/inert/two"}],"gameOperation":op})
    }
    #[test]
    fn warnings_stay_with_exact_game_after_another_launch_and_ack_is_current_only() {
        let mut history = History::default();
        let mut state = snapshot(
            json!({"gameId":"one","kind":"launch","id":"one-run","status":"complete",
            "cloudSaveWarningKind":"conflict-with-resolver","cloudSaveWarning":"Keep local saves"}),
        );
        history.update(&Json::from_value(&state));
        let view = history.for_game(&Json::from_value(&state), "one").unwrap();
        assert_eq!(view.status, Status::Resolver);
        assert!(view.review);
        state["cloudSaveWarningAcknowledged"] = true.into();
        history.update(&Json::from_value(&state));
        assert!(
            !history
                .for_game(&Json::from_value(&state), "one")
                .unwrap()
                .review
        );
        state["gameOperation"] =
            json!({"gameId":"two","kind":"launch","id":"two-run","status":"running"});
        history.update(&Json::from_value(&state));
        assert!(history.for_game(&Json::from_value(&state), "two").is_none());
        assert_eq!(
            history
                .for_game(&Json::from_value(&state), "one")
                .unwrap()
                .warning,
            "Keep local saves"
        );
        state["games"][0]["path"] = "/inert/replaced".into();
        history.update(&Json::from_value(&state));
        assert!(history.for_game(&Json::from_value(&state), "one").is_none());
    }
    #[test]
    fn account_switch_does_not_readopt_old_warning_and_offline_cleanup_is_not_sync() {
        let mut history = History::default();
        let mut state = snapshot(
            json!({"gameId":"one","kind":"launch","id":"old","status":"complete","cloudSaveWarning":"Previous account"}),
        );
        let mut signed_out = state.clone();
        signed_out["auth"] = serde_json::Value::Null;
        let mut reconnect = History::default();
        reconnect.update(&Json::from_value(&signed_out));
        assert!(reconnect
            .for_game(&Json::from_value(&signed_out), "one")
            .is_none());
        reconnect.update(&Json::from_value(&state));
        assert!(reconnect
            .for_game(&Json::from_value(&state), "one")
            .is_none());
        history.update(&Json::from_value(&state));
        assert!(history
            .for_game(&Json::from_value(&signed_out), "one")
            .is_none());
        state["auth"]["running"] = true.into();
        history.update(&Json::from_value(&state));
        state["auth"]["running"] = false.into();
        state["auth"]["player"] = "other".into();
        history.update(&Json::from_value(&state));
        history.update(&Json::from_value(&state));
        assert!(history.for_game(&Json::from_value(&state), "one").is_none());
        state["gameOperation"] = json!({"gameId":"one","kind":"launch","id":"new","status":"finalizing","cloudSession":true,"offline":true});
        history.update(&Json::from_value(&state));
        assert!(history.for_game(&Json::from_value(&state), "one").is_none());
        state["gameOperation"]["offline"] = false.into();
        history.update(&Json::from_value(&state));
        assert_eq!(
            history
                .for_game(&Json::from_value(&state), "one")
                .unwrap()
                .status,
            Status::Finishing
        );
        state["gameOperation"]["status"] = "complete".into();
        history.update(&Json::from_value(&state));
        assert!(history.for_game(&Json::from_value(&state), "one").is_none());
    }
}
