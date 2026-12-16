use super::*;
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutWord {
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

        for token in &tokens {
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
                        id: word_id,
                        text: part,
                        width: advance,
                    });
                    used += advance;
                }
            } else {
                let word_id = format!("{}:0", token.id);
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
