//! Native Rust/C isolated audio capture helper (`CaptionFlowAudio`).
//!
//! Links `libCaptionAudio` (SpeexDSP AEC + drift-compensated 16 kHz mono mixer)
//! and captures directly from WASAPI (Windows) or PulseAudio/PipeWire (Linux).
//! Wire contract matches `portable/audio_capture.py`:
//!   - stdout: raw 16 kHz mono f32_le PCM in 100 ms (6400-byte) blocks
//!   - diagnostic file: metrics-only JSON (no audio, transcripts, paths, or device names)

use libloading::Library;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 160; // 10 ms at 16 kHz
const LATENCY_SECS: f64 = 0.08;
const BLOCK_FRAMES: usize = 10; // 100 ms = 1600 f32 samples = 6400 bytes

mod mixer;
use mixer::*;
struct SharedCapture {
    origin: Instant,
    mixer: Mutex<AudioMixer>,
    stopped: AtomicBool,
    state: Mutex<CaptureMetrics>,
}

#[derive(Default)]
struct CaptureMetrics {
    seen: HashMap<i32, Instant>,
    ready: HashSet<i32>,
    channels: HashMap<String, u32>,
    peaks: HashMap<String, f32>,
    errors: Vec<(i32, String)>,
}

impl SharedCapture {
    fn now_secs(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    #[allow(dead_code)]
    fn record_block(&self, source: i32, samples: &[f32], channels: u32) {
        let now = self.now_secs();
        let stamp = (now - samples.len() as f64 / SAMPLE_RATE as f64).max(0.0);
        self.mixer.lock().unwrap().push(source, samples, stamp);
        let rms = if samples.is_empty() {
            0.0
        } else {
            (samples.iter().map(|&v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
        };
        let mut st = self.state.lock().unwrap();
        st.seen.insert(source, Instant::now());
        st.ready.insert(source);
        st.channels.insert(source.to_string(), channels);
        let entry = st.peaks.entry(source.to_string()).or_insert(0.0);
        if rms > *entry {
            *entry = rms;
        }
    }

    #[allow(dead_code)]
    fn mark_alive(&self, source: i32, channels: u32) {
        let mut st = self.state.lock().unwrap();
        st.seen.insert(source, Instant::now());
        st.ready.insert(source);
        st.channels.insert(source.to_string(), channels);
    }

    fn fail(&self, source: i32, code: &str) {
        self.state
            .lock()
            .unwrap()
            .errors
            .push((source, code.to_owned()));
        self.stopped.store(true, Ordering::SeqCst);
    }
}

// ---- Linux: PulseAudio / PipeWire via libpulse-simple.so.0 ----

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform_capture;

// ---- Windows: Native WASAPI capture + loopback ----

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform_capture;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod platform_capture {
    use super::*;

    pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
        shared.fail(source, "UnsupportedPlatform");
    }
}

mod diagnostic;
use diagnostic::save_report;
fn run(mode: &str, diagnostic: &Path, echo: bool) -> Result<(), String> {
    let lib_path = find_caption_audio_library()?;
    let origin = Instant::now();
    let mixer = AudioMixer::open(&lib_path, 0.25, mode, echo)?;
    let sources: Vec<i32> = match mode {
        "microphone" => vec![0],
        "system" => vec![1],
        "mixed" => vec![0, 1],
        _ => return Err(format!("Unsupported mode: {mode}")),
    };

    let shared = Arc::new(SharedCapture {
        origin,
        mixer: Mutex::new(mixer),
        stopped: AtomicBool::new(false),
        state: Mutex::new(CaptureMetrics::default()),
    });

    {
        let st = shared.state.lock().unwrap();
        let stats = shared.mixer.lock().unwrap().stats();
        save_report(
            (diagnostic, mode, echo),
            "starting",
            None,
            0.0,
            0.0,
            stats,
            &st,
        );
    }

    let mut threads = Vec::new();
    for &src in &sources {
        let bg = Arc::clone(&shared);
        threads.push(thread::spawn(move || {
            platform_capture::capture_source(bg, src);
        }));
    }

    let mut next_frame: Option<f64> = None;
    let mut pending = Vec::<u8>::with_capacity(BLOCK_FRAMES * FRAME_SAMPLES * 4);
    let mut frame_buf = [0.0f32; FRAME_SAMPLES];
    let mut last_save = Instant::now();
    let mut dsp_seconds = 0.0;
    let mut stdout = io::stdout().lock();

    let loop_result: Result<(), String> = (|| {
        while !shared.stopped.load(Ordering::Relaxed) {
            let now = shared.now_secs();
            let (max_age, all_ready) = {
                let st = shared.state.lock().unwrap();
                let all_ready = st.ready.len() == sources.len();
                let max_age = sources
                    .iter()
                    .map(|s| {
                        st.seen
                            .get(s)
                            .map(|t| t.elapsed().as_secs_f64())
                            .unwrap_or(now)
                    })
                    .fold(0.0_f64, f64::max);
                (max_age, all_ready)
            };
            if max_age > if all_ready { 3.0 } else { 10.0 } {
                return Err("capture_callback_stalled".into());
            }
            if !all_ready {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            let current = *next_frame.get_or_insert(now);
            let wait = current + LATENCY_SECS - now;
            if wait > 0.0 {
                thread::sleep(Duration::from_secs_f64(wait.min(0.02)));
                continue;
            }
            if -wait > 0.5 {
                return Err("capture_processing_backlog".into());
            }
            let t0 = Instant::now();
            shared.mixer.lock().unwrap().pull(current, &mut frame_buf);
            dsp_seconds += t0.elapsed().as_secs_f64();
            next_frame = Some(current + FRAME_SAMPLES as f64 / SAMPLE_RATE as f64);
            for sample in frame_buf {
                pending.extend_from_slice(&sample.to_le_bytes());
            }
            if pending.len() >= BLOCK_FRAMES * FRAME_SAMPLES * 4 {
                if stdout.write_all(&pending).is_err() || stdout.flush().is_err() {
                    break;
                }
                pending.clear();
            }
            if last_save.elapsed() >= Duration::from_secs(2) {
                let st = shared.state.lock().unwrap();
                let stats = shared.mixer.lock().unwrap().stats();
                save_report(
                    (diagnostic, mode, echo),
                    "capturing",
                    None,
                    shared.now_secs(),
                    dsp_seconds,
                    stats,
                    &st,
                );
                last_save = Instant::now();
            }
        }
        let errors = shared.state.lock().unwrap().errors.clone();
        if let Some((src, code)) = errors.first() {
            return Err(format!("capture_device_error_{src}_{code}"));
        }
        Ok(())
    })();

    shared.stopped.store(true, Ordering::SeqCst);
    for t in threads {
        let _ = t.join();
    }

    let st = shared.state.lock().unwrap();
    let stats = shared.mixer.lock().unwrap().stats();
    match &loop_result {
        Ok(()) => save_report(
            (diagnostic, mode, echo),
            "stopped",
            None,
            shared.now_secs(),
            dsp_seconds,
            stats,
            &st,
        ),
        Err(code) => save_report(
            (diagnostic, mode, echo),
            "failed",
            Some(code),
            shared.now_secs(),
            dsp_seconds,
            stats,
            &st,
        ),
    }
    loop_result
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = String::new();
    let mut diagnostic = PathBuf::new();
    let mut echo = true;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                mode = args[i + 1].clone();
                i += 2;
            }
            "--diagnostic" if i + 1 < args.len() => {
                diagnostic = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--no-echo" => {
                echo = false;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if mode.is_empty() || diagnostic.as_os_str().is_empty() {
        eprintln!(
            "Usage: CaptionFlowAudio --mode <microphone|system|mixed> --diagnostic <path> [--no-echo]"
        );
        return ExitCode::FAILURE;
    }
    match run(&mode, &diagnostic, echo) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !diagnostic.exists() {
                if let Some(parent) = diagnostic.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let fallback: Value = json!({
                    "schema": 1,
                    "status": "failed",
                    "failure_code": err,
                    "phase": "capture_startup",
                    "inference_streams": 1,
                });
                let _ = fs::write(&diagnostic, fallback.to_string());
            }
            eprintln!("CaptionFlowAudio: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_ffi_pushes_and_pulls_10ms_frames_when_caption_audio_is_present() {
        let Ok(lib_path) = find_caption_audio_library() else {
            assert!(
                std::env::var_os("CAPTIONFLOW_AUDIO_LIB").is_none()
                    && std::env::var_os("CI").is_none(),
                "Build the mixer with scripts/build-audio.py first"
            );
            return;
        };
        let mut mixer = AudioMixer::open(&lib_path, 0.0, "microphone", false).unwrap();
        let tone = vec![0.25f32; FRAME_SAMPLES * 4];
        mixer.push(0, &tone, 0.0);
        let mut out = [0.0f32; FRAME_SAMPLES];
        mixer.pull(0.0, &mut out);
        let stats = mixer.stats();
        assert_eq!(stats.frames, 1);
    }
}
