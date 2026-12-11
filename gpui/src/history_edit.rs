use super::*;
use serde_json::{Value, json};

impl Transcript {
    pub fn cues(&self) -> impl Iterator<Item = (usize, &str)> {
        self.segments
            .iter()
            .enumerate()
            .filter_map(|(i, u)| Some((i, u.original.as_ref()?.text.as_str())))
    }

    pub fn translated(
        &self,
        language: &str,
        backend: &str,
        job: std::sync::Weak<()>,
    ) -> io::Result<Self> {
        let segments: Vec<_> = self
            .cues()
            .map(|(i, text)| json!({"index":i,"text":text}))
            .collect();
        let request = json!({"type":"translate_session","root":crate::local_job::root()?, "backend":backend,
            "source":self.session.as_ref().map(|s|&s.language),"language":language,"segments":segments});
        let events =
            crate::local_job::run(request, &[], 120 + segments.len() as u64 * 60, Some(job))?.0;
        self.apply_translations(language, &events)
    }

    fn apply_translations(&self, language: &str, events: &[Value]) -> io::Result<Self> {
        let mut next = self.clone();
        let mut results = events.iter().filter(|v| v["type"] == "translated");
        for (i, _) in self.cues() {
            let event = results
                .next()
                .filter(|v| v["index"] == i)
                .ok_or_else(|| io::Error::other("Missing or out-of-order translation"))?;
            let text = event["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::other("Empty translation"))?;
            let cue = &mut next.segments[i];
            let revision = cue.original.as_ref().unwrap().revision;
            cue.translations.insert(
                language.to_owned(),
                Caption {
                    revision,
                    text: text.to_owned(),
                    final_text: true,
                },
            );
        }
        if results.next().is_some() {
            return Err(io::Error::other("Unexpected translation"));
        }
        if let Some(s) = &mut next.session
            && !s.targets.iter().any(|t| t == language)
        {
            s.targets.push(language.to_owned());
        }
        Ok(next)
    }
}

impl History {
    pub fn correct(
        &mut self,
        id: &str,
        old: &Transcript,
        i: usize,
        text: &str,
    ) -> io::Result<Summary> {
        let mut next = old.clone();
        let cue = next
            .segments
            .get_mut(i)
            .ok_or_else(|| io::Error::other("Unknown cue"))?;
        let source = cue
            .original
            .as_mut()
            .ok_or_else(|| io::Error::other("Missing source"))?;
        let text = text.trim();
        if text.is_empty() {
            return Err(io::Error::other("Enter a nonempty correction"));
        }
        if text != source.text {
            source.revision = source
                .revision
                .checked_add(1)
                .ok_or_else(|| io::Error::other("Invalid revision"))?;
            source.text = text.to_owned();
            cue.translations.clear();
        }
        source.final_text = true;
        self.replace(id, old, next)
    }

    pub fn replace(
        &mut self,
        id: &str,
        old: &Transcript,
        mut next: Transcript,
    ) -> io::Result<Summary> {
        let index = self
            .entries
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| io::Error::other("Session no longer available"))?;
        let mut summary = self.entries[index].clone();
        if self.open(&summary)?.as_ref() != old {
            return Err(io::Error::other(
                "Session changed. Reopen it and try again.",
            ));
        }
        if let Some(s) = &next.session {
            summary.targets.clone_from(&s.targets);
        }
        next.rebuild();
        summary.preview = next
            .original
            .split_whitespace()
            .take(12)
            .collect::<Vec<_>>()
            .join(" ");
        summary.incomplete = summary.interrupted.unwrap_or(summary.incomplete)
            || missing(&next.segments, &summary.targets);
        next.session = Some(summary.clone());
        self.save(&summary, &next)?;
        self.unsaved.remove(id);
        if let Ok(path) = self.path(&summary) {
            let _ = fs::remove_file(path.with_extension("journal"));
        }
        if let Some((latest, t)) = &mut self.latest
            && latest == id
        {
            *t = Arc::new(next);
        }
        self.entries[index] = summary.clone();
        self.version += 1;
        Ok(summary)
    }
}

#[test]
fn edits_are_atomic_and_translations_follow_revisions() {
    let dir = std::env::temp_dir().join(format!("captionflow-edit-{}", std::process::id()));
    let mut h = History::load(Some(dir.clone()));
    h.receive(Event::Begin {
        targets: vec!["English".into()],
        language: "fr".into(),
        source: "test".into(),
        date: "today".into(),
    });
    h.receive(Event::Source {
        audio_range: Some([0., 1.]),
        caption_id: "1".into(),
        revision: 1,
        text: "bonjour".into(),
        final_text: true,
    });
    h.receive(Event::Translation {
        caption_id: "1".into(),
        revision: 1,
        text: "hello".into(),
        language: "English".into(),
        final_text: true,
    });
    h.receive(Event::End);
    let s = h.entries[0].clone();
    let t = h.open(&s).unwrap();
    assert!(h.correct(&s.id, &t, 0, " ").is_err());
    let updated = h.correct(&s.id, &t, 0, "salut").unwrap();
    assert!(updated.incomplete);
    assert!(h.correct(&s.id, &t, 0, "stale").is_err());
    let t = h.open(&updated).unwrap();
    assert!(t.translations.is_empty());
    assert!(t.apply_translations("English", &[]).is_err());
    let new = t
        .apply_translations(
            "English",
            &[json!({"type":"translated","index":0,"text":"hi"})],
        )
        .unwrap();
    let done = h.replace(&s.id, &t, new).unwrap();
    assert!(!done.incomplete);
    let saved = History::load(Some(dir.clone())).open(&done).unwrap();
    assert_eq!(saved.translations["English"], "hi");
    assert_eq!(saved.segments[0].translations["English"].revision, 2);
    assert_eq!(saved.segments[0].audio_range, Some([0., 1.]));
    h.delete(&done.id).unwrap();
    assert!(h.replace(&done.id, &saved, (*saved).clone()).is_err());
    assert!(h.open(&done).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "Requires a built native worker and installed Hy-MT2 runtime"]
fn corrected_session_retranslates_locally() {
    let dir = std::env::temp_dir().join(format!("captionflow-local-edit-{}", std::process::id()));
    let mut history = History::load(Some(dir.clone()));
    history.receive(Event::Begin {
        targets: vec!["English".into()],
        language: "fr".into(),
        source: "sample".into(),
        date: "today".into(),
    });
    history.receive(Event::Source {
        audio_range: Some([0., 2.]),
        caption_id: "1".into(),
        revision: 1,
        text: "Le train part demain.".into(),
        final_text: true,
    });
    history.receive(Event::End);
    let summary = history.entries[0].clone();
    let old = history.open(&summary).unwrap();
    let edited = history
        .correct(
            &summary.id,
            &old,
            0,
            "Le train part demain matin à neuf heures.",
        )
        .unwrap();
    let source = history.open(&edited).unwrap();
    let token = Arc::new(());
    let result = source
        .translated(
            "English",
            &crate::local_job::backend(&Value::Null),
            Arc::downgrade(&token),
        )
        .unwrap();
    let saved = history.replace(&summary.id, &source, result).unwrap();
    let reopened = History::load(Some(dir.clone())).open(&saved).unwrap();
    assert!(!saved.incomplete);
    assert!(
        reopened.translations["English"]
            .to_lowercase()
            .contains("train")
    );
    assert_eq!(reopened.segments[0].translations["English"].revision, 2);
    fs::remove_dir_all(dir).unwrap();
}
