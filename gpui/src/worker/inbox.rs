//! Bounded live audio inbox with RMS speech segmentation and adaptive stream coalescing.
//!
//! Supports both the existing JSON-lines protocol (`{"type":"audio","pcm":"<base64>"}`)
//! and zero-copy binary frames (`0x00` + `u32_le` byte length + raw `f32_le` PCM).

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::BufRead,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub const SAMPLE_RATE: usize = 16_000;
pub const MAX_BACKLOG_SAMPLES: usize = 25 * SAMPLE_RATE;
const SILENCE_END_SAMPLES: usize = 12_800; // 0.8s
const MAX_UTTERANCE_SAMPLES: usize = 192_000; // 12.0s
const MAX_FRAME_SAMPLES: usize = 16_000;
const PREROLL_FRAMES: usize = 2;
const MAX_UTTERANCE_RANGES: usize = 256;

#[derive(Debug, Clone)]
pub struct StreamJob {
    pub utterance: u64,
    pub samples: Vec<f32>,
    pub is_final: bool,
}

struct QueueState {
    stream_jobs: VecDeque<StreamJob>,
    queued_samples: usize,
    closed: bool,
    error: Option<String>,
}

type AudioObserver = Arc<dyn Fn(&[f32]) + Send + Sync>;

pub struct AudioInbox {
    threshold: f32,
    dictation: bool,
    state: Mutex<QueueState>,
    queued_atomic: AtomicUsize,
    condvar: Condvar,
    frames: Mutex<SegmentationState>,
    ranges: Mutex<VecDeque<(u64, f64, f64)>>,
    observer: Option<AudioObserver>,
    on_speech_activity: Option<Arc<dyn Fn() + Send + Sync>>,
    last_activity: Mutex<Option<Instant>>,
}

struct SegmentationState {
    frames: Vec<Vec<f32>>,
    preroll: VecDeque<Vec<f32>>,
    size: usize,
    silent: usize,
    utterance: u64,
    total_samples: u64,
}

impl AudioInbox {
    pub fn new(
        threshold: f32,
        dictation: bool,
        observer: Option<AudioObserver>,
        on_speech_activity: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            threshold,
            dictation,
            state: Mutex::new(QueueState {
                stream_jobs: VecDeque::new(),
                queued_samples: 0,
                closed: false,
                error: None,
            }),
            queued_atomic: AtomicUsize::new(0),
            condvar: Condvar::new(),
            frames: Mutex::new(SegmentationState {
                frames: Vec::new(),
                preroll: VecDeque::with_capacity(PREROLL_FRAMES + 1),
                size: 0,
                silent: 0,
                utterance: 0,
                total_samples: 0,
            }),
            ranges: Mutex::new(VecDeque::with_capacity(MAX_UTTERANCE_RANGES + 1)),
            observer,
            on_speech_activity,
            last_activity: Mutex::new(None),
        }
    }

    pub fn queued_samples(&self) -> usize {
        self.queued_atomic.load(Ordering::Relaxed)
    }

    pub fn utterance_range(&self, utterance: u64) -> Option<(f64, f64)> {
        let ranges = self.ranges.lock().unwrap();
        ranges
            .iter()
            .rev()
            .find(|(id, _, _)| *id == utterance)
            .map(|(_, start, end)| (*start, *end))
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }

    pub fn feed_pcm_bytes(&self, pcm: &[u8]) -> Result<(), String> {
        if !captionflow_gpui::protocol::valid_length(pcm.len()) {
            return Err("Invalid audio frame length.".into());
        }
        let n = pcm.len() / 4;
        let mut frame = Vec::with_capacity(n);
        for chunk in pcm.as_chunks::<4>().0 {
            let v = f32::from_le_bytes(*chunk);
            if !v.is_finite() {
                return Err("Non-finite audio sample.".into());
            }
            frame.push(v);
        }
        self.feed_samples(frame)
    }

    pub fn feed_samples(&self, frame: Vec<f32>) -> Result<(), String> {
        if frame.is_empty() || frame.len() > MAX_FRAME_SAMPLES {
            return Ok(());
        }
        if let Some(observer) = &self.observer {
            observer(&frame);
        }
        let energy: f64 = frame.iter().map(|&v| (v as f64) * (v as f64)).sum();
        let rms = (energy / frame.len() as f64).sqrt() as f32;
        let voiced = rms >= self.threshold;
        if voiced && let Some(cb) = &self.on_speech_activity {
            let now = Instant::now();
            let mut last = self.last_activity.lock().unwrap();
            if last.is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(250)) {
                *last = Some(now);
                drop(last);
                cb();
            }
        }

        let (utterance, chunk, is_final) = {
            let mut seg = self.frames.lock().unwrap();
            seg.total_samples += frame.len() as u64;
            let started = seg.frames.is_empty();
            if started {
                if !voiced {
                    if seg.preroll.len() == PREROLL_FRAMES {
                        seg.preroll.pop_front();
                    }
                    seg.preroll.push_back(frame);
                    return Ok(());
                }
                seg.frames = seg.preroll.drain(..).collect();
                seg.size = seg.frames.iter().map(Vec::len).sum();
            }
            let frame_len = frame.len();
            seg.frames.push(frame);
            seg.size += frame_len;
            let current_utt = seg.utterance;
            let start_sec = (seg.total_samples - seg.size as u64) as f64 / SAMPLE_RATE as f64;
            let end_sec = seg.total_samples as f64 / SAMPLE_RATE as f64;
            {
                let mut ranges = self.ranges.lock().unwrap();
                if let Some(existing) = ranges
                    .iter_mut()
                    .rev()
                    .find(|(id, _, _)| *id == current_utt)
                {
                    existing.1 = start_sec;
                    existing.2 = end_sec;
                } else {
                    ranges.push_back((current_utt, start_sec, end_sec));
                    while ranges.len() > MAX_UTTERANCE_RANGES {
                        ranges.pop_front();
                    }
                }
            }
            seg.silent = if voiced { 0 } else { seg.silent + frame_len };
            let is_final = seg.silent >= SILENCE_END_SAMPLES || seg.size >= MAX_UTTERANCE_SAMPLES;
            let chunk = if started {
                let mut merged = Vec::with_capacity(seg.size);
                for part in &seg.frames {
                    merged.extend_from_slice(part);
                }
                merged
            } else {
                seg.frames.last().cloned().unwrap_or_default()
            };
            if is_final {
                seg.frames.clear();
                seg.size = 0;
                seg.silent = 0;
                seg.utterance += 1;
            }
            (current_utt, chunk, is_final)
        };

        self.enqueue_stream(utterance, chunk, is_final)
    }

    fn enqueue_stream(
        &self,
        utterance: u64,
        samples: Vec<f32>,
        is_final: bool,
    ) -> Result<(), String> {
        let len = samples.len();
        let mut state = self.state.lock().unwrap();
        if self.dictation {
            state = self
                .condvar
                .wait_while(state, |s| {
                    !s.closed && s.queued_samples + len > MAX_BACKLOG_SAMPLES
                })
                .unwrap();
        }
        if state.queued_samples + len > MAX_BACKLOG_SAMPLES {
            return Err("Speech recognition fell more than 25 seconds behind live audio.".into());
        }
        state.stream_jobs.push_back(StreamJob {
            utterance,
            samples,
            is_final,
        });
        state.queued_samples += len;
        self.queued_atomic
            .store(state.queued_samples, Ordering::Relaxed);
        self.condvar.notify_one();
        Ok(())
    }

    pub fn close_with_flush(&self, error: Option<String>) {
        let pending_utt = {
            let mut seg = self.frames.lock().unwrap();
            if seg.frames.is_empty() {
                None
            } else {
                let u = seg.utterance;
                seg.frames.clear();
                seg.size = 0;
                seg.silent = 0;
                seg.utterance += 1;
                Some(u)
            }
        };
        if error.is_none()
            && let Some(utt) = pending_utt
        {
            let _ = self.enqueue_stream(utt, Vec::new(), true);
        }
        let mut state = self.state.lock().unwrap();
        if error.is_some() {
            state.error = error;
        }
        state.closed = true;
        self.condvar.notify_all();
    }

    /// Read mixed JSON-lines and optional binary PCM frames (`0x00` + u32_le + f32 bytes).
    pub fn read_stream<R: BufRead>(&self, reader: &mut R) {
        let mut line = Vec::with_capacity(8192);
        let result: Result<(), String> = (|| {
            loop {
                let buf = reader
                    .fill_buf()
                    .map_err(|e| format!("Audio input read failed: {e}"))?;
                if buf.is_empty() {
                    break;
                }
                if buf[0] == 0 {
                    // Binary PCM frame: 0x00 + u32_le byte_len + raw f32_le samples
                    reader.consume(1);
                    let mut header = [0u8; 4];
                    reader
                        .read_exact(&mut header)
                        .map_err(|e| format!("Binary PCM header truncated: {e}"))?;
                    let len = u32::from_le_bytes(header) as usize;
                    if !captionflow_gpui::protocol::valid_length(len) {
                        return Err("Binary PCM frame exceeded maximum size.".into());
                    }
                    let mut pcm = vec![0u8; len];
                    reader
                        .read_exact(&mut pcm)
                        .map_err(|e| format!("Binary PCM payload truncated: {e}"))?;
                    self.feed_pcm_bytes(&pcm)?;
                } else {
                    line.clear();
                    let n = reader
                        .read_until(b'\n', &mut line)
                        .map_err(|e| format!("JSON line read failed: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim_ascii();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let request: Value = serde_json::from_slice(trimmed)
                        .map_err(|e| format!("Invalid protocol JSON: {e}"))?;
                    match request.get("type").and_then(Value::as_str) {
                        Some("audio") => {
                            let b64 = request
                                .get("pcm")
                                .and_then(Value::as_str)
                                .ok_or_else(|| "Missing pcm field".to_owned())?;
                            let pcm = STANDARD
                                .decode(b64)
                                .map_err(|e| format!("Invalid base64 audio: {e}"))?;
                            self.feed_pcm_bytes(&pcm)?;
                        }
                        Some("stop") => break,
                        _ => {}
                    }
                }
            }
            Ok(())
        })();
        self.close_with_flush(result.err());
    }

    pub fn next_stream(&self) -> Option<StreamJob> {
        let mut state = self.state.lock().unwrap();
        state = self
            .condvar
            .wait_while(state, |s| s.stream_jobs.is_empty() && !s.closed)
            .unwrap();
        let first = state.stream_jobs.pop_front()?;
        let utterance = first.utterance;
        let mut is_final = first.is_final;
        let mut samples = first.samples;
        let batch_limit = if state.queued_samples > 32_000 {
            32_000
        } else {
            6_400
        };
        while !is_final
            && state.stream_jobs.front().is_some_and(|next| {
                next.utterance == utterance && samples.len() + next.samples.len() <= batch_limit
            })
        {
            let next = state.stream_jobs.pop_front().unwrap();
            is_final = next.is_final;
            samples.extend_from_slice(&next.samples);
        }
        state.queued_samples = state.queued_samples.saturating_sub(samples.len());
        self.queued_atomic
            .store(state.queued_samples, Ordering::Relaxed);
        if self.dictation {
            self.condvar.notify_all();
        }
        Some(StreamJob {
            utterance,
            samples,
            is_final,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pcm_bytes(val: f32, count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count * 4);
        for _ in 0..count {
            out.extend_from_slice(&val.to_le_bytes());
        }
        out
    }

    #[test]
    fn segments_utterances_with_preroll_and_enforces_25s_bound() {
        let activity_hits = Arc::new(AtomicUsize::new(0));
        let bg_hits = Arc::clone(&activity_hits);
        let inbox = AudioInbox::new(
            0.008,
            false,
            None,
            Some(Arc::new(move || {
                bg_hits.fetch_add(1, Ordering::Relaxed);
            })),
        );
        let voice = pcm_bytes(0.1, 3200);
        let silence = pcm_bytes(0.0, 3200);
        inbox.feed_pcm_bytes(&silence).unwrap();
        for _ in 0..3 {
            inbox.feed_pcm_bytes(&voice).unwrap();
        }
        assert_eq!(activity_hits.load(Ordering::Relaxed), 1);
        for _ in 0..4 {
            inbox.feed_pcm_bytes(&silence).unwrap();
        }
        inbox.close_with_flush(None);
        let mut jobs = Vec::new();
        while let Some(job) = inbox.next_stream() {
            jobs.push(job);
        }
        assert!(jobs.last().unwrap().is_final);
        let total: usize = jobs.iter().map(|j| j.samples.len()).sum();
        assert_eq!(total, 8 * 3200); // 1 preroll + 3 voice + 4 silence
        assert_eq!(inbox.queued_samples(), 0);

        let full = AudioInbox::new(0.008, false, None, None);
        let small = pcm_bytes(0.1, 800);
        for _ in 0..500 {
            full.feed_pcm_bytes(&small).unwrap();
        }
        assert!(full.feed_pcm_bytes(&small).is_err());
    }

    #[test]
    fn reads_binary_pcm_frames_and_json_stop() {
        let inbox = AudioInbox::new(0.008, false, None, None);
        let voice = pcm_bytes(0.1, 1600);
        let mut wire = Vec::new();
        wire.push(0u8);
        wire.extend_from_slice(&(voice.len() as u32).to_le_bytes());
        wire.extend_from_slice(&voice);
        wire.extend_from_slice(b"{\"type\":\"stop\"}\n");
        let mut cursor = std::io::BufReader::with_capacity(2, Cursor::new(wire));
        inbox.read_stream(&mut cursor);
        assert!(inbox.error().is_none());
        let first = inbox.next_stream().unwrap();
        assert_eq!(first.samples.len(), 1600);
        assert!(first.is_final);
        assert!(inbox.next_stream().is_none());
    }
    #[test]
    fn rejects_bad_binary_frames() {
        for wire in [
            &[0, 1][..],
            &[0, 4, 0, 0, 0, 0, 0, 128, 127],
            br#"{"type":"audio","pcm":"YQ=="}"#,
            &[0, 4, 0, 0, 0, 1],
            &[0, 3, 0, 0, 0, 0, 1, 2],
            &[0, 255, 255, 255, 255],
        ] {
            let inbox = AudioInbox::new(0.008, false, None, None);
            inbox.read_stream(&mut Cursor::new(wire));
            assert!(inbox.error().is_some());
        }
    }
}
