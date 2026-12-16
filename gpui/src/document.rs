//! Cross-platform live caption document, stable line layout, and linked transcript scroll.
//!
//! Replaces the duplicated Swift (`LiveCaptionDocument` + `CaptionCanvas` + `TranscriptScroll`)
//! and Python/Qt (`CaptionDocument` + `Backend.lane` + `transcript_scroll`) presentation engines
//! so macOS, Windows, and Linux share one deterministic, allocation-bounded Rust pipeline.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(crate) static LIVE: LazyLock<Mutex<LiveState>> = LazyLock::new(|| Mutex::new(LiveState::new()));

pub(crate) const MAX_UTTERANCES: usize = 200;
pub(crate) const MAX_TOKENS: usize = 10_000;
const MAX_WIDTH_CACHE: usize = 20_000;
const MAX_SPEAKERS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PresentationMode {
    Rolling,
    Phrase,
    Transcript,
    Classic,
}

impl PresentationMode {
    pub(crate) fn from_str(value: &str) -> Self {
        match value {
            "Rolling lines" => Self::Rolling,
            "Phrase blocks" => Self::Phrase,
            "Transcript" => Self::Transcript,
            "Classic" => Self::Classic,
            _ => Self::Rolling,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Rolling => "Rolling lines",
            Self::Phrase => "Phrase blocks",
            Self::Transcript => "Transcript",
            Self::Classic => "Classic",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaptionToken {
    pub id: u64,
    pub text: String,
    pub caption_id: String,
}

#[derive(Clone, Debug)]
struct Utterance {
    id: String,
    revision: i64,
    final_text: bool,
    stale: bool,
    tokens: Vec<CaptionToken>,
}

mod alignment;
use alignment::*;
#[derive(Default, Clone)]
pub(crate) struct LiveCaptionDocument {
    utterances: Vec<Utterance>,
    phrase: Vec<CaptionToken>,
    last_change: Option<Instant>,
    next_id: u64,
    phrase_caption_id: String,
    phrase_revision: i64,
    pub cleared: bool,
    hidden_token_ids: HashSet<u64>,
    pub version: u64,
}

impl LiveCaptionDocument {
    pub(crate) fn stale_ids(&self) -> HashSet<String> {
        self.utterances
            .iter()
            .filter(|u| u.stale)
            .map(|u| u.id.clone())
            .collect()
    }

    pub(crate) fn new() -> Self {
        Self {
            phrase_revision: -1,
            ..Self::default()
        }
    }

    pub(crate) fn utterance_ids(&self) -> Vec<String> {
        self.utterances.iter().map(|u| u.id.clone()).collect()
    }

    pub(crate) fn retained_ids(&self) -> HashSet<&str> {
        self.utterances.iter().map(|u| u.id.as_str()).collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.utterances.is_empty()
    }

    pub(crate) fn update(
        &mut self,
        text: &str,
        id: &str,
        revision: i64,
        final_text: bool,
        hold_revisions: bool,
        now: Instant,
    ) {
        let words = tokenize_words(text);
        if words.is_empty() {
            return;
        }
        let existing_index = self.utterances.iter().position(|u| u.id == id);
        if let Some(index) = existing_index {
            if !captionflow_gpui::protocol::accepts(
                (
                    self.utterances[index].revision,
                    self.utterances[index].final_text,
                ),
                (revision, final_text),
            ) {
                return;
            }
            if hold_revisions && revision > self.utterances[index].revision && !final_text {
                return;
            }
        }

        let old: &[CaptionToken] = existing_index
            .map(|index| self.utterances[index].tokens.as_slice())
            .unwrap_or(&[]);

        let mut prefix = 0;
        let min_len = old.len().min(words.len());
        while prefix < min_len && old[prefix].text.trim() == words[prefix].trim() {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < min_len - prefix
            && old[old.len() - 1 - suffix].text == words[words.len() - 1 - suffix]
        {
            suffix += 1;
        }

        let mut identities: HashMap<usize, u64> = HashMap::new();
        for (index, token) in old.iter().take(prefix).enumerate() {
            identities.insert(index, token.id);
        }
        for offset in 0..suffix {
            identities.insert(
                words.len() - suffix + offset,
                old[old.len() - suffix + offset].id,
            );
        }

        let old_middle = &old[prefix..(old.len() - suffix)];
        let new_middle = &words[prefix..(words.len() - suffix)];
        if !old_middle.is_empty() && !new_middle.is_empty() {
            if old_middle.len() * new_middle.len() <= 40_000 {
                let old_texts: Vec<String> = old_middle.iter().map(|t| t.text.clone()).collect();
                let mut old_idx = 0;
                let mut new_idx = 0;
                for (old_count, new_count) in levenshtein_alignment(&old_texts, new_middle) {
                    if old_count > 0 && new_count > 0 {
                        identities.insert(prefix + new_idx, old_middle[old_idx].id);
                    }
                    old_idx += old_count;
                    new_idx += new_count;
                }
            } else {
                for (index, token) in old_middle.iter().take(new_middle.len()).enumerate() {
                    identities.insert(prefix + index, token.id);
                }
            }
        }

        let caption_id = id.to_owned();
        let revised: Vec<CaptionToken> = words
            .into_iter()
            .enumerate()
            .map(|(offset, word)| {
                let token_id = if let Some(&existing) = identities.get(&offset) {
                    existing
                } else {
                    let allocated = self.next_id;
                    self.next_id += 1;
                    allocated
                };
                CaptionToken {
                    id: token_id,
                    text: word,
                    caption_id: caption_id.clone(),
                }
            })
            .collect();

        if old != revised.as_slice() {
            self.last_change = Some(now);
            self.cleared = false;
        }

        let utterance = Utterance {
            id: caption_id.clone(),
            revision,
            final_text,
            stale: false,
            tokens: revised.clone(),
        };
        if let Some(index) = existing_index {
            self.utterances[index] = utterance;
        } else {
            self.utterances.push(utterance);
        }

        if !hold_revisions
            || id != self.phrase_caption_id
            || revision == self.phrase_revision
            || final_text
        {
            let boundary = revised.iter().rposition(|token| {
                token
                    .text
                    .trim_end()
                    .chars()
                    .last()
                    .is_some_and(is_phrase_terminator)
            });
            let count = if final_text {
                revised.len()
            } else if let Some(pos) = boundary {
                pos + 1
            } else {
                revised.len() / 8 * 8
            };
            if count > 0 {
                let next_phrase = revised[..count].to_vec();
                if self.phrase != next_phrase {
                    self.last_change = Some(now);
                    self.cleared = false;
                }
                self.phrase = next_phrase;
                self.phrase_caption_id = caption_id;
                self.phrase_revision = revision;
            }
        }

        self.retain_recent();
        self.version = self.version.wrapping_add(1);
    }
}

mod retention;
mod scroll;
pub(crate) use scroll::*;
mod layout;
pub use captionflow_gpui::protocol::Event as LiveEvent;
pub(crate) use layout::*;

#[derive(Clone)]
pub(crate) struct LiveState {
    pub session_id: u64,
    pub version: u64,
    pub original: LiveCaptionDocument,
    pub translations: BTreeMap<String, LiveCaptionDocument>,
    pub speakers: HashMap<String, String>,
    pub last_speech: Option<Instant>,
    pub is_preview: bool,
}

impl LiveState {
    pub(crate) fn new() -> Self {
        Self {
            session_id: 1,
            version: 0,
            original: LiveCaptionDocument::new(),
            translations: BTreeMap::new(),
            speakers: HashMap::new(),
            last_speech: None,
            is_preview: false,
        }
    }

    pub(crate) fn reset(&mut self, is_preview: bool) {
        self.session_id = self.session_id.wrapping_add(1);
        self.original = LiveCaptionDocument::new();
        self.translations.clear();
        self.speakers.clear();
        self.last_speech = None;
        self.is_preview = is_preview;
        self.version = self.version.wrapping_add(1);
    }

    pub(crate) fn receive(&mut self, event: &LiveEvent) {
        let now = Instant::now();
        match event {
            LiveEvent::Begin { .. } => self.reset(false),
            LiveEvent::PreviewBegin => self.reset(true),
            LiveEvent::Source {
                caption_id,
                revision,
                text,
                final_text,
                ..
            }
            | LiveEvent::PreviewSource {
                caption_id,
                revision,
                text,
                final_text,
            } => {
                self.original
                    .update(text, caption_id, *revision, *final_text, false, now);
                if let Some(source) = self
                    .original
                    .utterances
                    .iter()
                    .find(|u| u.id == *caption_id)
                {
                    for lane in self.translations.values_mut() {
                        if let Some(u) = lane.utterances.iter_mut().find(|u| u.id == *caption_id) {
                            u.stale = u.revision != source.revision;
                        }
                    }
                }
                self.version = self.version.wrapping_add(1);
            }
            LiveEvent::Translation {
                caption_id,
                language,
                revision,
                text,
                final_text,
            }
            | LiveEvent::PreviewTranslation {
                caption_id,
                language,
                revision,
                text,
                final_text,
            } => {
                if self.original.utterances.iter().any(|u| {
                    u.id == *caption_id
                        && (u.revision > *revision || (u.final_text && u.revision != *revision))
                }) {
                    return;
                }
                self.translations
                    .entry(language.clone())
                    .or_default()
                    .update(text, caption_id, *revision, *final_text, true, now);
                self.version = self.version.wrapping_add(1);
            }
            LiveEvent::Speaker {
                caption_id,
                speaker_id,
            } => {
                let Some(speaker_id) = speaker_id else {
                    if self.speakers.remove(caption_id).is_some() {
                        self.version += 1;
                    }
                    return;
                };
                let changed =
                    self.speakers.get(caption_id).map(String::as_str) != Some(speaker_id.as_str());
                if changed {
                    self.speakers.insert(caption_id.clone(), speaker_id.clone());
                    if self.speakers.len() > MAX_SPEAKERS {
                        let retained: HashSet<String> = self
                            .original
                            .retained_ids()
                            .into_iter()
                            .map(str::to_owned)
                            .collect();
                        self.speakers.retain(|k, _| retained.contains(k));
                    }
                    self.version = self.version.wrapping_add(1);
                }
            }
            LiveEvent::SpeechActivity => {
                self.last_speech = Some(now);
            }
            LiveEvent::End | LiveEvent::Interrupted => {}
        }
    }

    pub(crate) fn clear_if_idle(&mut self, seconds: u64) -> bool {
        if seconds == 0 {
            let was_cleared =
                self.original.cleared || self.translations.values().any(|doc| doc.cleared);
            if was_cleared {
                self.original.restore();
                for doc in self.translations.values_mut() {
                    doc.restore();
                }
                self.version = self.version.wrapping_add(1);
                return true;
            }
            return false;
        }
        let now = Instant::now();
        let mut changed = self.original.clear_if_idle(seconds, self.last_speech, now);
        for doc in self.translations.values_mut() {
            if doc.clear_if_idle(seconds, self.last_speech, now) {
                changed = true;
            }
        }
        if changed {
            self.version = self.version.wrapping_add(1);
        }
        changed
    }

    pub(crate) fn has_text(&self) -> bool {
        !self.original.is_empty() || self.translations.values().any(|doc| !doc.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrections_replace_and_preserve_prefix_suffix_identity() {
        let mut doc = LiveCaptionDocument::new();
        let now = Instant::now();
        doc.update("Send 15 euros tomorrow.", "a", 1, false, false, now);
        let old = doc.tokens();
        doc.update("Send 50 euros tomorrow.", "a", 2, true, false, now);
        assert_eq!(
            doc.plain_text(PresentationMode::Transcript),
            "Send 50 euros tomorrow."
        );
        assert_eq!(doc.tokens().first().unwrap().id, old.first().unwrap().id);
        assert_eq!(doc.tokens().last().unwrap().id, old.last().unwrap().id);
        // Stale revision is ignored.
        doc.update("wrong stale", "a", 1, true, false, now);
        assert_eq!(
            doc.plain_text(PresentationMode::Transcript),
            "Send 50 euros tomorrow."
        );
    }

    #[test]
    fn phrase_holds_previous_translation_until_replacement_finalizes() {
        let mut doc = LiveCaptionDocument::new();
        let now = Instant::now();
        doc.update("The meeting starts now.", "a", 1, true, true, now);
        doc.update("La", "a", 2, false, true, now);
        assert_eq!(
            doc.plain_text(PresentationMode::Phrase),
            "The meeting starts now."
        );
        doc.update("La réunion commence.", "a", 2, true, true, now);
        assert_eq!(
            doc.plain_text(PresentationMode::Phrase),
            "La réunion commence."
        );
    }

    #[test]
    fn silence_clears_rolling_but_preserves_transcript_and_restores() {
        let mut doc = LiveCaptionDocument::new();
        let start = Instant::now();
        doc.update("One two three.", "a", 0, true, false, start);
        assert!(!doc.clear_if_idle(
            5,
            Some(start + Duration::from_secs(4)),
            start + Duration::from_secs(6)
        ));
        assert!(doc.clear_if_idle(5, Some(start), start + Duration::from_secs(6)));
        assert!(doc.visible_tokens(PresentationMode::Rolling).is_empty());
        assert!(!doc.visible_tokens(PresentationMode::Transcript).is_empty());
        doc.update(
            "New speech.",
            "b",
            1,
            true,
            false,
            start + Duration::from_secs(7),
        );
        assert_eq!(doc.plain_text(PresentationMode::Rolling), "New speech.");
        doc.restore();
        assert!(
            doc.plain_text(PresentationMode::Rolling)
                .contains("One two three.")
        );
    }

    #[test]
    fn layout_preserves_line_starts_caches_measurements_and_handles_unicode() {
        let mut doc = LiveCaptionDocument::new();
        let now = Instant::now();
        doc.update("word word word word word", "a", 1, false, false, now);
        let mut layout = CaptionLineLayout::default();
        let mut measure_calls = 0usize;
        let measure = |s: &str| {
            measure_calls += 1;
            s.chars().count() as f32
        };
        layout.update(
            &doc,
            PresentationMode::Rolling,
            10.0,
            20.0,
            "test:14",
            measure,
        );
        let first_line_id = layout.lines[0].id.clone();
        let calls_after_first = measure_calls;

        // Re-running with identical document version does zero measurement work.
        layout.update(
            &doc,
            PresentationMode::Rolling,
            10.0,
            20.0,
            "test:14",
            |s| {
                measure_calls += 1;
                s.chars().count() as f32
            },
        );
        assert_eq!(measure_calls, calls_after_first);
        assert!(layout.entering_words.is_empty());

        doc.update(
            "word word word word word word word word",
            "a",
            2,
            true,
            false,
            now,
        );
        layout.update(
            &doc,
            PresentationMode::Rolling,
            10.0,
            20.0,
            "test:14",
            |s| {
                measure_calls += 1;
                s.chars().count() as f32
            },
        );
        assert_eq!(layout.lines[0].id, first_line_id);
        assert_eq!(measure_calls, calls_after_first); // all words already cached!
    }

    #[test]
    fn transcript_scroll_mapping_tracks_utterances_and_evicted_fallback() {
        let spans = vec![
            TranscriptSpan {
                caption_id: "1".into(),
                start: 0.0,
                length: 40.0,
            },
            TranscriptSpan {
                caption_id: "2".into(),
                start: 40.0,
                length: 60.0,
            },
        ];
        let timeline = vec!["1".into(), "2".into(), "3".into()];
        let anchor = anchor_at(55.0, &spans).unwrap();
        assert_eq!(anchor.caption_id, "2");
        assert!((anchor.progress - 0.25).abs() < 1e-4);
        assert!((position_for(&anchor, &spans, &timeline).unwrap() - 55.0).abs() < 1e-4);

        // Missing translation passage falls back to nearest prior utterance.
        let pending = TranscriptAnchor {
            caption_id: "3".into(),
            progress: 0.5,
        };
        assert_eq!(position_for(&pending, &spans, &timeline), Some(40.0));
    }

    #[test]
    fn history_bound_caps_utterances_at_200() {
        let mut doc = LiveCaptionDocument::new();
        let now = Instant::now();
        for i in 0..250 {
            doc.update(
                &format!("Sentence {i}."),
                &i.to_string(),
                i,
                true,
                false,
                now,
            );
        }
        assert_eq!(doc.utterances.len(), MAX_UTTERANCES);
        assert_eq!(doc.utterances.last().unwrap().id, "249");
    }

    #[test]
    fn cjk_tokenization_splits_ideographs_and_keeps_punctuation() {
        let tokens = tokenize_words("こんにちは世界。");
        assert_eq!(tokens, vec!["こ", "ん", "に", "ち", "は", "世", "界。"]);
    }

    #[test]
    fn live_state_deserializes_wire_events_and_tracks_speakers() {
        let mut live = LiveState::new();
        for raw in [
            r#"{"type":"begin","source":"Microphone","date":"Today"}"#,
            r#"{"type":"source","caption_id":"1","revision":1,"text":"Hello world.","final":true}"#,
            r#"{"type":"translation","caption_id":"1","language":"French","revision":1,"text":"Bonjour le monde.","final":true}"#,
            r#"{"type":"speaker","caption_id":"1","speaker_id":"2"}"#,
            r#"{"type":"speech_activity"}"#,
            r#"{"type":"end"}"#,
        ] {
            let event: LiveEvent = serde_json::from_str(raw).unwrap();
            live.receive(&event);
        }
        assert_eq!(
            live.original.plain_text(PresentationMode::Transcript),
            "Hello world."
        );
        assert_eq!(
            live.translations["French"].plain_text(PresentationMode::Transcript),
            "Bonjour le monde."
        );
        assert_eq!(live.speakers.get("1").map(String::as_str), Some("2"));
        assert!(live.last_speech.is_some());
    }
}
