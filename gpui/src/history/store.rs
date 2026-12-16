//! One FIFO owns the journal, archive files and recovery. No file operation
//! takes the UI lock. Each read has a private reply channel, dropped on reselection.
use super::*;
use std::sync::mpsc::{self, Receiver, Sender};

type OpenResult = io::Result<Arc<Transcript>>;
enum Request {
    Event(Event, Option<String>),
    Open(Summary, Sender<OpenResult>),
    Delete(String),
}
enum Reply {
    Index(Vec<Summary>, Option<String>),
    Deleted(String, io::Result<()>),
    Done,
}

pub(crate) struct Store {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    pending: usize,
    // Copy must include the last accepted event even when disk is slow.
    memory: History,
    pub entries: Arc<Vec<Summary>>,
    pub error: Option<String>,
    pub version: u64,
    pub private: bool,
    recording: bool,
}

impl Store {
    pub fn new(dir: Option<PathBuf>) -> Self {
        let (tx, requests) = mpsc::channel();
        let (replies, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut h = History::load(dir);
            let publish = |h: &History| {
                replies
                    .send(Reply::Index(h.entries.clone(), h.error.clone()))
                    .is_ok()
            };
            if !publish(&h) {
                return;
            }
            for request in requests {
                let before = h.version;
                match request {
                    Request::Event(event, id) => {
                        h.receive(event);
                        if let (Some(s), Some(id)) = (&mut h.active, id) {
                            s.summary.id = id;
                        }
                    }
                    Request::Open(summary, reply) => {
                        let _ = reply.send(h.open(&summary));
                    }
                    Request::Delete(id) => {
                        let result = h.delete(&id).map(|_| ());
                        if replies.send(Reply::Deleted(id, result)).is_err() {
                            break;
                        }
                    }
                }
                if h.version != before && !publish(&h) {
                    break;
                }
                if replies.send(Reply::Done).is_err() {
                    break;
                }
            }
        });
        Self {
            tx,
            rx,
            pending: 0,
            memory: History::default(),
            entries: Arc::default(),
            error: None,
            version: 0,
            private: false,
            recording: false,
        }
    }
    fn send(&mut self, req: Request) {
        if self.tx.send(req).is_ok() {
            self.pending += 1;
        } else {
            self.failed();
        }
    }
    fn failed(&mut self) {
        self.error = Some("History unavailable. Copy your transcript before closing.".into());
        self.version += 1;
        self.pending = 0;
    }
    pub fn poll(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(Reply::Index(entries, error)) => {
                    self.entries = Arc::new(entries);
                    if error.is_some() {
                        self.error = error;
                    }
                    self.version += 1;
                }
                Ok(Reply::Deleted(id, result)) => {
                    if let Err(e) = result {
                        self.error = Some(format!("Could not delete transcript. {e}"));
                    } else if self
                        .memory
                        .latest
                        .as_ref()
                        .is_some_and(|(key, _)| key == &id)
                    {
                        self.memory.clear_current();
                    }
                    self.version += 1;
                }
                Ok(Reply::Done) => self.pending -= 1,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.pending > 0 {
                        self.failed()
                    }
                    break;
                }
            }
        }
        self.pending == 0
    }
    pub fn receive(&mut self, event: Event) {
        let begin = matches!(event, Event::Begin { .. });
        let end = matches!(event, Event::End | Event::Interrupted);
        if begin {
            if self.memory.active.is_some() {
                self.receive(Event::Interrupted);
            }
            self.recording = !std::mem::take(&mut self.private);
            self.memory.private = true;
        }
        let before = self.memory.version;
        self.memory.apply(event.clone());
        if self.memory.version != before {
            self.version += 1;
        }
        if self.recording {
            let id = if begin {
                self.memory.active.as_ref().map(|s| s.summary.id.clone())
            } else {
                None
            };
            self.send(Request::Event(event, id));
        }
        if end {
            self.recording = false;
        }
    }
    pub fn open(&mut self, summary: Summary) -> Receiver<OpenResult> {
        let (tx, rx) = mpsc::channel();
        self.send(Request::Open(summary, tx));
        rx
    }
    pub fn delete(&mut self, id: String) {
        self.send(Request::Delete(id));
    }
    pub fn current(&self) -> Option<Arc<Transcript>> {
        self.memory.current()
    }
    pub fn has_text(&self) -> bool {
        self.memory.has_text()
    }
    pub fn clear_current(&mut self) {
        self.memory.clear_current();
        self.version += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{LiveState, PresentationMode};
    fn flush(store: &mut Store) {
        let start = std::time::Instant::now();
        while !store.poll() {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fn replay(store: &mut Store) {
        let mut live = LiveState::new();
        let trace: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../../docs/fixtures/session.json")).unwrap();
        for (i, value) in trace.into_iter().enumerate() {
            if matches!(value["type"].as_str(), Some("ready" | "error")) {
                continue;
            }
            let event: Event = serde_json::from_value(value).unwrap();
            live.receive(&event);
            store.receive(event);
            if i == 4 {
                assert_eq!(live.original.plain_text(PresentationMode::Transcript), "A");
            }
            if i == 8 {
                assert!(live.translations["French"].stale_ids().contains("1"));
            }
        }
        assert_eq!(live.original.plain_text(PresentationMode::Transcript), "C…");
        assert!(live.translations["French"].stale_ids().is_empty());
        assert_eq!(
            live.translations["French"].plain_text(PresentationMode::Transcript),
            "Après"
        );
        let copy = store.current().unwrap();
        assert_eq!(copy.original, "C…");
        assert_eq!(copy.translations["French"], "Après");
        flush(store);
    }
    #[test]
    fn private_failed_and_persisted_sessions() {
        let dir = std::env::temp_dir().join(format!("captionflow-store-{}", std::process::id()));
        let mut store = Store::new(Some(dir.clone()));
        store.private = true;
        replay(&mut store);
        assert!(!dir.exists());
        fs::write(&dir, b"not a directory").unwrap();
        replay(&mut store);
        assert!(store.error.is_some());
        assert!(store.current().is_some());
        fs::remove_file(&dir).unwrap();
        let mut store = Store::new(Some(dir.clone()));
        replay(&mut store);
        let entry = store.entries[0].clone();
        assert!(entry.incomplete);
        drop(store.open(entry.clone()));
        let reply = store.open(entry.clone());
        store.delete(entry.id);
        flush(&mut store);
        assert_eq!(reply.recv().unwrap().unwrap().original, "C…");
        assert!(store.entries.is_empty() && store.current().is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
