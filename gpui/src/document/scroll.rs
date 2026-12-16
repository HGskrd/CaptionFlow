use std::collections::HashMap;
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
