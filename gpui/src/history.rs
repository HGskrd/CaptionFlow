#[path = "history_edit.rs"]
mod edit;
#[path = "history_export.rs"]
mod export;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) static HISTORY: LazyLock<Mutex<History>> =
    LazyLock::new(|| Mutex::new(History::load(directory())));

fn directory() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(crate::paths::data_directory()?.join("transcripts"))
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Event {
    Begin {
        #[serde(default)]
        targets: Vec<String>,
        #[serde(default)]
        language: String,
        source: String,
        date: String,
    },
    Speaker {
        caption_id: String,
        speaker_id: Option<String>,
    },
    Source {
        #[serde(default)]
        audio_range: Option<[f64; 2]>,
        caption_id: String,
        revision: i64,
        text: String,
        #[serde(rename = "final", default)]
        final_text: bool,
    },
    Translation {
        caption_id: String,
        language: String,
        revision: i64,
        text: String,
        #[serde(rename = "final", default)]
        final_text: bool,
    },
    Interrupted,
    End,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
pub(crate) struct Summary {
    pub id: String,
    pub source: String,
    pub date: String,
    pub preview: String,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    language: String,
    #[serde(default)]
    expires: Option<u64>,
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    interrupted: Option<bool>,
}

#[derive(Clone, PartialEq, Default, Deserialize, Serialize)]
pub(crate) struct Transcript {
    pub original: String,
    #[serde(default)]
    pub session: Option<Summary>,
    #[serde(default)]
    segments: Vec<Utterance>,
    pub translations: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Caption {
    revision: i64,
    text: String,
    final_text: bool,
}

#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
struct Utterance {
    id: String,
    audio_range: Option<[f64; 2]>,
    speaker: Option<String>,
    original: Option<Caption>,
    translations: BTreeMap<String, Caption>,
}

struct Session {
    summary: Summary,
    indices: HashMap<String, usize>,
    journal: Option<File>,
    private: bool,
    speakers: HashMap<String, String>,
    utterances: Vec<Utterance>,
}
impl Session {
    fn checkpoint(&mut self, dir: Option<&Path>, event: &Event) -> io::Result<()> {
        if self.journal.is_none() {
            let dir = dir.ok_or_else(|| io::Error::other("No data directory"))?;
            fs::create_dir_all(dir)?;
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(dir.join(format!("{}.journal", self.summary.id)))?;
            file.try_lock()?;
            serde_json::to_writer(&mut file, &self.summary)?;
            file.write_all(b"\n")?;
            self.journal = Some(file);
        }
        let file = self.journal.as_mut().unwrap();
        let mut bytes = serde_json::to_vec(event)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        file.sync_data()
    }

    fn update(&mut self, id: String, language: Option<String>, next: Caption) {
        if next.text.trim().is_empty() {
            return;
        }
        let index = *self
            .indices
            .entry(id.clone())
            .or_insert(self.utterances.len());
        if index == self.utterances.len() {
            self.utterances.push(Utterance {
                speaker: self.speakers.remove(&id),
                id,
                ..Default::default()
            });
        }
        let utterance = &mut self.utterances[index];
        if let Some(language) = language {
            if utterance
                .original
                .as_ref()
                .is_some_and(|c| c.final_text && c.revision != next.revision)
            {
                return;
            }
            if utterance.translations.get(&language).is_none_or(|old| {
                next.revision >= old.revision && (!old.final_text || next.final_text)
            }) {
                utterance.translations.insert(language, next);
            }
        } else if utterance.original.as_ref().is_none_or(|old| {
            next.revision > old.revision
                || (next.revision == old.revision && (!old.final_text || next.final_text))
        }) {
            if next.final_text {
                utterance
                    .translations
                    .retain(|_, t| t.revision == next.revision);
            }
            utterance.original = Some(next);
        }
    }

    fn transcript(&self) -> Transcript {
        let mut transcript = Transcript {
            session: Some(self.summary.clone()),
            segments: self.utterances.clone(),
            ..Default::default()
        };
        transcript.rebuild();
        transcript
    }
}
impl Transcript {
    fn rebuild(&mut self) {
        self.original.clear();
        self.translations.clear();
        for utterance in &self.segments {
            if let Some(original) = &utterance.original {
                append(&mut self.original, &original.text);
            }
            for (language, caption) in &utterance.translations {
                append(
                    self.translations.entry(language.clone()).or_default(),
                    &caption.text,
                );
            }
        }
    }
}

fn append(transcript: &mut String, text: &str) {
    if !transcript.is_empty() {
        let ends_sentence = transcript
            .trim_end_matches(['"', '\'', '”', '’', '»', ')', ']'])
            .ends_with(['.', '!', '?', '。', '！', '？', '؟']);
        transcript.push(if ends_sentence { '\n' } else { ' ' });
    }
    transcript.push_str(text.trim());
}

#[derive(Default)]
pub(crate) struct History {
    directory: Option<PathBuf>,
    active: Option<Session>,
    latest: Option<(String, Arc<Transcript>)>,
    unsaved: HashMap<String, Arc<Transcript>>,
    pub private: bool,
    pub retention_days: u64,
    pub entries: Vec<Summary>,
    pub error: Option<String>,
    pub version: u64,
}

impl History {
    fn load(directory: Option<PathBuf>) -> Self {
        let mut history = Self {
            directory,
            ..Self::default()
        };
        if let Some(directory) = history.directory.clone() {
            match fs::read_dir(directory) {
                Ok(files) => {
                    for file in files.flatten() {
                        let path = file.path();
                        if path.extension().is_some_and(|ext| ext == "journal") {
                            if let Err(e) = history.recover(&path) {
                                history.error = Some(format!("Could not recover session. {e}"));
                            }
                        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                            let summary = read_summary(&path);
                            match summary {
                                Ok(summary) => history.entries.push(summary),
                                Err(_) => {
                                    history.error =
                                        Some("Some saved transcripts could not be read.".into())
                                }
                            }
                        }
                    }
                    history.entries.sort_unstable_by(|a, b| b.id.cmp(&a.id));
                    history.entries.dedup_by(|a, b| a.id == b.id);
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let expired = history
                        .entries
                        .iter()
                        .filter(|s| s.expires.is_some_and(|time| time <= now))
                        .map(|s| s.id.clone())
                        .collect::<Vec<_>>();
                    for id in expired {
                        if let Err(e) = history.delete(&id) {
                            history.error =
                                Some(format!("Could not remove expired transcript. {e}"));
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => history.error = Some(format!("Could not open history. {error}")),
            }
        }
        history
    }

    pub fn receive(&mut self, event: Event) {
        // Translation "final" ends a decoder run, including runs on speech drafts.
        // Only persist it once the corresponding source revision is committed.
        let checkpoint = match &event {
            Event::Translation {
                caption_id,
                revision,
                final_text: true,
                ..
            } => self.active.as_ref().is_some_and(|s| {
                s.indices
                    .get(caption_id)
                    .and_then(|i| s.utterances[*i].original.as_ref())
                    .is_some_and(|c| c.final_text && c.revision == *revision)
            }),
            Event::Source {
                final_text: true, ..
            }
            | Event::Speaker { .. } => true,
            _ => false,
        };
        if checkpoint
            && let Some(session) = self.active.as_mut().filter(|s| !s.private)
            && let Err(e) = session.checkpoint(self.directory.as_deref(), &event)
        {
            self.error = Some(format!(
                "Recovery unavailable. Copy your transcript before closing. {e}"
            ));
            self.version += 1;
        }
        self.apply(event);
    }

    fn recover(&mut self, path: &Path) -> io::Result<()> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        let mut reader = BufReader::new(&file);
        let mut header = Vec::new();
        reader.read_until(b'\n', &mut header)?;
        let mut summary: Summary = serde_json::from_slice(&header)?;
        if path.file_stem().and_then(|s| s.to_str()) != Some(summary.id.as_str()) {
            return Err(io::Error::other("Unexpected recovery identifier"));
        }
        let saved = path.with_extension("jsonl");
        if saved.exists() {
            drop(file);
            return fs::remove_file(path);
        }
        summary.interrupted = Some(true);
        summary.incomplete = true;
        summary.source = format!("Recovered · {}", summary.source);
        let lines = reader.lines();
        self.active = Some(Session {
            summary,
            indices: HashMap::new(),
            utterances: vec![],
            private: false,
            journal: None,
            speakers: HashMap::new(),
        });
        for line in lines {
            match line
                .ok()
                .and_then(|l| serde_json::from_str::<Event>(&l).ok())
            {
                Some(
                    e @ (Event::Source { .. } | Event::Translation { .. } | Event::Speaker { .. }),
                ) => self.apply(e),
                _ => {
                    self.error =
                        Some("An interrupted transcript was recovered with missing data.".into());
                    break;
                }
            }
        }
        self.active.as_mut().unwrap().journal = Some(file);
        self.finish();
        self.latest = None;
        Ok(())
    }

    fn apply(&mut self, event: Event) {
        let range = if let Event::Source { audio_range, .. } = &event {
            *audio_range
        } else {
            None
        };
        let (id, language, caption) = match event {
            Event::Speaker {
                caption_id,
                speaker_id,
            } => {
                if let Some(s) = &mut self.active {
                    if let Some(&i) = s.indices.get(&caption_id) {
                        s.utterances[i].speaker = speaker_id;
                    } else if let Some(id) = speaker_id {
                        s.speakers.insert(caption_id, id);
                    }
                }
                return;
            }
            Event::Begin {
                source,
                date,
                targets,
                language,
            } => {
                self.finish();
                self.latest = None;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                let id = format!("{:020}-{}", now.as_nanos(), std::process::id());
                self.active = Some(Session {
                    summary: Summary {
                        id,
                        source,
                        date,
                        preview: String::new(),
                        targets,
                        language,
                        incomplete: false,
                        interrupted: Some(false),
                        expires: (self.retention_days > 0)
                            .then(|| now.as_secs() + self.retention_days * 86400),
                    },
                    journal: None,
                    private: std::mem::take(&mut self.private),
                    speakers: HashMap::new(),
                    indices: HashMap::new(),
                    utterances: Vec::new(),
                });
                self.version += 1;
                return;
            }
            Event::Interrupted => {
                if let Some(s) = &mut self.active {
                    s.summary.interrupted = Some(true);
                    s.summary.incomplete = true;
                }
                self.finish();
                return;
            }
            Event::End => {
                self.finish();
                return;
            }
            Event::Source {
                audio_range: _,
                caption_id,
                revision,
                text,
                final_text,
            } => (
                caption_id,
                None,
                Caption {
                    revision,
                    text,
                    final_text,
                },
            ),
            Event::Translation {
                caption_id,
                language,
                revision,
                text,
                final_text,
            } => (
                caption_id,
                Some(language),
                Caption {
                    revision,
                    text,
                    final_text,
                },
            ),
        };
        if let Some(session) = &mut self.active {
            let empty = session.utterances.is_empty();
            session.update(id.clone(), language, caption);
            if let Some(range) = range
                && let Some(&i) = session.indices.get(&id)
            {
                session.utterances[i].audio_range = Some(range);
            }
            if empty && !session.utterances.is_empty() {
                self.version += 1;
            }
        }
    }

    pub fn finish(&mut self) {
        let Some(mut session) = self.active.take() else {
            return;
        };
        self.version += 1;
        if session.utterances.is_empty() {
            drop(session.journal.take());
            if let Ok(path) = self.path(&session.summary) {
                let _ = fs::remove_file(path.with_extension("journal"));
            }
            return;
        }
        session.summary.incomplete |= missing(&session.utterances, &session.summary.targets);
        let transcript = Arc::new(session.transcript());
        if session.private {
            self.latest = Some((session.summary.id, transcript));
            return;
        }
        let first_lane = if transcript.original.is_empty() {
            transcript
                .translations
                .values()
                .next()
                .map_or("", String::as_str)
        } else {
            &transcript.original
        };
        session.summary.preview = first_lane
            .split_whitespace()
            .take(12)
            .collect::<Vec<_>>()
            .join(" ");
        if let Err(error) = self.save(&session.summary, &transcript) {
            self.error = Some(format!("Could not save transcript. {error}"));
            self.unsaved
                .insert(session.summary.id.clone(), transcript.clone());
        } else {
            drop(session.journal.take());
            if let Ok(path) = self.path(&session.summary) {
                let _ = fs::remove_file(path.with_extension("journal"));
            }
        }
        self.latest = Some((session.summary.id.clone(), transcript));
        self.entries.insert(0, session.summary);
    }

    fn save(&self, summary: &Summary, transcript: &Transcript) -> io::Result<()> {
        let path = self.path(summary)?;
        fs::create_dir_all(path.parent().expect("transcript directory"))?;
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let result = (|| {
            serde_json::to_writer(&mut file, summary)?;
            file.write_all(b"\n")?;
            serde_json::to_writer(&mut file, transcript)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    fn path(&self, summary: &Summary) -> io::Result<PathBuf> {
        let directory = self.directory.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "The application data directory is unavailable.",
            )
        })?;
        Ok(directory.join(format!("{}.jsonl", summary.id)))
    }

    pub fn open(&self, summary: &Summary) -> io::Result<Arc<Transcript>> {
        if let Some(transcript) = self.unsaved.get(&summary.id) {
            return Ok(transcript.clone());
        }
        let mut reader = BufReader::new(File::open(self.path(summary)?)?);
        reader.read_until(b'\n', &mut Vec::new())?;
        Ok(Arc::new(serde_json::from_reader(reader)?))
    }

    pub fn delete(&mut self, id: &str) -> io::Result<Option<Summary>> {
        let index = self
            .entries
            .iter()
            .position(|summary| summary.id == id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "This transcript is no longer in History.",
                )
            })?;
        if !self.unsaved.contains_key(id) {
            match fs::remove_file(self.path(&self.entries[index])?) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if let Ok(path) = self.path(&self.entries[index]) {
            let journal = path.with_extension("journal");
            if journal.exists() {
                fs::remove_file(journal)?;
            }
        }
        self.unsaved.remove(id);
        self.entries.remove(index);
        if self
            .latest
            .as_ref()
            .is_some_and(|(latest_id, _)| latest_id == id)
        {
            self.latest = None;
        }
        self.version += 1;
        Ok(self
            .entries
            .get(index)
            .or_else(|| self.entries.last())
            .cloned())
    }

    pub fn rename(&mut self, id: &str, name: &str) -> io::Result<Summary> {
        let index = self
            .entries
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| io::Error::other("Session no longer available"))?;
        let mut summary = self.entries[index].clone();
        let mut transcript = (*self.open(&summary)?).clone();
        summary.source = name.to_owned();
        transcript.session = Some(summary.clone());
        self.save(&summary, &transcript)?;
        self.unsaved.remove(id);
        if let Ok(path) = self.path(&summary) {
            let _ = fs::remove_file(path.with_extension("journal"));
        }
        if let Some((latest, t)) = &mut self.latest
            && latest == id
        {
            *t = Arc::new(transcript);
        }
        self.entries[index] = summary.clone();
        self.version += 1;
        Ok(summary)
    }

    pub fn matches(&self, s: &Summary, q: &str) -> bool {
        q.is_empty()
            || [&s.source, &s.date, &s.preview]
                .iter()
                .any(|v| v.to_lowercase().contains(q))
            || self.open(s).is_ok_and(|t| {
                t.original.to_lowercase().contains(q)
                    || t.translations
                        .values()
                        .any(|v| v.to_lowercase().contains(q))
            })
    }

    pub fn current(&self) -> Option<Arc<Transcript>> {
        self.active
            .as_ref()
            .map(|session| Arc::new(session.transcript()))
            .or_else(|| {
                self.latest
                    .as_ref()
                    .map(|(_, transcript)| transcript.clone())
            })
    }

    pub fn has_text(&self) -> bool {
        self.latest.is_some()
            || self
                .active
                .as_ref()
                .is_some_and(|session| !session.utterances.is_empty())
    }

    pub fn clear_current(&mut self) {
        self.latest = None;
        self.version += 1;
    }
}

fn read_summary(path: &Path) -> io::Result<Summary> {
    let mut line = Vec::new();
    BufReader::new(File::open(path)?).read_until(b'\n', &mut line)?;
    let summary: Summary = serde_json::from_slice(&line)?;
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(&summary.id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected transcript identifier.",
        ));
    }
    Ok(summary)
}

fn missing(cues: &[Utterance], targets: &[String]) -> bool {
    cues.iter().any(|u| {
        u.original.as_ref().is_none_or(|c| {
            !c.final_text
                || targets.iter().any(|lang| {
                    u.translations
                        .get(lang)
                        .is_none_or(|t| !t.final_text || t.revision != c.revision)
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::env;

    fn event(history: &mut History, json: serde_json::Value) {
        history.receive(serde_json::from_value(json).unwrap());
    }

    #[test]
    fn deletes_only_the_selected_transcript_and_clears_its_cached_copy() {
        let directory =
            env::temp_dir().join(format!("captionflow-delete-test-{}", std::process::id()));
        let mut history = History::load(Some(directory.clone()));
        for source in ["Keep", "Delete"] {
            history.receive(Event::Begin {
                targets: vec![],
                language: String::new(),
                source: source.into(),
                date: "Today".into(),
            });
            history.receive(Event::Source {
                audio_range: None,
                caption_id: "1".into(),
                revision: 1,
                text: format!("{source} this transcript."),
                final_text: true,
            });
            history.receive(Event::End);
        }
        let selected = history.entries[0].clone();
        assert_eq!(
            history.current().unwrap().original,
            "Delete this transcript."
        );
        assert_eq!(
            history.delete(&selected.id).unwrap().unwrap().source,
            "Keep"
        );
        assert!(history.current().is_none());
        assert!(!history.path(&selected).unwrap().exists());

        let reopened = History::load(Some(directory.clone()));
        let [remaining] = reopened.entries.as_slice() else {
            panic!("expected one remaining transcript");
        };
        assert_eq!(
            reopened.open(remaining).unwrap().original,
            "Keep this transcript."
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn archives_revisions_and_late_translations_beyond_live_scrollback() {
        use serde_json::json;

        let directory = env::temp_dir().join(format!(
            "captionflow-history-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut history = History::load(Some(directory.clone()));
        event(
            &mut history,
            json!({"type": "source", "caption_id": "preview", "revision": 1, "text": "Sample"}),
        );
        event(
            &mut history,
            json!({"type": "begin", "source": "test.wav", "date": "Today"}),
        );
        event(
            &mut history,
            json!({"type": "source", "caption_id": "1", "revision": 1, "text": "Early draft."}),
        );
        event(
            &mut history,
            json!({"type": "source", "caption_id": "1", "revision": 2, "text": "Corrected caption.", "final": true}),
        );
        event(
            &mut history,
            json!({"type": "source", "caption_id": "1", "revision": 1, "text": "Stale."}),
        );
        for i in 2..=240 {
            event(
                &mut history,
                json!({"type": "source", "caption_id": i.to_string(), "revision": i + 1, "text": format!("Caption {i}.")}),
            );
        }
        event(
            &mut history,
            json!({"type": "translation", "caption_id": "240", "revision": 241, "text": "Dernier.", "language": "French", "final": true}),
        );
        event(
            &mut history,
            json!({"type": "translation", "caption_id": "1", "revision": 2, "text": "Premier.", "language": "French", "final": true}),
        );
        event(
            &mut history,
            json!({"type": "translation", "caption_id": "1", "revision": 4, "text": "Pre", "language": "French"}),
        );
        assert!(
            history
                .current()
                .unwrap()
                .original
                .starts_with("Corrected caption.\n")
        );
        event(&mut history, json!({"type": "end"}));
        event(
            &mut history,
            json!({"type": "begin", "source": "Silence", "date": "Today"}),
        );
        event(
            &mut history,
            json!({"type": "source", "caption_id": "1", "revision": 1, "text": "   "}),
        );
        event(&mut history, json!({"type": "end"}));

        let reopened = History::load(Some(directory.clone()));
        let [summary] = reopened.entries.as_slice() else {
            panic!("expected one saved transcript")
        };
        assert_eq!(summary.source, "test.wav");
        let transcript = reopened.open(summary).unwrap();
        assert!(transcript.original.starts_with("Corrected caption.\n"));
        assert!(transcript.original.ends_with("Caption 240."));
        assert_eq!(transcript.original.lines().count(), 240);
        assert_eq!(transcript.translations["French"], "Premier.\nDernier.");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replay_recovers_final_revisions_timing_speakers_and_translations_once() {
        let dir = std::env::temp_dir().join(format!(
            "captionflow-replay-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut h = History::load(Some(dir.clone()));
        for line in [
            r#"{"type":"begin","source":"Conference","date":"Today"}"#,
            r#"{"type":"speaker","caption_id":"a","speaker_id":"2"}"#,
            r#"{"type":"source","caption_id":"a","revision":1,"text":"draft"}"#,
            r#"{"type":"translation","caption_id":"a","revision":1,"language":"fr","text":"old","final":true}"#,
            r#"{"type":"source","caption_id":"a","revision":2,"text":"Hello","final":true,"audio_range":[1.125,3.75]}"#,
            r#"{"type":"translation","caption_id":"a","revision":2,"language":"fr","text":"Salut","final":true}"#,
            r#"{"type":"source","caption_id":"b","revision":3,"text":"unfinished"}"#,
        ] {
            h.receive(serde_json::from_str(line).unwrap());
        }
        assert!(History::load(Some(dir.clone())).entries.is_empty());
        drop(h);
        let journal = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert!(!fs::read_to_string(&journal).unwrap().contains("old"));
        OpenOptions::new()
            .append(true)
            .open(journal)
            .unwrap()
            .write_all(b"{")
            .unwrap();
        let recovered = History::load(Some(dir.clone()));
        assert!(recovered.error.is_some());
        assert_eq!(recovered.entries.len(), 1);
        let summary = &recovered.entries[0];
        assert!(summary.source.contains("Recovered"));
        assert!(recovered.matches(summary, "salut"));
        let t = recovered.open(summary).unwrap();
        assert_eq!(t.original, "Hello");
        assert_eq!(
            t.export("srt").unwrap(),
            "1\n00:00:01,125 --> 00:00:03,750\nSpeaker 2: Hello\nSalut\n\n"
        );
        assert!(
            t.export("vtt")
                .unwrap()
                .starts_with("WEBVTT\n\n1\n00:00:01.125")
        );
        assert!(t.export("md").unwrap().contains("**fr** Salut"));
        let mut history = History::load(Some(dir.clone()));
        assert_eq!(history.entries.len(), 1);
        let renamed = history.rename(&summary.id, "Opening remarks").unwrap();
        assert_eq!(history.open(&renamed).unwrap().original, "Hello");
        let mut expired = renamed.clone();
        expired.expires = Some(1);
        history.save(&expired, &t).unwrap();
        assert!(History::load(Some(dir.clone())).entries.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn private_session_never_creates_a_directory_and_legacy_files_need_no_timing() {
        let dir = std::env::temp_dir().join(format!("captionflow-private-{}", std::process::id()));
        let mut h = History::load(Some(dir.clone()));
        h.private = true;
        event(
            &mut h,
            json!({"type":"begin","source":"Private","date":"Today"}),
        );
        h.private = false;
        event(
            &mut h,
            json!({"type":"source","caption_id":"0","revision":1,"text":"test","final":true}),
        );
        h.finish();
        assert!(!dir.exists() && h.entries.is_empty());
        assert_eq!(h.current().unwrap().original, "test");
        let legacy: Transcript =
            serde_json::from_str(r#"{"original":"test","translations":{}}"#).unwrap();
        assert!(legacy.export("srt").is_err());
        assert_eq!(legacy.export("txt").unwrap(), "test");
    }

    #[test]
    fn killed_writer_recovers_ninety_minutes_of_simulated_captions() {
        const KEY: &str = "CAPTIONFLOW_CRASH_TEST_DIR";
        if let Some(dir) = std::env::var_os(KEY) {
            let mut h = History::load(Some(dir.into()));
            event(
                &mut h,
                json!({"type":"begin","source":"Replay","date":"Today"}),
            );
            for i in 0..900 {
                event(
                    &mut h,
                    json!({"type":"source","caption_id":i.to_string(),"revision":i,"text":format!("Line {i}."),"audio_range":[i*6,i*6+6],"final":true}),
                );
            }
            println!("checkpoint-ready");
            std::io::stdout().flush().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(30));
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "captionflow-crash-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "history::tests::killed_writer_recovers_ninety_minutes_of_simulated_captions",
                "--nocapture",
            ])
            .env(KEY, &dir)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let ready = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .any(|s| s.contains("checkpoint-ready"));
        let _ = child.kill();
        child.wait().unwrap();
        assert!(ready);
        let recovered = History::load(Some(dir.clone()));
        let t = recovered.open(&recovered.entries[0]).unwrap();
        assert_eq!(t.segments.len(), 900);
        assert!(t.export("srt").unwrap().contains("01:30:00,000"));
        fs::remove_dir_all(dir).unwrap();
    }
}
