//! Uses existing read-only social channels, with independent request ownership.
use super::*;
use std::time::{Duration, Instant};
fn inbox_delay(in_game: bool, failures: u8) -> Duration {
    if !in_game {
        return Duration::from_secs(60);
    }
    let base = crate::core_social::INBOX_FRESHNESS;
    base.saturating_mul(1 << failures.min(4))
        .min(Duration::from_secs(60))
}
impl Controller {
    pub(crate) fn game_updates_requestable(&self) -> bool {
        self.can_check_game_updates()
            && !self.pending.values().any(|method| matches!(method.as_str(), "check-game-updates" | "game-update-preview"))
            && !self.snapshot.child("componentUpdates").is_some_and(|status| status.flag("applying")==Some(true))
    }
    pub fn set_notification_store(&mut self, profile: &std::path::Path) {
        if profile.is_absolute() {
            self.notifications.storage = Some(profile.join("notification-reads"));
            self.notifications.loaded = false;
            self.local_ui_profile = Some(profile.to_owned());
            self.images.set_cache_profile(profile);
        }
    }
    pub fn advance_notifications(&mut self, ui: &App, wire: &Wire, visible: bool, focused: bool) {
        self.notifications.sync(&self.snapshot);
        self.advance_achievement_notices(ui,wire);
        if visible { self.advance_chat_invite_mailbox(ui, wire); }
        let game_inbox = self.game_notice_inbox_due();
        if game_inbox {
            self.advance_game_notice_sender(ui, wire);
        }
        if !visible && !game_inbox {
            return;
        }
        if visible
            && self.implemented("check-game-updates")
            && self
                .notifications
                .next_updates
                .is_some_and(|next| Instant::now() >= next)
        {
            self.notifications.next_updates =
                Some(Instant::now() + std::time::Duration::from_secs(10));
            if self.game_updates_requestable()
                && crate::notifications::updates_due(&self.snapshot, chrono::Utc::now())
            {
                if self
                    .send(
                        ui,
                        wire,
                        "check-game-updates",
                        vec![json!({"background":true})],
                        "background-game-updates",
                    )
                    .is_ok()
                {
                    self.notifications.next_updates =
                        Some(Instant::now() + std::time::Duration::from_secs(1800));
                }
            }
        }
        let auth_running =
            self.snapshot.child("auth").and_then(|v| v.flag("running")) == Some(true);
        if focused
            && self.social_open
            && self.social.tab == "chats"
            && !self.social.choosing_chat
            && !self.notifications_open
            && self.dialog.is_none()
            && self.picker.is_none()
            && !self.content.open
            && !ui.get_shutdown_pending()
            && !ui.get_booting()
            && !auth_running
            && self.notifications.account.is_some()
            && self.social.identity == self.notifications.account
        {
            if let (Some(peer), Some(messages)) = (
                self.social.selected.as_deref(),
                self.social.conversation.as_ref(),
            ) {
                let old = self.notifications.reads.clone();
                self.notifications.viewed(peer, messages);
                if old != self.notifications.reads {
                    self.paint(ui);
                }
            }
        }
        if self.notifications.scope.is_some()
            && !auth_running
            && !self.notifications.friends_attempted
            && self.implemented("xbox-social-friends")
        {
            self.notifications.friends_attempted = true;
            if !self
                .pending
                .values()
                .any(|value| value == "xbox-social-friends")
            {
                let owner = self.notifications.scope.clone().unwrap();
                if let Ok(id) = self.send(
                    ui,
                    wire,
                    "xbox-social-friends",
                    vec![],
                    "notification-friends",
                ) {
                    self.notifications.friends_request = Some((id, owner));
                }
            }
        }
        if self.notifications.scope.is_none()
            || !self.implemented("xbox-social-inbox")
            || auth_running
            || self.notifications.inbox_request.is_some()
            || (game_inbox
                && self
                    .pending
                    .values()
                    .any(|method| method == "xbox-social-inbox"))
            || self
                .notifications
                .next
                .is_some_and(|next| Instant::now() < next)
        {
            return;
        }
        self.notifications.next =
            Some(Instant::now() + inbox_delay(game_inbox, self.notifications.inbox_failures));
        let owner = self.notifications.scope.clone().unwrap();
        match self.send(ui, wire, "xbox-social-inbox", vec![], "notification-inbox") {
            Ok(id) => {
                self.bind_game_notice_inbox(&id);
                self.notifications.inbox_request = Some((id, owner));
            }
            Err(_) => {
                self.set_notice_inbox_schedule(game_inbox, false);
                self.notifications.failed = true;
                self.paint(ui);
            }
        }
    }
    fn set_notice_inbox_schedule(&mut self, in_game: bool, ok: bool) {
        let failures = if ok {
            0
        } else {
            self.notifications.inbox_failures.saturating_add(1)
        };
        self.notifications.inbox_failures = failures;
        // Count from the response, not the moment it queued for the worker.
        self.notifications.next = Some(Instant::now() + inbox_delay(in_game, failures));
    }
    pub(super) fn notification_response(
        &mut self,
        ui: &App,
        wire: &Wire,
        id: &str,
        label: &str,
        ok: bool,
        result: &Value,
    ) {
        self.notifications.sync(&self.snapshot);
        if !self.notifications.accept(id, label == "notification-inbox") {
            return;
        }
        if label == "notification-inbox" {
            self.set_notice_inbox_schedule(self.game_notice_inbox_due(), ok);
            self.notifications.failed = !ok;
            if ok {
                self.receive_game_notice_inbox(id, result);
                self.notifications.inbox = Some(Json::from_value(result));
                if self.social.identity == self.notifications.account {
                    self.social.inbox = self.notifications.inbox.clone();
                }
                if self.implemented("xbox-social-friends")
                    && (!self.game_notice_inbox_due() || self.notifications.friends.is_none())
                    && self.notifications.friends_request.is_none()
                    && self
                        .notifications
                        .inbox
                        .as_ref()
                        .is_some_and(|v| v.items("").iter().any(|r| r.flag("unread") == Some(true)))
                {
                    let owner = self.notifications.scope.clone().unwrap();
                    if let Ok(request) = self.send(
                        ui,
                        wire,
                        "xbox-social-friends",
                        vec![],
                        "notification-friends",
                    ) {
                        self.notifications.friends_request = Some((request, owner));
                    }
                }
            }
        } else if ok {
            self.notifications.friends = Some(Json::from_value(result));
            if self.social.identity == self.notifications.account {
                self.social.friends = self.notifications.friends.clone();
            }
        }
        self.paint(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_notice_poll_uses_freshness_and_backs_off_without_affecting_desktop() {
        assert_eq!(inbox_delay(true, 0), crate::core_social::INBOX_FRESHNESS);
        assert_eq!(inbox_delay(true, 1), Duration::from_secs(12));
        assert_eq!(inbox_delay(true, 2), Duration::from_secs(24));
        assert_eq!(inbox_delay(true, u8::MAX), Duration::from_secs(60));
        assert_eq!(inbox_delay(false, 0), Duration::from_secs(60));
    }

    #[test]
    fn startup_check_is_requestable_during_component_discovery_and_passive_recovery_rows() {
        let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        struct TestPlatform(std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(
                &self,
            ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError>
            {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(TestPlatform(window))).unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
        ctrl.implemented = vec!["check-game-updates".into()];
        let now = chrono::Utc::now().to_rfc3339();
        let data = json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture-store"},
            "credentialStore":{"provider":"portable"},"connectivity":{"state":"online"},
            "componentUpdates":{"running":true,"applying":false},
            "downloads":[{"status":"paused","recovered":true,"canResumeRecovered":true,"gameId":"fuzion","kind":"install"}],
            "games":[{"id":"fuzion","path":"/inert","title":"Fixture","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0","installState":"ready"}],
            "gameUpdates":{"other":{"checkedAt":now}}});
        ctrl.apply_snapshot(&ui, &data);
        ctrl.notifications.sync(&ctrl.snapshot);
        ctrl.notifications.next_updates = Some(Instant::now());
        ctrl.advance_notifications(&ui, &wire, true, true);
        let raw = requests.try_recv().expect("a passive recovery row must not suppress the startup check");
        let captured: Value = serde_json::from_slice(&raw[4..]).unwrap();
        assert_eq!(captured["method"], "check-game-updates");
        assert_eq!(captured["args"], json!([{"background":true}]));
        let id = captured["id"].as_str().unwrap().to_owned();
        wire.complete_request(&id);
        ctrl.response(&ui, &wire, &id, true, &json!({"cancelled":false}), None);
        // Read-only plan discovery is published as a snapshot value too.
        assert!(ctrl.game_updates_requestable(), "a finished discovery never leaves a stale reservation");
        assert!(!ctrl.pending.values().any(|method| method == "check-game-updates"));
    }
    #[test]
    fn component_apply_and_active_transfer_still_block_the_startup_check() {
        assert!(crate::core_game_updates::requestable(false, false, false, false, false, false, false, false, false, false, false, false, false, false).is_ok());
        assert!(crate::core_game_updates::requestable(false, false, false, false, false, false, false, false, false, false, false, true, false, false).is_err());
        assert!(crate::core_game_updates::requestable(false, false, false, false, true, false, false, false, false, false, false, false, false, false).is_err());
    }
    #[test]
    fn startup_updates_native_scheduler_dispatches_once_and_silently_reschedules_for_play() {
        let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        struct TestPlatform(std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(
                &self,
            ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError>
            {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(TestPlatform(window))).unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
        ctrl.implemented = vec!["check-game-updates".into()];
        let mut data = json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},
           "credentialStore":{"provider":"portable"},"connectivity":{"state":"offline"},"games":[{"id":"game","path":"/inert","title":"Fixture","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0","installState":"ready"}]});
        ctrl.apply_snapshot(&ui, &data);
        ctrl.notifications.sync(&ctrl.snapshot);
        ctrl.notifications.next_updates = Some(Instant::now());
        ctrl.advance_notifications(&ui, &wire, true, true);
        assert!(
            requests.try_recv().is_err(),
            "offline summary never sends a check"
        );
        data["connectivity"]["state"] = "online".into();
        ctrl.apply_snapshot(&ui, &data);
        ctrl.notifications.next_updates = Some(Instant::now());
        ctrl.advance_notifications(&ui, &wire, true, true);
        ctrl.advance_notifications(&ui, &wire, true, true);
        let raw = requests
            .try_recv()
            .expect("startup update check must reach Core");
        let captured: Value = serde_json::from_slice(&raw[4..]).unwrap();
        assert_eq!(captured["method"], "check-game-updates");
        assert_eq!(captured["args"], json!([{"background":true}]));
        assert!(
            requests.try_recv().is_err(),
            "only one request while the first is active"
        );
        let id = captured["id"].as_str().unwrap().to_owned();
        wire.complete_request(&id);
        ctrl.response(
            &ui,
            &wire,
            &id,
            true,
            &json!({"cancelled":true,"preempted":true}),
            None,
        );
        assert!(ctrl.toast.is_none());
        assert!(
            ctrl.notifications.next_updates.unwrap()
                <= Instant::now() + std::time::Duration::from_secs(10)
        );
        ctrl.pending.insert("play".into(), "launch-game".into());
        ctrl.notifications.next_updates = Some(Instant::now());
        ctrl.advance_notifications(&ui, &wire, true, true);
        assert!(
            requests.try_recv().is_err(),
            "pending Play wins even before the next Core snapshot"
        );
    }
}
