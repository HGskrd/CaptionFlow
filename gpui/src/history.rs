use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) static HISTORY: LazyLock<Mutex<History>> =
    LazyLock::new(|| Mutex::new(History::load(directory())));

fn directory() -> Option<PathBuf> {
    let home =
        || env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let data = if cfg!(target_os = "macos") {
        home()?.join("Library/Application Support/CaptionFlow/GPUI")
    } else if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(home)?
            .join("CaptionFlow")
    } else {
        env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(home()?.join(".local/share")))?
            .join("captionflow")
    };
    Some(data.join("transcripts"))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Event {
    Begin {
        source: String,
        date: String,
    },
    Source {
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
    End,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Summary {
    pub id: String,
    pub source: String,
    pub date: String,
    pub preview: String,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Transcript {
    pub original: String,
    pub translations: BTreeMap<String, String>,
}

struct Caption {
    revision: i64,
    text: String,
    final_text: bool,
}

#[derive(Default)]
struct Utterance {
    original: Option<Caption>,
    translations: BTreeMap<String, Caption>,
}

struct Session {
    summary: Summary,
    indices: HashMap<String, usize>,
    utterances: Vec<Utterance>,
}
impl Session {
    fn update(&mut self, id: String, language: Option<String>, next: Caption) {
        if next.text.trim().is_empty() {
            return;
        }
        let index = *self.indices.entry(id).or_insert(self.utterances.len());
        if index == self.utterances.len() {
            self.utterances.push(Utterance::default());
        }
        let utterance = &mut self.utterances[index];
        if let Some(language) = language {
            if utterance.translations.get(&language).is_none_or(|old| {
                next.revision >= old.revision && (!old.final_text || next.final_text)
            }) {
                utterance.translations.insert(language, next);
            }
        } else if utterance.original.as_ref().is_none_or(|old| {
            next.revision > old.revision
                || (next.revision == old.revision && (!old.final_text || next.final_text))
        }) {
            utterance.original = Some(next);
        }
    }

    fn transcript(&self) -> Transcript {
        let mut transcript = Transcript::default();
        for utterance in &self.utterances {
            if let Some(original) = &utterance.original {
                append(&mut transcript.original, &original.text);
            }
            for (language, caption) in &utterance.translations {
                append(
                    transcript.translations.entry(language.clone()).or_default(),
                    &caption.text,
                );
            }
        }
        transcript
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
        if let Some(directory) = &history.directory {
            match fs::read_dir(directory) {
                Ok(files) => {
                    for file in files.flatten() {
                        let path = file.path();
                        if path.extension().is_some_and(|ext| ext == "jsonl") {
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
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => history.error = Some(format!("Could not open history. {error}")),
            }
        }
        history
    }

    pub fn receive(&mut self, event: Event) {
        let (id, language, caption) = match event {
            Event::Begin { source, date } => {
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
                    },
                    indices: HashMap::new(),
                    utterances: Vec::new(),
                });
                self.version += 1;
                return;
            }
            Event::End => {
                self.finish();
                return;
            }
            Event::Source {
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
            session.update(id, language, caption);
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
            return;
        }
        let transcript = Arc::new(session.transcript());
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
        }
        self.latest = Some((session.summary.id.clone(), transcript));
        self.entries.insert(0, session.summary);
    }

    fn save(&self, summary: &Summary, transcript: &Transcript) -> io::Result<()> {
        let path = self.path(summary)?;
        fs::create_dir_all(path.parent().expect("transcript directory"))?;
        let temporary = path.with_extension("tmp");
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

#[cfg(test)]
mod tests {
    use super::*;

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
                source: source.into(),
                date: "Today".into(),
            });
            history.receive(Event::Source {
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
}
