//! Completion events are ephemeral: they are never reconstructed by the UI
//! from restored Downloads history or persisted across launcher restarts.
use crate::i18n::Lang;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};

pub(crate) const EVENT: &str = "download-completed";
const MAX_REMEMBERED: usize = 256;

pub(crate) fn event(seq: u64, data: Value) -> Value {
    json!({"v":crate::wire::VERSION,"kind":"event","seq":seq,"target":"main","name":EVENT,"data":data})
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && !id.starts_with('-')
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    })
}

pub(crate) struct Owned {
    root: String,
    initial: HashSet<String>,
}

impl Owned {
    pub(crate) fn capture(root: &str, rows: &[Value]) -> Self {
        let mut owned = Self {
            root: root.into(),
            initial: HashSet::new(),
        };
        owned.initial = rows
            .iter()
            .filter_map(|row| owned.completed_id(row).map(str::to_owned))
            .collect();
        owned
    }

    fn completed_id<'a>(&self, row: &'a Value) -> Option<&'a str> {
        if row["status"] != "completed" {
            return None;
        }
        let task = id(&row["id"])?;
        if task == self.root {
            return Some(task);
        }
        // A native bundle can finish its base and selected add-ons within the
        // same owned worker. Do not pick up a separately queued child by game ID.
        let addon = row["productId"]
            .as_str()
            .filter(|s| crate::core_entitlements::product_id(s))?;
        (row["kind"] == "content"
            && row["gameId"] == self.root
            && task
                .strip_prefix(&self.root)
                .and_then(|rest| rest.strip_prefix('-'))
                == Some(addon))
        .then_some(task)
    }

    pub(crate) fn finish(self, rows: &[Value], terminal: &Value) -> Vec<Value> {
        rows.iter()
            .filter_map(|row| {
                let task = self.completed_id(row)?;
                if self.initial.contains(task)
                    || (terminal["id"] == task && terminal["status"] != "completed")
                {
                    return None;
                }
                let kind = row["kind"]
                    .as_str()
                    .filter(|kind| matches!(*kind, "install" | "update" | "content"))?;
                let title = title(&row["title"])?;
                Some(json!({"id":task,"kind":kind,"title":title}))
            })
            .collect()
    }
}

fn title(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| {
        !text.trim().is_empty() && text.len() <= 1024 && !text.chars().any(char::is_control)
    })
}

#[derive(Default)]
pub(crate) struct Desktop {
    seen: VecDeque<String>,
}
impl Desktop {
    pub(crate) fn format(&mut self, event: &Value, lang: &Lang) -> Option<(String, String)> {
        let task = id(&event["id"])?;
        let heading = match event["kind"].as_str()? {
            "install" => "Download complete",
            "update" => "Game update complete",
            "content" => "Content download complete",
            _ => return None,
        };
        let game = title(&event["title"])?;
        if self.seen.iter().any(|known| known == task) {
            return None;
        }
        if self.seen.len() == MAX_REMEMBERED {
            self.seen.pop_front();
        }
        self.seen.push_back(task.to_owned());
        Some((
            lang.text(heading),
            if event["kind"]=="content" {format!("{game}. {}",lang.text_cs("Restart the game if it is running.","Pokud hra běží, restartuj ji."))}
            else {lang.text(&format!("{game} has finished downloading."))},
        ))
    }
}

#[cfg(test)]
#[path = "download_notices_tests.rs"]
mod tests;
