//! Bounded passive game checks. Home and Details can subscribe to the same
//! current check instead of interpreting a busy worker as a missing runtime.
use serde_json::{Value, json};
use std::{collections::VecDeque, thread::JoinHandle};

const QUEUE: usize = 8;
const SUBSCRIBERS: usize = 32;
struct Job {
    key: Value,
    ids: Vec<String>,
    work: Box<dyn FnOnce() -> Value + Send>,
}
struct Running {
    key: Value,
    ids: Vec<String>,
    worker: JoinHandle<Value>,
}
#[derive(Default)]
pub(crate) struct GameProbe {
    current: Option<Running>,
    next: VecDeque<Job>,
}
impl GameProbe {
    pub(crate) fn busy(&self) -> bool { self.current.is_some() || !self.next.is_empty() }

    /// Returns superseded request IDs. A superseded read is neither a failed
    /// game preparation nor an instruction to launch a different game.
    pub(crate) fn request(&mut self, id: &str, key: Value, work: impl FnOnce() -> Value + Send + 'static) -> Vec<String> {
        fn append(ids: &mut Vec<String>, id: &str) -> Vec<String> {
            ids.push(id.to_owned());
            if ids.len() > SUBSCRIBERS { vec![ids.remove(0)] } else { Vec::new() }
        }
        if let Some(current) = self.current.as_mut().filter(|current| current.key == key) {
            return append(&mut current.ids, id);
        }
        if let Some(waiting) = self.next.iter_mut().find(|waiting| waiting.key == key) {
            return append(&mut waiting.ids, id);
        }
        let stale = if self.next.len() == QUEUE { self.next.pop_front().unwrap().ids } else { Vec::new() };
        self.next.push_back(Job { key, ids: vec![id.to_owned()], work: Box::new(work) });
        self.start();
        stale
    }

    fn start(&mut self) {
        if self.current.is_none() {
            if let Some(Job { key, ids, work }) = self.next.pop_front() {
                self.current = Some(Running { key, ids, worker: std::thread::spawn(work) });
            }
        }
    }

    pub(crate) fn poll(&mut self) -> Option<(Vec<String>, Value)> {
        if !self.current.as_ref()?.worker.is_finished() { return None; }
        let Running { ids, worker, .. } = self.current.take().unwrap();
        let result = worker.join().unwrap_or_else(|_| json!({"checkFailed":true}));
        self.start();
        Some((ids, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn home_detail_and_another_game_wait_for_their_exact_results() {
        let mut probe = GameProbe::default();
        let (release, held) = std::sync::mpsc::channel();
        assert!(probe.request("home", json!(["one","r1"]), move || { held.recv().unwrap(); json!(true) }).is_empty());
        assert!(probe.request("detail", json!(["one","r1"]), || panic!("duplicate check")).is_empty());
        assert!(probe.request("next", json!(["two","r1"]), || json!({"ready":false,"reason":"fixture"})).is_empty());
        assert!(probe.request("new-runtime", json!(["one","r2"]), || json!(false)).is_empty());
        assert!(probe.poll().is_none());
        release.send(()).unwrap();
        let finish = |probe: &mut GameProbe| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                if let Some(value) = probe.poll() { return value; }
                assert!(std::time::Instant::now() < until);
                std::thread::yield_now();
            }
        };
        assert_eq!(finish(&mut probe), (vec!["home".to_string(), "detail".to_string()], json!(true)));
        assert_eq!(finish(&mut probe), (vec!["next".to_string()], json!({"ready":false,"reason":"fixture"})));
        assert_eq!(finish(&mut probe), (vec!["new-runtime".to_string()], json!(false)));
        assert!(!probe.busy());
    }
}
