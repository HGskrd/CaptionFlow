//! Native Rust portable session controller for Windows and Linux GPUI.
//!
//! Replaces the hidden PySide6/Qt6 `portable/gpui_engine.py` process with an
//! in-process Rust state machine that owns settings persistence, drives
//! `CaptionFlowWorker` over zero-copy binary PCM, and dispatches transcript
//! events directly into `crate::document::LIVE` and `crate::history::HISTORY`.

#![cfg_attr(target_os = "macos", allow(dead_code))]

use crate::{
    document::{LIVE, LiveEvent, PresentationMode},
    history::Event as HistoryEvent,
    paths,
    runtime_assets::{self, CohereModel},
};

use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DEFAULT_LANGUAGES: &[&str] = &[
    "Arabic",
    "Chinese",
    "Dutch",
    "English",
    "French",
    "German",
    "Hindi",
    "Italian",
    "Japanese",
    "Korean",
    "Polish",
    "Portuguese",
    "Russian",
    "Spanish",
    "Ukrainian",
];

use captionflow_gpui::catalog::COHERE_LANGUAGES;
const DIAR_MODEL_ID: &str = runtime_assets::DIAR_MODEL.repo;
const DIAR_MODEL_FILE: &str = runtime_assets::DIAR_MODEL.file;

const SETUP_SCRIPT: &str = r#"
import json, os, sys
from pathlib import Path
root = Path(sys.argv[1])
data = Path(sys.argv[2])
backend = sys.argv[3]
speech = sys.argv[4]
allow_network = sys.argv[5] == "1"
allow_fallback = sys.argv[6] == "1"
diar = sys.argv[7]
sys.path.insert(0, str(root / "portable"))
sys.path.insert(0, str(root / "Sources/CaptionFlow/Resources/worker"))
from common import doctor, seed_bundled_data
from runtime_assets import install
from diarization import resolve_model

def progress(msg):
    print("STATUS:" + str(msg), flush=True)

def config_path(b):
    suffix = "" if speech == "nemotron" else "-" + speech
    return data / ("configuration-" + b + suffix + ".json")

def run_for(candidate):
    cfg = install(data, candidate, progress=progress, allow_network=allow_network, speech=speech)
    if speech == "nemotron" and diar:
        resolve_model(diar, data / "models", allow_network, progress)
    doctor(cfg)
    config_path(candidate).write_text(json.dumps(cfg, indent=2), encoding="utf-8")

seed_bundled_data(data)
try:
    run_for(backend)
    print("DONE:" + backend, flush=True)
except Exception as exc:
    if allow_fallback and backend != "cpu":
        progress("Vulkan unavailable; verifying CPU mode…")
        run_for("cpu")
        print("FALLBACK:CPU", flush=True)
    else:
        print("ERROR:" + str(exc), flush=True)
        sys.exit(1)
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    Setup,
    Loading,
    Listening,
    Stopping,
}

#[derive(Clone)]
struct EngineState {
    root: PathBuf,
    data: PathBuf,
    offline_only: bool,
    cohere_only: bool,
    online: bool,
    explicit_backend: bool,
    languages: Vec<String>,
    // Persisted UI settings
    backend: String,
    speech: String,
    input: String,
    source_language: String,
    display_mode: String,
    targets: Vec<String>,
    diarization_model: String,
    typeface: String,
    font_size: f64,
    foreground: Value,
    background: Value,
    original_style: String,
    translation_style: String,
    visible_lines: i64,
    clear_after: i64,
    gentle_animation: bool,
    // Live session state
    activity: Activity,
    activity_started: Instant,
    last_source_at: Option<Instant>,
    backlog: f64,
    notice: String,
    error: String,
    archiving: bool,
    quitting: bool,
    previewed: bool,
    preview_chars: usize,
    smoke_evidence: Option<PathBuf>,
    smoke_written: bool,
    dirty: bool,
    cancelled: Arc<AtomicBool>,
    last_tick: Option<u64>,
    settings_cache: Option<(bool, bool, Value)>,
}

impl EngineState {
    fn log(data: &Path, line: &str) {
        let log_path = data.join("CaptionFlow-engine.log");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{secs}] {line}");
        }
    }
}
mod presentation;
mod settings;
pub struct PortableEngine {
    state: Arc<Mutex<EngineState>>,
    worker_thread: Mutex<Option<JoinHandle<()>>>,
}

fn find_python(root: &Path) -> Option<PathBuf> {
    if let Some(env_py) = std::env::var_os("CAPTIONFLOW_PYTHON")
        && !env_py.is_empty()
    {
        return Some(PathBuf::from(env_py));
    }
    let candidates = if cfg!(windows) {
        vec![
            root.join("python/python.exe"),
            root.join(".venv-portable/Scripts/python.exe"),
        ]
    } else {
        vec![
            root.join("python/bin/python3"),
            root.join(".venv-portable/bin/python3"),
        ]
    };
    candidates.into_iter().find(|p| p.is_file())
}

pub fn find_native_worker(root: &Path) -> Option<PathBuf> {
    find_helper(root, "Worker", "WORKER")
}
pub fn find_native_audio(root: &Path) -> Option<PathBuf> {
    if cfg!(target_os = "macos") && !cfg!(test) {
        return None;
    }
    find_helper(root, "Audio", "AUDIO")
}
fn find_helper(root: &Path, component: &str, key: &str) -> Option<PathBuf> {
    if std::env::var(format!("CAPTIONFLOW_FORCE_PYTHON_{key}")).as_deref() == Ok("1") {
        return None;
    }
    if let Some(path) = std::env::var_os(format!("CAPTIONFLOW_NATIVE_{key}"))
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(path);
    }
    let name = format!("CaptionFlow{component}{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = vec![root.join(&name)];
    if !cfg!(test) {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join(&name));
        }
        candidates.push(root.join("gpui/target/release").join(&name));
        candidates.push(root.join("gpui/target/debug").join(&name));
    }
    candidates.into_iter().find(|p| p.is_file())
}

mod plan;
mod supervisor;
use supervisor::Process;
fn configure_hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
}

impl PortableEngine {
    pub fn load(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let source_root = std::env::var_os("CAPTIONFLOW_SOURCE_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.to_path_buf());
        let data = paths::data_directory_for(Some(&source_root))
            .unwrap_or_else(|| source_root.join("portable/data"));
        let smoke_evidence = std::env::var_os("CAPTIONFLOW_SMOKE_EVIDENCE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::load_with_data(&source_root, data, smoke_evidence)
    }

    pub fn load_with_data(
        source_root: &Path,
        data: PathBuf,
        smoke_evidence: Option<PathBuf>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let source_root = source_root.to_path_buf();
        fs::create_dir_all(&data)?;
        // Ensure CaptionFlow-engine.log exists inside data directory (installer contract).
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.join("CaptionFlow-engine.log"))?;

        let cohere_only = paths::is_cohere_only(Some(&source_root));
        let offline_only = paths::is_offline_only(Some(&source_root))
            || fs::read_to_string(data.join("offline-only.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["offline_only"].as_bool())
                .unwrap_or(false);
        let consent_online = if offline_only {
            false
        } else {
            fs::read_to_string(data.join("network-consent.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["consent"].as_bool())
                .unwrap_or(false)
        };

        let languages: Vec<String> = fs::read_to_string(
            source_root.join("Sources/CaptionFlow/Resources/worker/languages.json"),
        )
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_LANGUAGES.iter().map(|s| (*s).to_owned()).collect());

        let saved_extra: Map<String, Value> =
            fs::read_to_string(data.join("gpui-preferences.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
        let saved_display: Map<String, Value> =
            fs::read_to_string(data.join("display-settings.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();

        let default_backend = if cfg!(target_os = "macos") {
            "Metal"
        } else {
            "Vulkan"
        };
        let explicit_backend = saved_extra
            .get("backend")
            .and_then(Value::as_str)
            .is_some_and(settings::valid_backend);
        let backend = saved_extra
            .get("backend")
            .and_then(Value::as_str)
            .filter(|v| settings::valid_backend(v))
            .unwrap_or(default_backend)
            .to_owned();
        let speech = saved_extra
            .get("speech")
            .and_then(Value::as_str)
            .filter(|v| settings::valid_speech(v))
            .unwrap_or("nemotron")
            .to_owned();
        let input = saved_extra
            .get("input")
            .and_then(Value::as_str)
            .filter(|v| settings::valid_input(v))
            .unwrap_or(if cfg!(target_os = "macos") {
                "microphone"
            } else {
                "mixed"
            })
            .to_owned();
        let source_language = saved_extra
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or(if cohere_only { "Auto" } else { "French" })
            .to_owned();
        let display_mode = saved_extra
            .get("displayMode")
            .and_then(Value::as_str)
            .unwrap_or("Both")
            .to_owned();
        let targets: Vec<String> = saved_extra
            .get("targets")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_else(|| vec!["English".into()]);
        let diarization_model = saved_extra
            .get("diarizationModel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let typeface = saved_extra
            .get("typeface")
            .and_then(Value::as_str)
            .unwrap_or("System")
            .to_owned();
        let font_size = saved_extra
            .get("fontSize")
            .and_then(Value::as_f64)
            .unwrap_or(54.0);
        let foreground = saved_extra
            .get("foreground")
            .cloned()
            .unwrap_or_else(|| json!({"r": 0.96, "g": 0.96, "b": 0.94, "a": 1.0}));
        let background = saved_extra
            .get("background")
            .cloned()
            .unwrap_or_else(|| json!({"r": 0.065, "g": 0.075, "b": 0.085, "a": 1.0}));

        let original_style = saved_display
            .get("original")
            .and_then(Value::as_str)
            .unwrap_or("Rolling lines")
            .to_owned();
        let translation_style = saved_display
            .get("translation")
            .and_then(Value::as_str)
            .unwrap_or("Phrase blocks")
            .to_owned();
        let visible_lines = saved_display
            .get("lines")
            .and_then(Value::as_i64)
            .unwrap_or(3)
            .clamp(2, 4);
        let clear_after = saved_display
            .get("clear_after")
            .and_then(Value::as_i64)
            .filter(|v| matches!(v, 0 | 5 | 10))
            .unwrap_or(0);
        let gentle_animation = saved_display
            .get("animation")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let notice = if offline_only {
            String::new()
        } else {
            "Ready to listen".into()
        };

        let state = Arc::new(Mutex::new(EngineState {
            root: source_root,
            data,
            offline_only,
            cohere_only,
            online: consent_online,
            explicit_backend,
            languages,
            backend: if cohere_only { "CPU".into() } else { backend },
            speech: if cohere_only {
                CohereModel::Nano.identity().into()
            } else {
                speech
            },
            input,
            source_language,
            display_mode: if cohere_only {
                "Original".into()
            } else {
                display_mode
            },
            targets: if cohere_only { vec![] } else { targets },
            diarization_model: if cohere_only {
                String::new()
            } else {
                diarization_model
            },
            typeface,
            font_size,
            foreground,
            background,
            original_style,
            translation_style,
            visible_lines,
            clear_after,
            gentle_animation,
            activity: Activity::Idle,
            activity_started: Instant::now(),
            last_source_at: None,
            backlog: 0.0,
            notice,
            error: String::new(),
            archiving: false,
            quitting: false,
            previewed: false,
            preview_chars: 0,
            smoke_evidence,
            smoke_written: false,
            dirty: true,
            cancelled: Arc::new(AtomicBool::new(false)),
            last_tick: None,
            settings_cache: None,
        }));
        let engine = Self {
            state,
            worker_thread: Mutex::new(None),
        };
        let is_smoke = engine.state.lock().unwrap().smoke_evidence.is_some()
            || std::env::var_os("CAPTIONFLOW_SMOKE_TEST").is_some_and(|v| !v.is_empty())
            || std::env::args().any(|a| a == "--smoke-test");
        if !is_smoke {
            engine.prepare_local_models();
        }
        Ok(engine)
    }

    fn prepare_local_models(&self) {
        let launch = {
            let mut s = self.state.lock().unwrap();
            if s.quitting
                || s.is_running()
                || s.config_is_current(None, None)
                || (!s.cohere_only && s.speech != "nemotron")
            {
                return;
            }
            let backend = s.backend.to_lowercase();
            let allow_fallback = !s.cohere_only && !s.explicit_backend && backend != "cpu";
            let roots = s.search_roots();
            let has_primary =
                s.cohere_only || runtime_assets::has_local_nemotron_assets(&roots, &backend, true);
            let has_cpu =
                allow_fallback && runtime_assets::has_local_nemotron_assets(&roots, "cpu", true);
            if !has_primary && !has_cpu {
                return;
            }
            let target_backend = if has_primary { backend } else { "cpu".into() };
            s.error.clear();
            s.cancelled = Arc::new(AtomicBool::new(false));
            s.activity = Activity::Setup;
            s.activity_started = Instant::now();
            s.notice = "Verifying local models…".into();
            s.dirty = true;
            setup::Setup {
                root: s.root.clone(),
                data: s.data.clone(),
                backend: target_backend,
                speech: s.speech.clone(),
                allow_network: false,
                allow_fallback: allow_fallback && has_primary,
                diar: s.diarization_model.clone(),
                cancelled: s.cancelled.clone(),
                auto: true,
            }
        };
        let state = self.state.clone();
        let handle = thread::spawn(move || run_setup_job(state, launch));
        *self.worker_thread.lock().unwrap() = Some(handle);
    }

    pub fn command(&self, value: Value) {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let mut launch_start = None;
        let mut launch_install = None;
        let mut preferences = None;
        let mut consent = None;

        {
            let mut s = self.state.lock().unwrap();
            let running = s.is_running();
            s.settings_cache = None;
            match kind {
                "shutdown" | "quit" | "stop" => {
                    s.quitting |= matches!(kind, "shutdown" | "quit");
                    if running && !s.cancelled.swap(true, Ordering::SeqCst) {
                        s.activity = Activity::Stopping;
                        s.activity_started = Instant::now();
                        s.notice = "Stopping…".into();
                    }
                    s.dirty = true;
                }
                "start" if !running => {
                    s.error.clear();
                    let frozen = s.clone();
                    drop(s);
                    let config = frozen.read_config(None, None);
                    let inventory = plan::Inventory::discover(&frozen.root);
                    s = self.state.lock().unwrap();
                    if s.is_running()
                        || s.quitting
                        || s.backend != frozen.backend
                        || s.speech != frozen.speech
                    {
                        return;
                    }
                    let Some(mut cfg) = config else {
                        s.error = if s.offline_only {
                            "Local models have not been verified yet. Click Verify local models in Settings → Models.".into()
                        } else {
                            "Download / verify models for the selected compute backend first."
                                .into()
                        };
                        s.dirty = true;
                        return;
                    };
                    let lang_code = match s.source_language.as_str() {
                        "French" => "fr",
                        "English" => "en",
                        name if CohereModel::from_identity(&s.speech).is_some() => COHERE_LANGUAGES
                            .iter()
                            .find(|(language, _)| *language == name)
                            .map_or("auto", |(_, code)| *code),
                        _ => "auto",
                    };
                    cfg["final_only"] = value["final_only"].clone();
                    cfg["profile"] = value["profile"].clone();
                    cfg["source_language"] = json!(lang_code);
                    cfg["targets"] = if s.display_mode == "Original" {
                        json!([])
                    } else {
                        json!(s.targets)
                    };
                    if cfg["translation_warning"].is_string() {
                        if s.display_mode == "Original" {
                            cfg["translation_warning"] = Value::Null;
                        }
                        cfg["targets"] = json!([]);
                    }
                    if s.speech == "nemotron" {
                        cfg["diarization_model"] = json!(s.diarization_model);
                    }
                    let plan = match inventory.resolve(cfg, s.cohere_only) {
                        Ok(plan) => plan,
                        Err(error) => {
                            s.error = error;
                            s.notice = "Failed".into();
                            s.dirty = true;
                            return;
                        }
                    };
                    s.cancelled = Arc::new(AtomicBool::new(false));
                    s.activity = Activity::Loading;
                    s.activity_started = Instant::now();
                    s.last_source_at = None;
                    s.backlog = 0.0;
                    s.archiving = true;
                    s.notice = "Loading local models…".into();
                    s.dirty = true;
                    let input_label = match s.input.as_str() {
                        "microphone" => "Microphone",
                        "system" => "System audio",
                        _ => "Microphone + call audio",
                    }
                    .to_owned();
                    let generation = crate::engine::deliver(
                        HistoryEvent::Begin {
                            targets: if s.display_mode == "Original" {
                                vec![]
                            } else {
                                s.targets.clone()
                            },
                            language: lang_code.into(),
                            source: input_label,
                            date: format!(
                                "{}",
                                SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0)
                            ),
                        },
                        None,
                    )
                    .unwrap();
                    launch_start = Some((
                        generation,
                        s.root.clone(),
                        s.data.clone(),
                        s.input.clone(),
                        plan,
                        Arc::clone(&s.cancelled),
                    ));
                }
                "install" if !running => {
                    s.error.clear();
                    s.cancelled = Arc::new(AtomicBool::new(false));
                    s.activity = Activity::Setup;
                    s.activity_started = Instant::now();
                    s.notice = if s.offline_only || !s.online {
                        "Verifying local models…".into()
                    } else {
                        "Preparing models…".into()
                    };
                    s.dirty = true;
                    launch_install = Some(setup::Setup {
                        root: s.root.clone(),
                        data: s.data.clone(),
                        backend: s.backend.to_lowercase(),
                        speech: s.speech.clone(),
                        allow_network: s.online && !s.offline_only,
                        allow_fallback: !s.explicit_backend && s.backend.to_lowercase() != "cpu",
                        diar: s.diarization_model.clone(),
                        cancelled: s.cancelled.clone(),
                        auto: false,
                    });
                }
                "privacy" => {
                    if s.offline_only {
                        s.notice = "Offline package: local-only mode is always on.".into();
                    } else {
                        s.online = !s.online;
                        if !s.online && s.activity == Activity::Setup {
                            s.cancelled.store(true, Ordering::Release);
                        }
                        consent = Some(s.clone());
                        s.notice = if s.online {
                            "Online participation enabled.".into()
                        } else {
                            "Local-only mode enabled. No internet access.".into()
                        };
                    }
                    s.dirty = true;
                }
                "dismissNotice" => {
                    s.notice.clear();
                    s.dirty = true;
                }
                "dismissError" => {
                    s.error.clear();
                    s.dirty = true;
                }
                "preview" if !running => {
                    s.previewed = true;
                    let preview_text = "Live captions, clear and easy to follow.";
                    s.preview_chars = preview_text.chars().count();
                    crate::engine::deliver(LiveEvent::PreviewBegin, None);
                    crate::engine::deliver(
                        LiveEvent::PreviewSource {
                            caption_id: "preview".into(),
                            revision: 1,
                            text: preview_text.into(),
                            final_text: true,
                        },
                        None,
                    );
                    for lang in &s.targets {
                        let sample = match lang.as_str() {
                            "French" => {
                                "Des sous-titres en direct, clairs et faciles à suivre.".to_owned()
                            }
                            "Spanish" => {
                                "Subtítulos en directo, claros y fáciles de seguir.".to_owned()
                            }
                            "German" => "Live-Untertitel, klar und leicht zu verfolgen.".to_owned(),
                            other => format!("{other} · sample translation"),
                        };
                        crate::engine::deliver(
                            LiveEvent::PreviewTranslation {
                                caption_id: "preview".into(),
                                revision: 1,
                                language: lang.clone(),
                                text: sample,
                                final_text: true,
                            },
                            None,
                        );
                    }
                    s.dirty = true;
                }
                "enableDiarization" if !running && !s.cohere_only => {
                    if s.offline_only && !s.has_local_diarization() {
                        s.notice =
                            "Choose a local speaker detection model file (.gguf) for offline use."
                                .into();
                    } else {
                        s.diarization_model = DIAR_MODEL_ID.into();
                        preferences = Some(s.clone());
                    }
                    s.dirty = true;
                }
                "clearDiarization" if !running && !s.cohere_only => {
                    s.diarization_model.clear();
                    preferences = Some(s.clone());
                    s.dirty = true;
                }
                "edit" if !running && !s.cohere_only => {
                    let key = value.get("key").and_then(Value::as_str).unwrap_or("");
                    if let Some(val) = value
                        .get("value")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        if key == "language" && val.len() <= 80 {
                            if !s.targets.iter().any(|t| t == val) {
                                s.targets.push(val.to_owned());
                                preferences = Some(s.clone());
                            }
                        } else if key == "diarizationModel" {
                            s.diarization_model = val.to_owned();
                            preferences = Some(s.clone());
                        }
                    }
                    s.dirty = true;
                }
                "set" => {
                    let Ok(setting) = serde_json::from_value(value) else {
                        return;
                    };
                    if !s.set(setting) {
                        return;
                    }
                    s.dirty = true;
                    preferences = Some(s.clone());
                }
                _ => {}
            }
        }

        if let Some(frozen) = preferences {
            frozen.save_preferences();
        }
        if let Some(frozen) = consent {
            frozen.save_consent();
        }
        if let Some((generation, root, data, mode, cfg, cancelled)) = launch_start {
            let state = Arc::clone(&self.state);
            let handle = thread::spawn(move || {
                run_capture_session(state, root, data, mode, cfg, cancelled, generation);
            });
            *self.worker_thread.lock().unwrap() = Some(handle);
        } else if let Some(job) = launch_install {
            let state = self.state.clone();
            let handle = thread::spawn(move || run_setup_job(state, job));
            *self.worker_thread.lock().unwrap() = Some(handle);
        }
    }

    pub fn poll(&self) -> Option<Value> {
        let mut s = self.state.lock().unwrap();
        let second = s.activity_started.elapsed().as_secs();
        let ticking = matches!(s.activity, Activity::Loading | Activity::Setup)
            && s.last_tick != Some(second);
        let speech_timeout = s.activity == Activity::Listening
            && s.last_source_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(8));
        if speech_timeout && s.last_tick.is_none() {
            s.dirty = true;
        }
        if s.dirty || ticking || (s.quitting && !s.smoke_written) {
            s.last_tick = if s.activity == Activity::Listening && !speech_timeout {
                None
            } else {
                Some(second)
            };
            s.dirty = false;
            let mut view = s.clone();
            drop(s);
            let result = view.snapshot();
            let mut s = self.state.lock().unwrap();
            if !s.dirty {
                s.settings_cache = view.settings_cache;
            }
            s.smoke_written |= view.smoke_written;
            Some(result)
        } else {
            None
        }
    }
}

impl Drop for PortableEngine {
    fn drop(&mut self) {
        self.command(json!({"type":"shutdown"}));
        // The supervisor owns all handles until exit. Dropping the outer thread
        // handle cannot block a window close. Normal quit polls shutdownComplete.
    }
}

mod capture;
use capture::run_capture_session;
mod setup;
use setup::run_setup_job;
#[cfg(test)]
mod tests;
