//! Background achievement notices for the current owned Xbox session.
//!
//! Read-only and strictly scoped. At most one background `game-achievements`
//! read is in flight, keyed to one exact operation, game and Xbox player, and
//! it carries a private request label, so detail-view or manual reads can never
//! be mistaken for it. The first complete authenticated result is a silent
//! baseline that also sets a session fence; a card is admitted only for an
//! achievement absent from that baseline whose unlock time is after the fence.
use super::{overlay_text, AchievementKey, Controller, Key, Scope, NOTICE_ACHIEVEMENTS};
use crate::domain::json::{Fields, Json};
use crate::native_overlay::{AvatarPixels, Notice, NoticeKind};
use crate::{generated::App, wire::Wire};
use serde_json::Value;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Regular read cadence while a fully scoped session is playing.
const POLL_OK: Duration = Duration::from_secs(22);
/// Slower cadence after a failed, partial or unusable read.
const POLL_RETRY: Duration = Duration::from_secs(50);
/// A reply older than this is late and is never admitted.
const REQUEST_TTL: Duration = Duration::from_secs(36);
/// Modest Xbox/host clock skew. An unlock slightly before the fence or slightly
/// in the future is still accepted; anything older stays silent.
const CLOCK_SKEW: TimeDelta = TimeDelta::seconds(30);
/// Icon lookup for a queued achievement card (the renderer crops to square).
const AVATAR_WAIT: Duration = Duration::from_millis(600);
const MAX_ITEMS: usize = 500;
const MAX_KNOWN: usize = 2048;
const MAX_ICONS: usize = 64;
const MAX_TITLE: usize = 120;
const MAX_NAME: usize = 160;
const MAX_DESCRIPTION: usize = 180;
const MAX_SCORE: f64 = 10_000.0;

/// Exact session a baseline belongs to. Any difference resets the baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    operation: String,
    game: String,
    player: String,
    login: Option<String>,
    title: String,
}

#[derive(Clone, Debug)]
struct Request {
    id: String,
    session: Session,
    started: Instant,
}

/// One confirmed unlock admitted from a complete, scoped result.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Unlock {
    id: String,
    name: String,
    description: String,
    score: Option<u16>,
    icon: Option<String>,
}

#[derive(Default)]
pub(crate) struct AchievementNotices {
    /// Session the baseline belongs to. `None` before any complete result.
    session: Option<Session>,
    /// Host instant the silent baseline completed. Admission needs an unlock
    /// strictly after this fence, so a delayed sync of an achievement earned
    /// before the session started stays silent.
    fence: Option<DateTime<Utc>>,
    /// Ids present in the baseline or already settled for this session.
    known: HashSet<String>,
    /// Our single outstanding background read.
    request: Option<Request>,
    /// Earliest instant of the next read attempt.
    next: Option<Instant>,
    /// The last read failed or was unusable; the next attempt is slower.
    failing: bool,
    /// Icon wait for the achievement card at the head of the notice queue.
    avatar_wait: Option<(AchievementKey, Instant)>,
    /// Icons for admitted unlocks only, keyed by achievement id.
    icons: Vec<(String, String)>,
}

impl AchievementNotices {
    fn clear(&mut self) {
        self.request = None;
        self.icons.clear();
        // The current session itself is rebound by the poll driver; the
        // baseline, fence and known ids are discarded so a switch starts over.
        self.session = None;
        self.fence = None;
        self.known.clear();
        self.next = None;
        self.failing = false;
        self.avatar_wait = None;
    }
    fn failed(&mut self) {
        self.failing = true;
        self.next = Some(Instant::now() + POLL_RETRY);
    }
    fn succeeded(&mut self) {
        self.failing = false;
        self.next = Some(Instant::now() + POLL_OK);
    }
    fn remember_icon(&mut self, id: &str, url: &str) {
        if self.icons.iter().any(|(known, _)| known == id) {
            return;
        }
        if self.icons.len() >= MAX_ICONS {
            self.icons.remove(0);
        }
        self.icons.push((id.to_owned(), url.to_owned()));
    }
    fn icon(&self, id: &str) -> Option<&str> {
        self.icons.iter().find(|(known, _)| known == id).map(|(_, url)| url.as_str())
    }
}

fn parse_time(value: Option<&Json>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?;
    if text.is_empty() || text.len() > 40 {
        return None;
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Validated rows from a complete, correctly scoped result.
///
/// Returns every unlocked id so the baseline can be built, plus whether each
/// row carried a parseable unlock time. A malformed, partial, foreign or
/// revoked-inconsistent result rejects the whole response: it neither emits a
/// card nor perturbs the baseline.
fn unlocks(result: &Json, operation: &str) -> Option<Vec<(String, Option<DateTime<Utc>>)>> {
    if result.get("operationId")?.as_str()? != operation
        || result.get("status")?.as_str()? != "available"
        || result.get("partial")?.as_bool()?
    {
        return None;
    }
    let items = result.get("items")?.as_list()?;
    if items.len() > MAX_ITEMS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in items {
        let state = row.get("state")?.as_str()?;
        let revoked = row.get("revoked")?.as_bool()?;
        let id = row.get("id")?.as_str()?;
        if id.is_empty() || id.len() > 180 || !seen.insert(id.to_owned()) {
            return None;
        }
        if state != "unlocked" {
            // Locked and in-progress rows are history for this purpose.
            continue;
        }
        // A permitted null date is legitimate history: remember the id (so it
        // can never notify later) but it can never be admitted.
        let at = match row.get("unlockedAt") {
            None | Some(Json::Null) => None,
            Some(value) => Some(parse_time(Some(value))?),
        };
        // A revoked row that still claims an unlock is contradictory.
        if revoked && at.is_some() {
            return None;
        }
        if revoked {
            continue;
        }
        out.push((id.to_owned(), at));
    }
    Some(out)
}

fn display_name(row: &Json, key: &str, limit: usize) -> Option<String> {
    let text = row.get(key)?.as_str()?;
    let text = super::preview(text, limit);
    (!text.is_empty()).then_some(text)
}

fn score(row: &Json) -> Option<u16> {
    row.get("gamerscore")
        .and_then(Json::as_number)
        .filter(|value| *value >= 0.0 && *value <= MAX_SCORE)
        .map(|value| value as u16)
}

fn icon(row: &Json) -> Option<String> {
    row.get("iconUrl")
        .and_then(Json::as_str)
        .filter(|url| url.len() <= 2048 && crate::images::is_allowed(url))
        .map(str::to_owned)
}

/// Find the exact row for an admitted id, so name, score and icon always come
/// from the same validated payload rather than a second, unvalidated scan.
fn row_for<'a>(result: &'a Json, id: &str) -> Option<&'a Json> {
    result
        .get("items")?
        .as_list()?
        .iter()
        .find(|row| row.get("id").and_then(Json::as_str) == Some(id))
}

/// The exact owned scope a background read may use. All must hold: online, an
/// owned running operation that is not offline, Core's explicit achievement
/// notice capability, a captured guide process (a managed signed-in title), an
/// available overlay display, and a signed-in Xbox player not mid-sign-in.
fn session(controller: &Controller, online: bool) -> Option<Session> {
    if !online || !controller.companion_note.is_empty() {
        return None;
    }
    let operation = controller.snapshot.child("gameOperation")?;
    if operation.flag("offline") != Some(false) || operation.flag("achievementNotices") != Some(true) {
        return None;
    }
    operation.child("guideProcess")?;
    if !controller.implemented("game-achievements") || !controller.guide_display.status.supported() {
        return None;
    }
    let scope = Scope::current(&controller.snapshot)?;
    let player = scope.player.clone().or_else(|| scope.login.clone())?;
    let title = controller
        .snapshot
        .items("games")
        .iter()
        .find(|game| game.text("id") == Some(scope.game.as_str()))
        .and_then(|game| game.text("title"))
        .and_then(|title| {
            let title = super::preview(title, MAX_TITLE);
            (!title.is_empty()).then_some(title)
        })
        .unwrap_or_else(|| overlay_text(&controller.lang, "this game", "této hře"));
    Some(Session {
        operation: scope.operation,
        game: scope.game,
        player,
        login: scope.login,
        title,
    })
}

impl Controller {
    /// Reset the baseline and any outstanding read whenever the owned session,
    /// the signed-in Xbox account, connectivity, the notice capability or the
    /// display capability changes, or the game stops. A reply that arrives in
    /// the same snapshot tick as a loss is therefore never admitted.
    pub(crate) fn check_achievement_notice_scope(&mut self) {
        if self.achievement_notices.session.is_none() {
            return;
        }
        let online = self
            .snapshot
            .child("connectivity")
            .and_then(|value| value.text("state"))
            == Some("online");
        let playing = online
            && self.companion_note.is_empty()
            && self.implemented("game-achievements")
            && self.guide_display.status.supported()
            && self.snapshot.child("gameOperation").is_some_and(|operation| {
                operation.flag("offline") == Some(false)
                    && operation.flag("achievementNotices") == Some(true)
                    && operation.child("guideProcess").is_some()
            });
        let current = playing.then(|| Scope::current(&self.snapshot)).flatten();
        let same = current.is_some_and(|scope| {
            let player = scope.player.clone().or_else(|| scope.login.clone());
            self.achievement_notices.session.as_ref().is_some_and(|session| {
                session.operation == scope.operation
                    && session.game == scope.game
                    && player.as_deref() == Some(session.player.as_str())
                    && session.login == scope.login
            })
        });
        if !same {
            self.achievement_notices.clear();
        }
    }

    /// Poll driver. Emits nothing without an eligible session, never overlaps
    /// two reads and always waits out the current cadence or backoff.
    pub(in crate::controller) fn advance_achievement_notices(&mut self, ui: &App, wire: &Wire) {
        let online = self
            .snapshot
            .child("connectivity")
            .and_then(|value| value.text("state"))
            == Some("online");
        let current = session(self, online);
        if current != self.achievement_notices.session {
            // A different or missing session invalidates the baseline, fence
            // and any outstanding read before we consider a new request.
            self.achievement_notices.clear();
            self.achievement_notices.session = current.clone();
        }
        let Some(current) = current else { return };
        let now = Instant::now();
        // A discarded or abandoned read can still be outstanding on the wire
        // after a scope reset. Never start a second one behind that label: the
        // reply handler only accepts our own id, so the stale reply is ignored
        // and this guard also keeps at most one background read in flight.
        let outstanding = self
            .pending_labels
            .values()
            .any(|label| label == NOTICE_ACHIEVEMENTS);
        if outstanding
            || self.achievement_notices.request.is_some()
            || self.achievement_notices.next.is_some_and(|next| now < next)
        {
            return;
        }
        match self.send(
            ui,
            wire,
            "game-achievements",
            vec![json!(current.game), json!({ "operationId": current.operation })],
            NOTICE_ACHIEVEMENTS,
        ) {
            Ok(id) => {
                self.achievement_notices.request = Some(Request {
                    id,
                    session: current,
                    started: now,
                });
            }
            Err(_) => self.achievement_notices.failed(),
        }
    }

    /// Scoped reply handler. Bound to the private label, our own in-flight
    /// request id, the exact operation, game and player, and a non-late reply.
    pub(crate) fn game_achievement_notice_reply(&mut self, id: &str, ok: bool, result: &Value) {
        // The controller receives wire results as `Value`; everything below is
        // evaluated on one snapshot of that payload.
        let result = Json::from_value(result);
        let owned = self
            .achievement_notices
            .request
            .as_ref()
            .is_some_and(|request| request.id == id);
        if !owned {
            return;
        }
        let request = self.achievement_notices.request.take().unwrap();
        // An account or launch switch while the read was outstanding drops it,
        // as does a reply that arrived after its bounded lifetime.
        if self.achievement_notices.session.as_ref() != Some(&request.session)
            || request.started.elapsed() > REQUEST_TTL
        {
            self.achievement_notices.clear();
            return;
        }
        let Some(rows) = ok.then(|| unlocks(&result, &request.session.operation)).flatten() else {
            // Error, partial, unavailable or foreign result: no card, and the
            // next attempt backs off instead of reading faster.
            self.achievement_notices.failed();
            return;
        };
        self.achievement_notices.succeeded();
        let now = Utc::now();
        let fence = self.achievement_notices.fence;
        let mut fresh = Vec::new();
        for (id, at) in rows {
            if !self.achievement_notices.known.insert(id.clone()) {
                continue;
            }
            // The first complete result is the silent baseline: it sets the
            // fence and never notifies, whatever it contains.
            let Some(fence) = fence else { continue };
            // Strictly after the completed baseline. A delayed sync of an
            // unlock earned just before it would otherwise be a false positive,
            // so the lower bound gets no skew allowance.
            let is_fresh = at.is_some_and(|at| at > fence && at <= now + CLOCK_SKEW);
            if is_fresh {
                let row = row_for(&result, &id);
                fresh.push(Unlock {
                    name: row.and_then(|row| display_name(row, "name", MAX_NAME)).unwrap_or_default(),
                    description: row
                        .and_then(|row| display_name(row, "description", MAX_DESCRIPTION))
                        .unwrap_or_default(),
                    score: row.and_then(score),
                    icon: row.and_then(icon),
                    id,
                });
            }
        }
        self.achievement_notices.fence.get_or_insert(now);
        if self.achievement_notices.known.len() > MAX_KNOWN {
            // Absurdly large catalog: restart the silent baseline rather than
            // forgetting ids that could then be admitted twice.
            let session = self.achievement_notices.session.clone();
            self.achievement_notices.clear();
            self.achievement_notices.session = session;
        }
        // Remember artwork only for what can actually be shown, so a title with
        // hundreds of rows cannot exhaust the cache with locked icons.
        for unlock in &fresh {
            if let Some(url) = unlock.icon.as_deref() {
                self.achievement_notices.remember_icon(&unlock.id, url);
            }
            self.record_achievement_notice(request.session.clone(), unlock.clone());
        }
    }

    fn record_achievement_notice(&mut self, session: Session, unlock: Unlock) {
        // The renderer draws its own unlock header, so the card title carries
        // the achievement and the body carries its own description, or the
        // active game name when the description is empty (for example a secret
        // achievement), rather than repeating the unlock header.
        let title = if unlock.name.is_empty() {
            overlay_text(&self.lang, "Achievement unlocked", "Úspěch odemčen")
        } else {
            unlock.name
        };
        let body = if unlock.description.is_empty() {
            session.title.clone()
        } else {
            unlock.description
        };
        self.game_notices.record(
            Key::Achievement(AchievementKey {
                operation: session.operation,
                game: session.game,
                player: session.player,
                id: unlock.id,
            }),
            Notice {
                kind: NoticeKind::Achievement {
                    score: unlock.score,
                    czech: self.lang.code().split('-').next() == Some("cs"),
                },
                title,
                body,
                avatar: None,
            },
        );
    }

    /// Icon for the achievement card at the head of the notice queue, using the
    /// shared bounded image loader. Degrades to neutral art instead of waiting.
    pub(in crate::controller) fn prepare_achievement_avatar(&mut self) -> bool {
        let Some((key, card)) = self.game_notices.queued.front() else { return true };
        if !matches!(card.kind, NoticeKind::Achievement { .. }) {
            return true;
        }
        let Some(key) = key.achievement().cloned() else { return true };
        let icon = self
            .achievement_notices
            .icon(&key.id)
            .filter(|url| url.len() <= 2048 && crate::images::is_allowed(url))
            .map(str::to_owned);
        let avatar = icon
            .as_deref()
            .and_then(|url| self.peek_avatar(Some(url)))
            .and_then(|image| AvatarPixels::from_image(&image));
        if let Some(avatar) = avatar {
            if let Some((_, card)) = self.game_notices.queued.front_mut() {
                card.avatar = Some(avatar);
            }
            return true;
        }
        if icon.is_none() {
            return true;
        }
        let now = Instant::now();
        if self
            .achievement_notices
            .avatar_wait
            .as_ref()
            .is_none_or(|(waiting, _)| waiting != &key)
        {
            self.achievement_notices.avatar_wait = Some((key.clone(), now + AVATAR_WAIT));
        }
        self.achievement_notices
            .avatar_wait
            .as_ref()
            .is_some_and(|(waiting, until)| waiting == &key && now >= *until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(operation: &str, rows: serde_json::Value) -> Json {
        Json::from_value(&json!({
            "operationId": operation,
            "status": "available",
            "partial": false,
            "items": rows,
        }))
    }
    fn unlocked(id: &str, at: DateTime<Utc>) -> serde_json::Value {
        json!({"id":id,"name":"Fixture","description":"","state":"unlocked","secret":false,
               "revoked":false,"gamerscore":10,"progress":null,"unlockedAt":at.to_rfc3339(),"iconUrl":null})
    }

    #[test]
    fn only_complete_scoped_results_are_accepted() {
        let now = Utc::now();
        assert!(unlocks(&result("op", json!([unlocked("a", now)])), "op").is_some());
        assert!(unlocks(&result("other", json!([unlocked("a", now)])), "op").is_none());
        let mut error = json!({"operationId":"op","status":"error","partial":false,"items":[]});
        assert!(unlocks(&Json::from_value(&error), "op").is_none());
        error["status"] = json!("available");
        assert!(unlocks(&Json::from_value(&error), "op").is_some());
        let mut partial = json!({"operationId":"op","status":"available","partial":true,"items":[unlocked("a", now)]});
        assert!(unlocks(&Json::from_value(&partial), "op").is_none());
        partial["partial"] = json!(false);
        assert!(unlocks(&Json::from_value(&partial), "op").is_some());
    }

    #[test]
    fn duplicate_malformed_and_revoked_rows_reject_the_result() {
        let now = Utc::now();
        let mut duplicate = json!({"operationId":"op","status":"available","partial":false,
            "items":[unlocked("a", now), unlocked("a", now)]});
        assert!(unlocks(&Json::from_value(&duplicate), "op").is_none());
        let mut bad = json!({"operationId":"op","status":"available","partial":false,
            "items":[unlocked("a", now)]});
        bad["items"][0]["unlockedAt"] = json!("not-a-date");
        assert!(unlocks(&Json::from_value(&bad), "op").is_none());
        let mut revoked = json!({"operationId":"op","status":"available","partial":false,
            "items":[unlocked("a", now)]});
        revoked["items"][0]["revoked"] = json!(true);
        assert!(unlocks(&Json::from_value(&revoked), "op").is_none());
        revoked["items"][0]["revoked"] = json!(false);
        revoked["items"][0]["state"] = json!("locked");
        let rows = unlocks(&Json::from_value(&revoked), "op").unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn null_unlock_date_is_history_not_a_rejection() {
        let mut value = json!({"operationId":"op","status":"available","partial":false,
            "items":[unlocked("a", Utc::now())]});
        value["items"][0]["unlockedAt"] = serde_json::Value::Null;
        let rows = unlocks(&Json::from_value(&value), "op").unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.is_none());
    }

    #[test]
    fn achievement_wire_keeps_baseline_silent_then_admits_once_and_rejects_stale_reply() {
        use std::rc::Rc;
        use slint::platform::software_renderer::{MinimalSoftwareWindow,RepaintBufferType};
        struct TestPlatform(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(&self)->Result<Rc<dyn slint::platform::WindowAdapter>,slint::PlatformError> {Ok(self.0.clone())}
        }
        slint::platform::set_platform(Box::new(TestPlatform(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)))).unwrap();
        let ui=App::new().unwrap();
        let (wire,frames)=Wire::capturing_for_tests();
        let mut c=Controller::new(crate::i18n::Lang::new("en"));
        c.guide_display.status=crate::native_overlay::DisplayCapability::Ready;
        c.implemented=vec!["game-achievements".into()];
        let mut snapshot=json!({"gameOperation":{"kind":"launch","status":"running","id":"op-first","gameId":"fixture","offline":false,
            "achievementNotices":true,"guideProcess":{"leader":"2","startTicks":"2"}},
            "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},"connectivity":{"state":"online"}});
        c.snapshot=Json::from_value(&snapshot);
        c.game_notices.show=true;
        let poll=|c:&mut Controller| {
            c.achievement_notices.next=Some(Instant::now());
            c.advance_achievement_notices(&ui,&wire);
            let raw=frames.try_recv().unwrap();
            let frame:Value=serde_json::from_slice(&raw[4..]).unwrap();
            assert_eq!(frame["method"],"game-achievements");
            assert_eq!(frame["args"],json!(["fixture",{"operationId":"op-first"}]));
            let id=frame["id"].as_str().unwrap().to_owned();
            assert_eq!(c.pending_labels[&id],NOTICE_ACHIEVEMENTS);
            c.advance_achievement_notices(&ui,&wire);
            assert!(frames.try_recv().is_err(),"one background read in flight");
            wire.complete_request(&id);
            id
        };
        let payload=|items:Value|json!({"operationId":"op-first","status":"available","partial":false,"items":items});
        let old=unlocked("history",Utc::now()-TimeDelta::days(1));
        let first=poll(&mut c);
        c.response(&ui,&wire,&first,true,&payload(json!([old])),None);
        assert!(c.game_notices.queued.is_empty(),"first complete result is silent");
        let date=c.achievement_notices.fence.unwrap();
        let mut fresh=unlocked("new",date+TimeDelta::seconds(1));
        fresh["description"]="Complete the game".into();
        let items=payload(json!([old,unlocked("late-history",date-TimeDelta::seconds(2)),fresh]));
        let second=poll(&mut c);
        c.game_achievement_notice_reply("unowned-detail",true,&items);
        assert!(c.game_notices.queued.is_empty());
        c.response(&ui,&wire,&second,true,&items,None);
        assert_eq!(c.game_notices.queued.len(),1);
        assert_eq!(c.game_notices.queued[0].1.body,"Complete the game");
        assert_eq!(c.game_notices.queued[0].1.kind,NoticeKind::Achievement {score:Some(10),czech:false});
        let third=poll(&mut c);
        c.response(&ui,&wire,&third,true,&items,None);
        assert_eq!(c.game_notices.queued.len(),1,"repeated read cannot queue another card");
        let stale=poll(&mut c);
        snapshot["connectivity"]["state"]="offline".into();
        c.snapshot=Json::from_value(&snapshot);
        c.check_game_notice_scope();
        c.response(&ui,&wire,&stale,true,&payload(json!([unlocked("not-current",Utc::now())])),None);
        assert!(c.achievement_notices.session.is_none());
        assert_eq!(c.game_notices.queued.len(),1,"an old reply cannot admit a new card after disconnect");
    }

    #[test]
    fn admission_fence_requires_a_strictly_later_unlock() {
        let now = Utc::now();
        let fence = now - TimeDelta::seconds(60);
        let fresh = |at: DateTime<Utc>| at > fence && at <= now + CLOCK_SKEW;
        assert!(fresh(now - TimeDelta::seconds(10)));
        assert!(fresh(fence + TimeDelta::seconds(1)));
        // Delayed sync of an unlock earned just before the baseline: silent.
        assert!(!fresh(fence - TimeDelta::seconds(2)));
        assert!(!fresh(fence));
        // Skew is allowed only on the future bound.
        assert!(fresh(now + TimeDelta::seconds(20)));
        assert!(!fresh(now + TimeDelta::seconds(120)));
    }
}
