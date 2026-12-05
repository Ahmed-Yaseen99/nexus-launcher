//! Open the folder of the exact launch captured by the reviewed game report.
use super::*;

#[derive(Default)]
pub(super) struct State {
    request: Option<(String, String, String)>,
    folder: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
}

impl Controller {
    pub(crate) fn diagnostic_folder_target(&self) -> Option<(&str, &str)> {
        let (report, operation, game) = self.diagnostic_folder_scope.as_ref()?;
        let dialog = self.dialog.as_ref().filter(|d| d.kind == "diagnostic-report" && d.target == *report)?;
        if self.pending.contains_key(&dialog.target) || !self.implemented("reveal-diagnostic-log") {
            return None;
        }
        let op = self.snapshot.child("gameOperation")?;
        (op.text("id") == Some(operation) && op.text("gameId") == Some(game) && op.text("diagnosticsPath").is_some())
            .then_some((report, operation))
    }

    pub(crate) fn diagnostic_folder_available(&self) -> bool {
        self.companion_note.is_empty() && self.diagnostic_folder_target().is_some()
            && self.dialog.as_ref().is_some_and(|d| !d.busy)
            && self.retained_log.request.is_none() && self.retained_log.folder.is_none()
    }

    pub(super) fn request_diagnostic_folder(&mut self, ui: &App, wire: &Wire) {
        if !self.diagnostic_folder_available() { return; }
        let (report, op) = self.diagnostic_folder_target().map(|(report, op)| (report.to_owned(), op.to_owned())).unwrap();
        match self.send(ui, wire, "reveal-diagnostic-log", vec![json!(op)], "retained-log") {
            Ok(id) => self.retained_log.request = Some((id, report, op)),
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    pub(super) fn retained_response(&mut self, ui: &App, id: &str, ok: bool, result: &Value) {
        if !self.retained_log.request.as_ref().is_some_and(|(request, _, _)| request == id) { return; }
        let (_, report, op) = self.retained_log.request.take().unwrap();
        if self.diagnostic_folder_target() != Some((report.as_str(), op.as_str())) { self.paint(ui); return; }
        if !ok || result["id"] != op {
            self.toast(ui, "error", &self.lang.text("This retained diagnostic log is unavailable."));
            self.paint(ui);
            return;
        }
        let values = (|| Some((result["folder"].as_str()?.to_owned(), (result["device"].as_str()?.parse::<u64>().ok()?, result["inode"].as_str()?.parse::<u64>().ok()?))))();
        match values {
            Some((path, identity)) => match crate::platform::game_folder::request(path, Some(identity)) {
                Ok(reply) => self.retained_log.folder = Some(reply),
                Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
            },
            None => self.toast(ui, "error", &self.lang.text("The diagnostic folder identity is unavailable.")),
        }
        self.paint(ui);
    }

    pub(super) fn poll_retained_folder(&mut self, ui: &App) {
        let Some(reply) = self.retained_log.folder.as_ref() else { return; };
        let outcome = match reply.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("The folder opener stopped.".into()),
            Ok(result) => result,
        };
        self.retained_log.folder = None;
        if let Err(reason) = outcome { self.toast(ui, "error", &self.lang.text(&reason)); }
        self.paint(ui);
    }
}
