use super::*;
impl LiveCaptionDocument {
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

impl LiveCaptionDocument {
    pub(super) fn retain_recent(&mut self) {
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
    }
}
