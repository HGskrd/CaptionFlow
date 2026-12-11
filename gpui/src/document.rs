//! Cross-platform live caption document, stable line layout, and linked transcript scroll.
//!
//! Replaces the duplicated Swift (`LiveCaptionDocument` + `CaptionCanvas` + `TranscriptScroll`)
//! and Python/Qt (`CaptionDocument` + `Backend.lane` + `transcript_scroll`) presentation engines
//! so macOS, Windows, and Linux share one deterministic, allocation-bounded Rust pipeline.

use serde::Deserialize;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stability {
    Draft,
    Repeated,
    Final,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaptionToken {
    pub confidence: Stability,
    pub id: u64,
    pub text: String,
    pub caption_id: String,
}

#[derive(Clone, Debug)]
struct Utterance {
    id: String,
    revision: i64,
    tokens: Vec<CaptionToken>,
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF
    )
}

fn is_sentence_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '。' | '！' | '？' | '؟')
}

fn is_phrase_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | ';' | ':' | '。' | '！' | '？' | '؟')
}

/// Split text into display words while preserving trailing spaces and splitting CJK ideographs.
pub(crate) fn tokenize_words(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut words = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            if !current.is_empty() {
                current.push(c);
                while chars.peek().is_some_and(|next| next.is_whitespace()) {
                    current.push(chars.next().unwrap());
                }
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if is_cjk(c) {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            current.push(c);
            // Keep trailing CJK/ASCII punctuation and whitespace attached to this character.
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() {
                    current.push(chars.next().unwrap());
                    while chars.peek().is_some_and(|w| w.is_whitespace()) {
                        current.push(chars.next().unwrap());
                    }
                    break;
                }
                if !next.is_alphanumeric() && !is_cjk(next) && next != '\'' && next != '’' {
                    current.push(chars.next().unwrap());
                } else {
                    break;
                }
            }
            words.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn alignment_key(word: &str) -> String {
    word.trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

fn levenshtein_alignment(old: &[String], new: &[String]) -> Vec<(usize, usize)> {
    let a: Vec<String> = old.iter().map(|w| alignment_key(w)).collect();
    let b: Vec<String> = new.iter().map(|w| alignment_key(w)).collect();
    let m = a.len();
    let n = b.len();
    let mut costs = vec![0usize; (m + 1) * (n + 1)];
    let stride = n + 1;
    for i in 0..=m {
        costs[i * stride] = i;
    }
    for (j, cost) in costs.iter_mut().take(stride).enumerate() {
        *cost = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let sub = costs[(i - 1) * stride + (j - 1)] + usize::from(a[i - 1] != b[j - 1]);
            let del = costs[(i - 1) * stride + j] + 1;
            let ins = costs[i * stride + (j - 1)] + 1;
            costs[i * stride + j] = sub.min(del).min(ins);
        }
    }
    let mut steps = Vec::with_capacity(m.max(n));
    let (mut i, mut j) = (m, n);
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && costs[i * stride + j]
                == costs[(i - 1) * stride + (j - 1)] + usize::from(a[i - 1] != b[j - 1])
        {
            steps.push((1, 1));
            i -= 1;
            j -= 1;
        } else if i > 0 && costs[i * stride + j] == costs[(i - 1) * stride + j] + 1 {
            steps.push((1, 0));
            i -= 1;
        } else {
            steps.push((0, 1));
            j -= 1;
        }
    }
    steps.reverse();
    steps
}

#[derive(Clone)]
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
    pub(crate) fn new() -> Self {
        Self {
            phrase_revision: -1,
            utterances: vec![],
            phrase: vec![],
            last_change: None,
            next_id: 0,
            phrase_caption_id: String::new(),
            cleared: false,
            hidden_token_ids: HashSet::new(),
            version: 0,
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
            if revision < self.utterances[index].revision {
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
        for (index, item) in old.iter().take(prefix).enumerate() {
            identities.insert(index, item.id);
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
                for (index, item) in old_middle.iter().take(new_middle.len()).enumerate() {
                    identities.insert(prefix + index, item.id);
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
                    confidence: if final_text {
                        Stability::Final
                    } else if offset < prefix {
                        Stability::Repeated
                    } else {
                        Stability::Draft
                    },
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

        let mut total: usize = self.utterances.iter().map(|u| u.tokens.len()).sum();
        while self.utterances.len() > 1
            && (self.utterances.len() > MAX_UTTERANCES || total > MAX_TOKENS)
        {
            total -= self.utterances.remove(0).tokens.len();
        }
        if self.utterances.len() == 1 && self.utterances[0].tokens.len() > MAX_TOKENS {
            let excess = self.utterances[0].tokens.len() - MAX_TOKENS;
            self.utterances[0].tokens.drain(..excess);
        }
        if self.phrase.len() > MAX_TOKENS {
            let excess = self.phrase.len() - MAX_TOKENS;
            self.phrase.drain(..excess);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(crate) fn tokens(&self) -> Vec<CaptionToken> {
        let mut result = Vec::new();
        let last_utt = self.utterances.len().saturating_sub(1);
        for (index, utterance) in self.utterances.iter().enumerate() {
            let mut words = utterance.tokens.clone();
            if index < last_utt
                && let Some(last) = words.last_mut()
            {
                let trimmed = last.text.trim();
                let ends_sentence = trimmed
                    .trim_end_matches(['"', '\'', '”', '’', '»', ')', ']'])
                    .chars()
                    .last()
                    .is_some_and(is_sentence_terminator);
                last.text = format!("{trimmed}{}", if ends_sentence { "\n" } else { " " });
            }
            result.extend(words);
        }
        result
    }

    pub(crate) fn visible_tokens(&self, mode: PresentationMode) -> Vec<CaptionToken> {
        if mode == PresentationMode::Transcript {
            return self.tokens();
        }
        if self.cleared {
            return Vec::new();
        }
        let source = if mode == PresentationMode::Phrase {
            self.phrase.clone()
        } else {
            self.tokens()
        };
        if self.hidden_token_ids.is_empty() {
            source
        } else {
            source
                .into_iter()
                .filter(|t| !self.hidden_token_ids.contains(&t.id))
                .collect()
        }
    }

    pub(crate) fn plain_text(&self, mode: PresentationMode) -> String {
        self.visible_tokens(mode)
            .into_iter()
            .map(|t| t.text)
            .collect()
    }

    pub(crate) fn restore(&mut self) {
        if self.cleared || !self.hidden_token_ids.is_empty() {
            self.cleared = false;
            self.hidden_token_ids.clear();
            self.version = self.version.wrapping_add(1);
        }
    }

    pub(crate) fn clear_if_idle(
        &mut self,
        seconds: u64,
        last_speech: Option<Instant>,
        now: Instant,
    ) -> bool {
        if seconds == 0 || self.cleared {
            return false;
        }
        let latest = match (self.last_change, last_speech) {
            (Some(a), Some(b)) => a.max(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return false,
        };
        if now.saturating_duration_since(latest) >= Duration::from_secs(seconds) {
            self.cleared = true;
            self.hidden_token_ids = self
                .tokens()
                .into_iter()
                .chain(self.phrase.iter().cloned())
                .map(|t| t.id)
                .collect();
            self.version = self.version.wrapping_add(1);
            return true;
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutWord {
    pub confidence: Stability,
    pub id: String,
    pub text: String,
    pub width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutLine {
    pub id: String,
    pub caption_id: String,
    pub words: Vec<LayoutWord>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TranscriptSpan {
    pub caption_id: String,
    pub start: f32,
    pub length: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TranscriptAnchor {
    pub caption_id: String,
    pub progress: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TranscriptScrollPosition {
    pub follows_live: bool,
    pub anchor: Option<TranscriptAnchor>,
}

impl Default for TranscriptScrollPosition {
    fn default() -> Self {
        Self {
            follows_live: true,
            anchor: None,
        }
    }
}

pub(crate) fn anchor_at(offset: f32, spans: &[TranscriptSpan]) -> Option<TranscriptAnchor> {
    let span = spans
        .iter()
        .rfind(|span| span.start <= offset)
        .or_else(|| spans.first())?;
    let progress = ((offset - span.start) / span.length.max(1.0)).clamp(0.0, 1.0);
    Some(TranscriptAnchor {
        caption_id: span.caption_id.clone(),
        progress,
    })
}

pub(crate) fn position_for(
    anchor: &TranscriptAnchor,
    spans: &[TranscriptSpan],
    timeline: &[String],
) -> Option<f32> {
    if spans.is_empty() {
        return None;
    }
    let identity = if timeline.iter().any(|id| id == &anchor.caption_id) {
        anchor.caption_id.as_str()
    } else {
        timeline
            .first()
            .map(String::as_str)
            .unwrap_or(anchor.caption_id.as_str())
    };
    if let Some(exact) = spans.iter().find(|span| span.caption_id == identity) {
        let within = if identity == anchor.caption_id {
            anchor.progress.clamp(0.0, 1.0) * exact.length
        } else {
            0.0
        };
        return Some(exact.start + within);
    }
    let by_id: HashMap<&str, f32> = spans
        .iter()
        .map(|span| (span.caption_id.as_str(), span.start))
        .collect();
    if let Some(index) = timeline.iter().position(|id| id == identity) {
        for id in timeline[..index].iter().rev() {
            if let Some(&pos) = by_id.get(id.as_str()) {
                return Some(pos);
            }
        }
        for id in &timeline[index + 1..] {
            if let Some(&pos) = by_id.get(id.as_str()) {
                return Some(pos);
            }
        }
    }
    spans.first().map(|span| span.start)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LayoutCacheKey {
    doc_version: u64,
    mode: PresentationMode,
    width_bits: u32,
    font_key: String,
    line_height_bits: u32,
}

#[derive(Default)]
pub(crate) struct CaptionLineLayout {
    pub lines: Vec<LayoutLine>,
    pub spans: Vec<TranscriptSpan>,
    measured: HashMap<String, f32>,
    previous_width: f32,
    previous_font: String,
    next_line_id: u64,
    last_key: Option<LayoutCacheKey>,
    pub seen_words: HashSet<String>,
    pub entering_words: HashSet<String>,
}

impl CaptionLineLayout {
    pub(crate) fn update(
        &mut self,
        doc: &LiveCaptionDocument,
        mode: PresentationMode,
        width: f32,
        line_height: f32,
        font_key: &str,
        mut measure: impl FnMut(&str) -> f32,
    ) {
        if width <= 0.0 {
            self.lines.clear();
            self.spans.clear();
            self.entering_words.clear();
            self.last_key = None;
            return;
        }
        let key = LayoutCacheKey {
            doc_version: doc.version,
            mode,
            width_bits: width.to_bits(),
            font_key: font_key.to_owned(),
            line_height_bits: line_height.to_bits(),
        };
        if self.last_key.as_ref() == Some(&key) {
            // Unchanged document & geometry: zero reflow work, clear entering flags.
            self.entering_words.clear();
            return;
        }

        if font_key != self.previous_font {
            self.measured.clear();
        }
        let starts: HashSet<String> = if (width - self.previous_width).abs() < f32::EPSILON
            && font_key == self.previous_font
        {
            self.lines
                .iter()
                .skip(1)
                .filter_map(|line| line.words.first().map(|w| w.id.clone()))
                .collect()
        } else {
            HashSet::new()
        };
        self.previous_width = width;
        self.previous_font = font_key.to_owned();

        let tokens = doc.visible_tokens(mode);
        let mut rows: Vec<LayoutLine> = Vec::new();
        let mut row: Vec<LayoutWord> = Vec::new();
        let mut row_caption_id = String::new();
        let mut used = 0.0f32;

        let mut size_of = |text: &str, measured: &mut HashMap<String, f32>| -> f32 {
            if let Some(&cached) = measured.get(text) {
                return cached;
            }
            let w = measure(text).ceil();
            measured.insert(text.to_owned(), w);
            w
        };

        let flush = |rows: &mut Vec<LayoutLine>,
                     row: &mut Vec<LayoutWord>,
                     row_caption_id: &mut String,
                     used: &mut f32| {
            if !row.is_empty() {
                rows.push(LayoutLine {
                    id: String::new(),
                    caption_id: std::mem::take(row_caption_id),
                    words: std::mem::take(row),
                });
                *used = 0.0;
            }
        };

        for (index, token) in tokens.iter().enumerate() {
            let flat = token.text.replace('\n', " ");
            let ink_width = size_of(flat.trim(), &mut self.measured);
            if ink_width > width {
                let mut part = String::new();
                let mut fragment = 0usize;
                for ch in flat.chars() {
                    let candidate = format!("{part}{ch}");
                    if !part.is_empty() && size_of(&candidate, &mut self.measured) > width {
                        let word_id = format!("{}:{fragment}", token.id);
                        let part_ink = size_of(part.trim(), &mut self.measured);
                        if !row.is_empty()
                            && ((starts.contains(&word_id)
                                && (rows.is_empty() || used + part_ink > width * 0.8))
                                || used + part_ink > width)
                        {
                            flush(&mut rows, &mut row, &mut row_caption_id, &mut used);
                        }
                        if row.is_empty() {
                            row_caption_id = token.caption_id.clone();
                        }
                        let advance = size_of(&part, &mut self.measured);
                        row.push(LayoutWord {
                            confidence: token.confidence,
                            id: word_id,
                            text: std::mem::take(&mut part),
                            width: advance,
                        });
                        used += advance;
                        fragment += 1;
                    }
                    part.push(ch);
                }
                if !part.is_empty() {
                    let word_id = format!("{}:{fragment}", token.id);
                    let part_ink = size_of(part.trim(), &mut self.measured);
                    if !row.is_empty()
                        && ((starts.contains(&word_id)
                            && (rows.is_empty() || used + part_ink > width * 0.8))
                            || used + part_ink > width)
                    {
                        flush(&mut rows, &mut row, &mut row_caption_id, &mut used);
                    }
                    if row.is_empty() {
                        row_caption_id = token.caption_id.clone();
                    }
                    let advance = size_of(&part, &mut self.measured);
                    row.push(LayoutWord {
                        confidence: token.confidence,
                        id: word_id,
                        text: part,
                        width: advance,
                    });
                    used += advance;
                }
            } else {
                let word_id = format!("{}:0", token.id);
                // Keep a short sentence ending with the previous word when both fit a fresh line.
                if row.len() >= 2
                    && let Some(next) = tokens.get(index + 1)
                    && next.caption_id == token.caption_id
                    && next
                        .text
                        .trim_end()
                        .chars()
                        .last()
                        .is_some_and(is_phrase_terminator)
                    && next.text.trim().chars().count() <= 6
                {
                    let pair = size_of(&flat, &mut self.measured)
                        + size_of(next.text.trim(), &mut self.measured);
                    if pair <= width && used + pair > width {
                        flush(&mut rows, &mut row, &mut row_caption_id, &mut used);
                    }
                }
                if !row.is_empty()
                    && ((starts.contains(&word_id)
                        && (rows.is_empty() || used + ink_width > width * 0.8))
                        || used + ink_width > width)
                {
                    flush(&mut rows, &mut row, &mut row_caption_id, &mut used);
                }
                if row.is_empty() {
                    row_caption_id = token.caption_id.clone();
                }
                let advance = size_of(&flat, &mut self.measured);
                row.push(LayoutWord {
                    confidence: token.confidence,
                    id: word_id,
                    text: flat,
                    width: advance,
                });
                used += advance;
            }
            if token.text.contains('\n') {
                flush(&mut rows, &mut row, &mut row_caption_id, &mut used);
            }
        }
        flush(&mut rows, &mut row, &mut row_caption_id, &mut used);

        // Assign stable line IDs based on highest word-ID overlap with previous layout.
        let mut old_rows: HashMap<String, String> = HashMap::new();
        for line in &self.lines {
            for word in &line.words {
                old_rows.insert(word.id.clone(), line.id.clone());
            }
        }
        let mut used_rows: HashSet<String> = HashSet::new();
        for line in &mut rows {
            let mut overlaps: HashMap<&str, usize> = HashMap::new();
            for word in &line.words {
                if let Some(old_id) = old_rows.get(&word.id)
                    && !used_rows.contains(old_id)
                {
                    *overlaps.entry(old_id.as_str()).or_insert(0) += 1;
                }
            }
            if let Some((&best_id, _)) = overlaps.iter().max_by_key(|&(_, count)| count) {
                line.id = best_id.to_owned();
            } else {
                line.id = format!("line-{}", self.next_line_id);
                self.next_line_id += 1;
            }
            used_rows.insert(line.id.clone());
        }

        // Compute transcript spans when in transcript mode.
        let mut spans: Vec<TranscriptSpan> = Vec::new();
        if mode == PresentationMode::Transcript {
            for (index, line) in rows.iter().enumerate() {
                if let Some(last) = spans.last_mut()
                    && last.caption_id == line.caption_id
                {
                    last.length += line_height;
                } else {
                    spans.push(TranscriptSpan {
                        caption_id: line.caption_id.clone(),
                        start: index as f32 * line_height,
                        length: line_height,
                    });
                }
            }
        }

        let current_ids: HashSet<String> = rows
            .iter()
            .flat_map(|line| line.words.iter().map(|w| w.id.clone()))
            .collect();
        self.entering_words = current_ids.difference(&self.seen_words).cloned().collect();
        self.seen_words = current_ids;
        self.lines = rows;
        self.spans = spans;
        self.last_key = Some(key);
        if self.measured.len() > MAX_WIDTH_CACHE {
            self.measured.clear();
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum LiveEvent {
    Begin,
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
    Speaker {
        caption_id: String,
        speaker_id: String,
    },
    SpeechActivity,
    PreviewBegin,
    PreviewSource {
        caption_id: String,
        revision: i64,
        text: String,
        #[serde(rename = "final", default)]
        final_text: bool,
    },
    PreviewTranslation {
        caption_id: String,
        language: String,
        revision: i64,
        text: String,
        #[serde(rename = "final", default)]
        final_text: bool,
    },
    End,
}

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
            LiveEvent::Begin => self.reset(false),
            LiveEvent::PreviewBegin => self.reset(true),
            LiveEvent::Source {
                caption_id,
                revision,
                text,
                final_text,
            }
            | LiveEvent::PreviewSource {
                caption_id,
                revision,
                text,
                final_text,
            } => {
                self.original
                    .update(text, caption_id, *revision, *final_text, false, now);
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
                self.translations
                    .entry(language.clone())
                    .or_insert_with(LiveCaptionDocument::new)
                    .update(text, caption_id, *revision, *final_text, true, now);
                self.version = self.version.wrapping_add(1);
            }
            LiveEvent::Speaker {
                caption_id,
                speaker_id,
            } => {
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
            LiveEvent::End => {}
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

    #[test]
    fn only_a_repeated_prefix_is_stable_until_final() {
        let mut d = LiveCaptionDocument::new();
        d.update("The train", "a", 1, false, false, Instant::now());
        d.update("The bus", "a", 2, false, false, Instant::now());
        assert_eq!(d.tokens()[0].confidence, Stability::Repeated);
        assert_eq!(d.tokens()[1].confidence, Stability::Draft);
        d.update("The bus", "a", 3, true, false, Instant::now());
        assert!(d.tokens().iter().all(|t| t.confidence == Stability::Final));
    }
}
