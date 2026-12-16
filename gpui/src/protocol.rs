//! Stable wire types. Generation and arrival order belong to the receiving host.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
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
    Interrupted,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Live,
    Dictation,
    Preview,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub generation: u64,
    pub index: u64,
    pub origin: Origin,
}
#[derive(Default)]
pub struct Stream {
    generation: u64,
    index: u64,
    origin: Option<Origin>,
}
impl Stream {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn begin(&mut self, origin: Origin) -> Stamp {
        self.generation += 1;
        self.origin = Some(origin);
        self.index = 0;
        self.next_event(self.generation).unwrap()
    }
    pub fn next_event(&mut self, generation: u64) -> Option<Stamp> {
        if generation != self.generation {
            return None;
        }
        let origin = self.origin?;
        self.index += 1;
        Some(Stamp {
            generation,
            index: self.index,
            origin,
        })
    }
    pub fn close(&mut self) {
        self.origin = None;
    }
}

#[derive(Deserialize)]
pub struct Configure {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(flatten)]
    pub options: serde_json::Map<String, serde_json::Value>,
}
impl Configure {
    pub fn parse(line: &str) -> Result<serde_json::Value, String> {
        let cfg: Self = serde_json::from_str(line).map_err(|_| "Invalid worker configuration")?;
        if cfg.kind != "configure" {
            return Err("Expected a configuration message.".into());
        }
        let mut value = serde_json::Value::Object(cfg.options);
        value["type"] = cfg.kind.into();
        value["targets"] = cfg.targets.into();
        Ok(value)
    }
}

pub const MAX_FRAME_BYTES: usize = 16000 * 4;
pub fn valid_length(n: usize) -> bool {
    n > 0 && n <= MAX_FRAME_BYTES && n.is_multiple_of(4)
}
pub fn write_frame(out: &mut impl Write, pcm: &[u8], native: bool) -> io::Result<()> {
    if !valid_length(pcm.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid PCM size",
        ));
    }
    if native {
        out.write_all(&[0])?;
        out.write_all(&(pcm.len() as u32).to_le_bytes())?;
        out.write_all(pcm)?;
    } else {
        writeln!(
            out,
            "{}",
            serde_json::json!({"type":"audio","pcm":STANDARD.encode(pcm)})
        )?;
    }
    out.flush()
}
pub fn accepts(old: (i64, bool), next: (i64, bool)) -> bool {
    next.0 > old.0 || (next.0 == old.0 && (!old.1 || next.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generation_fences_late_messages() {
        let mut s = Stream::default();
        let a = s.begin(Origin::Live);
        assert_eq!(s.next_event(a.generation).unwrap().index, 2);
        s.close();
        assert!(s.next_event(a.generation).is_none());
        let b = s.begin(Origin::Preview);
        assert_ne!(a.generation, b.generation);
        assert!(s.next_event(a.generation).is_none());
    }
    #[test]
    fn configuration_and_audio_are_backward_compatible() {
        assert!(Configure::parse(r#"{"type":"stop"}"#).is_err());
        assert_eq!(
            Configure::parse(r#"{"type":"configure","future":1}"#).unwrap()["future"],
            1
        );
        assert!(serde_json::from_str::<Event>(r#"{"type":"source","text":"a"}"#).is_err());
        let mut buf = vec![];
        write_frame(&mut buf, &[1, 2, 3, 4], true).unwrap();
        assert_eq!(buf, [0, 4, 0, 0, 0, 1, 2, 3, 4]);
        buf.clear();
        write_frame(&mut buf, &[1, 2, 3, 4], false).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&buf).unwrap()["pcm"],
            "AQIDBA=="
        );
        assert!(write_frame(&mut buf, &[0; 3], true).is_err());
    }
}

/// Shared settings on the GPUI wire. Adapter-specific commands stay extensible.
#[derive(Deserialize)]
#[serde(tag = "key", content = "value", rename_all = "camelCase")]
pub enum Setting {
    Backend(String),
    Speech(String),
    Input(String),
    SourceLanguage(String),
    Targets(Vec<String>),
    CaptionPresentation(String),
    TranslationPresentation(String),
    CaptionVisibleLines(i64),
    CaptionClearAfter(i64),
    CaptionGentleAnimation(bool),
    FontSize(f64),
    Typeface(String),
    DisplayMode(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus<'a> {
    pub active: bool,
    pub listening: bool,
    pub stopping: bool,
    pub busy: bool,
    pub installing: bool,
    pub online: bool,
    pub offline_only: bool,
    pub phase: &'a str,
    pub input_status: &'a str,
    pub audio_state: &'a str,
    pub notice: &'a str,
    pub error: &'a str,
    pub shutdown_complete: bool,
}
/// Peers from before the session envelope are accepted until a stamped event
/// arrives. Thereafter every event, including completion, must be contiguous.
#[derive(Default)]
pub struct WorkerStream {
    session: Option<String>,
    sequence: u64,
    elapsed: u64,
    complete: bool,
}
pub enum WorkerMessage {
    Ready,
    Caption(Event, f64),
    Status(String),
    Failed(String),
    Other,
}
impl WorkerStream {
    pub fn decode(&mut self, line: &str) -> Result<WorkerMessage, &'static str> {
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|_| "Invalid worker event.")?;
        let kind = v["type"].as_str().ok_or("Missing worker event type.")?;
        if self.complete {
            return Err("Unexpected event after worker completion.");
        }
        if self.session.is_some() || v.get("session_id").is_some() {
            let id = v["session_id"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or("Missing worker session.")?;
            let elapsed = v["elapsed_ms"]
                .as_u64()
                .ok_or("Invalid worker timestamp.")?;
            if self.session.get_or_insert_with(|| id.to_owned()) != id
                || v["sequence"] != self.sequence + 1
                || elapsed < self.elapsed
            {
                return Err("Missing worker events. Transcript may be incomplete.");
            }
            self.sequence += 1;
            self.elapsed = elapsed;
            self.complete = kind == "session_completed";
        }
        Ok(match kind {
            "ready" => WorkerMessage::Ready,
            "source" | "translation" | "speaker" | "speech_activity" => {
                let backlog = v["backlog_seconds"].as_f64().unwrap_or_default();
                let event = serde_json::from_value(v).map_err(|_| "Invalid caption event.")?;
                WorkerMessage::Caption(event, backlog)
            }
            "status" => {
                WorkerMessage::Status(v["message"].as_str().ok_or("Invalid status.")?.into())
            }
            "error" => WorkerMessage::Failed(
                v["message"]
                    .as_str()
                    .unwrap_or("Inference worker failed")
                    .into(),
            ),
            _ => WorkerMessage::Other,
        })
    }
    pub fn finished(&self) -> bool {
        self.session.is_none() || self.complete
    }
}
#[cfg(test)]
mod stream_tests {
    use super::*;
    #[test]
    fn peers_and_gaps() {
        let mut s = WorkerStream::default();
        assert!(s.decode(r#"{"type":"ready"}"#).is_ok() && s.finished());
        assert!(s.decode(r#"{"type":"source","text":"private"}"#).is_err());
        assert!(
            s.decode(r#"{"type":"ready","session_id":"a","sequence":1,"elapsed_ms":1}"#)
                .is_ok()
        );
        assert!(!s.finished());
        for v in [
            r#"{"type":"ready"}"#,
            r#"{"type":"ready","session_id":"a","sequence":3,"elapsed_ms":3}"#,
            r#"{"type":"ready","session_id":"b","sequence":2,"elapsed_ms":2}"#,
            r#"{"type":"ready","session_id":"a","sequence":2,"elapsed_ms":0}"#,
        ] {
            assert!(s.decode(v).is_err());
        }
        assert!(
            s.decode(
                r#"{"type":"session_completed","session_id":"a","sequence":2,"elapsed_ms":3}"#
            )
            .is_ok()
        );
        assert!(s.finished());
        assert!(s.decode(r#"{"type":"ready"}"#).is_err());
    }
}
