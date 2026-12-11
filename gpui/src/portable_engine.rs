//! Native Rust portable session controller for Windows and Linux GPUI.
//!
//! Replaces the hidden PySide6/Qt6 `portable/gpui_engine.py` process with an
//! in-process Rust state machine that owns settings persistence, drives
//! `CaptionFlowWorker` over zero-copy binary PCM, and dispatches transcript
//! events directly into `crate::document::LIVE` and `crate::history::HISTORY`.

#![cfg_attr(target_os = "macos", allow(dead_code))]

use crate::{
    document::{LIVE, LiveEvent, PresentationMode},
    history::{Event as HistoryEvent, HISTORY},
    paths,
    runtime_assets::{self, CohereModel},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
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

const COHERE_LANGUAGES: [(&str, &str); 12] = [
    ("Arabic", "ar"),
    ("Chinese", "zh"),
    ("Dutch", "nl"),
    ("German", "de"),
    ("Greek", "el"),
    ("Italian", "it"),
    ("Japanese", "ja"),
    ("Korean", "ko"),
    ("Polish", "pl"),
    ("Portuguese", "pt"),
    ("Spanish", "es"),
    ("Vietnamese", "vi"),
];

const DIAR_MODEL_ID: &str = "nvidia/Nemotron-3-Diarization";
const DIAR_MODEL_FILE: &str = "Nemotron-3-Diarization.q8_0.gguf";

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
    worker_pid: Option<u32>,
    audio_pid: Option<u32>,
    setup_pid: Option<u32>,
}

impl EngineState {
    fn log(&self, line: &str) {
        let log_path = self.data.join("CaptionFlow-engine.log");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{secs}] {line}");
        }
    }

    fn search_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.data.clone()];
        let bundled = self.root.join("portable/data");
        if bundled != self.data {
            roots.push(bundled);
        }
        roots
    }

    fn has_local_file(&self, rel: &str) -> bool {
        self.search_roots()
            .iter()
            .any(|root| root.join(rel).is_file())
    }

    fn has_local_diarization(&self) -> bool {
        self.has_local_file(&format!("models/{DIAR_MODEL_FILE}"))
    }

    fn config_path(&self, backend: Option<&str>, speech: Option<&str>) -> PathBuf {
        let b = backend.unwrap_or(&self.backend).to_lowercase();
        let s = speech.unwrap_or(&self.speech);
        let suffix = if s == "nemotron" {
            String::new()
        } else {
            format!("-{s}")
        };
        self.data.join(format!("configuration-{b}{suffix}.json"))
    }

    fn config_is_current(&self, backend: Option<&str>, speech: Option<&str>) -> bool {
        let path = self.config_path(backend, speech);
        let Ok(raw) = fs::read_to_string(&path) else {
            return false;
        };
        let Ok(Value::Object(cfg)) = serde_json::from_str::<Value>(&raw) else {
            return false;
        };
        if self.cohere_only
            && (cfg.get("speech_backend").and_then(Value::as_str)
                != Some(CohereModel::Nano.identity())
                || cfg.get("speech_model").and_then(Value::as_str).is_none()
                || cfg.get("native_sdk").and_then(Value::as_str).is_none())
        {
            return false;
        }
        if let Some(cache) = cfg.get("cache_dir").and_then(Value::as_str) {
            let expected = self.data.join("models");
            let actual_canon = Path::new(cache)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(cache));
            let expected_canon = expected.canonicalize().unwrap_or(expected);
            if actual_canon != expected_canon {
                return false;
            }
        }
        for key in ["native_sdk", "speech_model"] {
            if let Some(val) = cfg.get(key).and_then(Value::as_str)
                && !val.is_empty()
                && !Path::new(val).exists()
            {
                return false;
            }
        }
        true
    }

    fn is_running(&self) -> bool {
        self.archiving
            || matches!(
                self.activity,
                Activity::Setup | Activity::Loading | Activity::Listening | Activity::Stopping
            )
    }

    fn save_preferences(&self) {
        let extra = json!({
            "typeface": self.typeface,
            "fontSize": self.font_size,
            "displayMode": self.display_mode,
            "foreground": self.foreground,
            "background": self.background,
            "backend": self.backend,
            "speech": self.speech,
            "input": self.input,
            "source": self.source_language,
            "target": self.targets.first().cloned().unwrap_or_else(|| "Off".into()),
            "targets": self.targets,
            "diarizationModel": self.diarization_model,
        });
        let _ = fs::write(
            self.data.join("gpui-preferences.json"),
            serde_json::to_string(&extra).unwrap_or_default(),
        );
        let display = json!({
            "original": self.original_style,
            "translation": self.translation_style,
            "lines": self.visible_lines,
            "clear_after": self.clear_after,
            "animation": self.gentle_animation,
        });
        let _ = fs::write(
            self.data.join("display-settings.json"),
            serde_json::to_string(&display).unwrap_or_default(),
        );
    }

    fn save_consent(&self) {
        let payload = json!({
            "consent": self.online,
            "consent_version": 1,
        });
        let _ = fs::write(
            self.data.join("network-consent.json"),
            serde_json::to_string_pretty(&payload).unwrap_or_default() + "\n",
        );
    }

    fn maybe_write_smoke_evidence(&mut self) {
        if self.smoke_written || !self.quitting || self.is_running() {
            return;
        }
        if let Some(path) = &self.smoke_evidence {
            let original_chars = self.preview_chars.max(
                LIVE.lock()
                    .unwrap()
                    .original
                    .plain_text(PresentationMode::Transcript)
                    .chars()
                    .count(),
            );
            let evidence = json!({
                "preview": self.previewed,
                "original_characters": original_chars,
                "shutdown_received": true,
                "offline_only": self.offline_only,
                "speech": self.speech,
                "target_count": self.targets.len(),
            });
            let _ = fs::write(path, evidence.to_string());
        }
        self.smoke_written = true;
    }

    fn snapshot(&mut self) -> Value {
        let running = self.is_running();
        let elapsed = self.activity_started.elapsed().as_secs();
        let mut phase = self.notice.clone();
        if running && matches!(self.activity, Activity::Loading | Activity::Setup) {
            phase = format!("{phase} · {elapsed}s elapsed");
        } else if running && self.activity == Activity::Listening && self.backlog > 2.0 {
            phase = format!("Catching up · {:.1}s behind", self.backlog);
            if !self.cohere_only {
                phase.push_str(" · select translation Off or a faster model if this grows");
            }
        } else if running
            && self.activity == Activity::Listening
            && self
                .last_source_at
                .is_some_and(|t| t.elapsed() > Duration::from_secs(8))
        {
            phase = "Listening · waiting for speech or processing the next caption".into();
        }

        let field = |key: &str,
                     label: &str,
                     value: Value,
                     options: Vec<(&str, &str)>,
                     kind: &str,
                     disabled: bool| {
            let opts: Vec<Value> = options
                .into_iter()
                .map(|(v, l)| json!({"value": v, "label": l}))
                .collect();
            json!({
                "kind": kind,
                "key": key,
                "label": label,
                "value": value,
                "options": opts,
                "disabled": disabled,
            })
        };
        let section =
            |title: &str, fields: Vec<Value>| json!({"title": title, "fields": fields, "note": ""});

        let modes = vec![
            ("Rolling lines", "Rolling lines"),
            ("Phrase blocks", "Phrase blocks"),
            ("Transcript", "Transcript"),
        ];
        let mut style = vec![
            section(
                "Appearance",
                vec![
                    field(
                        "typeface",
                        "Typeface",
                        json!(self.typeface),
                        vec![
                            ("System", "System"),
                            ("Arial", "Arial"),
                            ("Segoe UI", "Segoe UI"),
                            ("Georgia", "Georgia"),
                        ],
                        "select",
                        false,
                    ),
                    json!({
                        "kind": "number",
                        "key": "fontSize",
                        "label": "Font size",
                        "value": self.font_size,
                        "options": [],
                        "min": 24,
                        "max": 120,
                        "step": 2,
                    }),
                ],
            ),
            section(
                "Caption display",
                vec![
                    field(
                        "captionPresentation",
                        "Original",
                        json!(self.original_style),
                        modes.clone(),
                        "select",
                        false,
                    ),
                    field(
                        "translationPresentation",
                        "Translation",
                        json!(self.translation_style),
                        modes,
                        "select",
                        false,
                    ),
                    json!({
                        "kind": "select",
                        "key": "captionVisibleLines",
                        "label": "Visible lines",
                        "value": self.visible_lines,
                        "options": [
                            {"value": 2, "label": "2"},
                            {"value": 3, "label": "3"},
                            {"value": 4, "label": "4"},
                        ],
                    }),
                    json!({
                        "kind": "select",
                        "key": "captionClearAfter",
                        "label": "Clear after silence",
                        "value": self.clear_after,
                        "options": [
                            {"value": 0, "label": "Never"},
                            {"value": 5, "label": "5 seconds"},
                            {"value": 10, "label": "10 seconds"},
                        ],
                    }),
                    field(
                        "captionGentleAnimation",
                        "Gentle animation",
                        json!(self.gentle_animation),
                        vec![],
                        "toggle",
                        false,
                    ),
                ],
            ),
        ];

        let mut input_choices = vec![
            ("mixed", "Microphone + call audio"),
            ("microphone", "Microphone"),
            ("system", "System audio"),
        ];
        if cfg!(target_os = "macos") {
            input_choices = vec![("microphone", "Microphone")];
        }

        let mut all_langs: Vec<String> = self
            .languages
            .iter()
            .chain(self.targets.iter())
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_langs.sort();
        let mut target_fields: Vec<Value> = all_langs
            .iter()
            .map(|lang| {
                field(
                    lang,
                    lang,
                    json!(self.targets.contains(lang)),
                    vec![],
                    "target",
                    running,
                )
            })
            .collect();
        target_fields.push(field(
            "language",
            "Add another language…",
            json!(""),
            vec![],
            "edit",
            running,
        ));

        let targets_summary = if self.targets.is_empty() {
            "Translation off".to_owned()
        } else {
            self.targets.join(", ")
        };
        let cohere = CohereModel::from_identity(&self.speech);
        let mut spoken_languages = vec![
            ("French", "French"),
            ("English", "English"),
            ("Auto", "Auto"),
        ];
        if cohere.is_some() {
            spoken_languages.extend(COHERE_LANGUAGES.iter().map(|(name, _)| (*name, *name)));
        }
        let source_language = if spoken_languages
            .iter()
            .any(|(name, _)| *name == self.source_language)
        {
            self.source_language.as_str()
        } else {
            "Auto"
        };
        let mut language = vec![
            section(
                "Listening",
                vec![
                    field(
                        "input",
                        "Audio",
                        json!(self.input),
                        input_choices,
                        "select",
                        running,
                    ),
                    field(
                        "sourceLanguage",
                        "Spoken language",
                        json!(source_language),
                        spoken_languages,
                        "select",
                        running,
                    ),
                ],
            ),
            section(
                "On screen",
                vec![
                    field(
                        "displayMode",
                        "Show",
                        json!(self.display_mode),
                        vec![
                            ("Original", "Original"),
                            ("Translation", "Translation"),
                            ("Both", "Both"),
                        ],
                        "select",
                        false,
                    ),
                    field(
                        "targetsSummary",
                        "Selected targets",
                        json!(targets_summary),
                        vec![],
                        "status",
                        false,
                    ),
                ],
            ),
            section("Translate into", target_fields),
        ];

        let installed = self.config_is_current(None, None);
        let installing = running && self.activity == Activity::Setup;
        let model_status = if installing {
            "Verifying…"
        } else if installed {
            "Ready"
        } else if self.offline_only {
            "Verification required"
        } else {
            "Setup required"
        };

        let mut speech_choices = vec![("nemotron", "Nemotron 3.5 · 0.6B · streaming")];
        let roots = self.search_roots();
        for model in CohereModel::ALL {
            if !self.offline_only
                || cohere == Some(model)
                || runtime_assets::has_local_cohere_assets(&roots, model)
            {
                speech_choices.push((model.identity(), model.label()));
            }
        }
        if !cfg!(target_os = "linux") && !self.offline_only {
            speech_choices.push(("phonon", "Phonon 2.5 · compact · CPU chunks"));
        }
        let backend_choices = if cfg!(target_os = "macos") {
            vec![("Metal", "Metal"), ("CPU", "CPU")]
        } else {
            vec![("Vulkan", "Vulkan"), ("CPU", "CPU")]
        };

        let mut model_fields = vec![
            field(
                "installed",
                "Models",
                json!(model_status),
                vec![],
                "status",
                false,
            ),
            field(
                "speech",
                "Speech",
                json!(self.speech),
                speech_choices,
                "select",
                running,
            ),
            field(
                "backend",
                "Compute / translation",
                json!(self.backend),
                backend_choices,
                "select",
                running,
            ),
        ];
        if !self.offline_only {
            model_fields.push(field(
                "install",
                "Download / verify models",
                json!(""),
                vec![],
                "action",
                running,
            ));
        } else if !installed {
            model_fields.push(field(
                "install",
                "Verify local models",
                json!(""),
                vec![],
                "action",
                running,
            ));
        }
        if !self.offline_only || self.has_local_diarization() {
            let diar_label = if self.offline_only {
                "Enable speaker detection"
            } else {
                "Enable speaker detection (~107 MB)"
            };
            model_fields.push(field(
                "enableDiarization",
                diar_label,
                json!(""),
                vec![],
                "action",
                running || self.speech != "nemotron" || !self.diarization_model.is_empty(),
            ));
        }
        let diar_name = Path::new(&self.diarization_model)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("None");
        model_fields.push(field(
            "diarizationModel",
            "Speaker detection model…",
            json!(diar_name),
            vec![],
            "edit",
            running || self.speech != "nemotron",
        ));
        model_fields.push(field(
            "clearDiarization",
            "Disable speaker detection",
            json!(""),
            vec![],
            "action",
            running || self.diarization_model.is_empty(),
        ));

        if self.cohere_only {
            if let Some(fields) = style[1]["fields"].as_array_mut() {
                fields.retain(|field| field["key"] != "translationPresentation");
            }
            language.truncate(1);
            model_fields
                .retain(|field| matches!(field["key"].as_str(), Some("installed" | "install")));
            model_fields.insert(
                0,
                field(
                    "speech",
                    "Speech",
                    json!("Cohere Transcribe 2 Nano"),
                    vec![],
                    "status",
                    false,
                ),
            );
        }
        let models = vec![section("Models", model_fields)];

        let preferences = json!({
            "typeface": self.typeface,
            "fontSize": self.font_size,
            "displayMode": self.display_mode,
            "foreground": self.foreground,
            "background": self.background,
            "backend": self.backend,
            "speech": self.speech,
            "input": self.input,
            "source": self.source_language,
            "target": self.targets.first().cloned().unwrap_or_else(|| "Off".into()),
            "targets": self.targets,
            "diarizationModel": self.diarization_model,
            "captionPresentation": self.original_style,
            "translationPresentation": self.translation_style,
            "captionVisibleLines": self.visible_lines,
            "captionClearAfter": self.clear_after,
            "captionGentleAnimation": self.gentle_animation,
        });

        self.maybe_write_smoke_evidence();
        let shutdown_complete = self.quitting && !running;

        json!({
            "preferences": preferences,
            "sections": [style, language, models],
            "active": running,
            "listening": running && self.activity == Activity::Listening,
            "stopping": running && self.cancelled.load(Ordering::Relaxed),
            "busy": running && self.activity == Activity::Loading,
            "installing": installing,
            "installed": installed,
            "online": self.online,
            "offlineOnly": self.offline_only,
            "phase": phase,
            "inputStatus": phase,
            "audioState": "Waiting for speech…",
            "notice": self.notice,
            "error": self.error,
            "shutdownComplete": shutdown_complete,
        })
    }
}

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
    if std::env::var("CAPTIONFLOW_FORCE_PYTHON_WORKER")
        .ok()
        .as_deref()
        == Some("1")
    {
        return None;
    }
    let name = if cfg!(windows) {
        "CaptionFlowWorker.exe"
    } else {
        "CaptionFlowWorker"
    };
    if let Ok(override_path) = std::env::var("CAPTIONFLOW_NATIVE_WORKER")
        && !override_path.is_empty()
    {
        let p = PathBuf::from(override_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates = vec![root.join(name)];
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(name));
    }
    candidates.push(root.join("gpui/target/release").join(name));
    candidates.push(root.join("gpui/target/debug").join(name));
    candidates.into_iter().find(|p| p.is_file())
}

pub fn find_native_audio(root: &Path) -> Option<PathBuf> {
    if cfg!(target_os = "macos")
        || std::env::var("CAPTIONFLOW_FORCE_PYTHON_AUDIO")
            .ok()
            .as_deref()
            == Some("1")
    {
        return None;
    }
    let name = if cfg!(windows) {
        "CaptionFlowAudio.exe"
    } else {
        "CaptionFlowAudio"
    };
    if let Ok(override_path) = std::env::var("CAPTIONFLOW_NATIVE_AUDIO")
        && !override_path.is_empty()
    {
        let p = PathBuf::from(override_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates = vec![root.join(name)];
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(name));
    }
    candidates.push(root.join("gpui/target/release").join(name));
    candidates.push(root.join("gpui/target/debug").join(name));
    candidates.into_iter().find(|p| p.is_file())
}

fn terminate_pid(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill");
        configure_hidden(&mut command);
        let _ = command
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn configure_hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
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
        let explicit_backend = saved_extra.contains_key("backend");
        let backend = saved_extra
            .get("backend")
            .and_then(Value::as_str)
            .unwrap_or(default_backend)
            .to_owned();
        let speech = saved_extra
            .get("speech")
            .and_then(Value::as_str)
            .unwrap_or("nemotron")
            .to_owned();
        let input = saved_extra
            .get("input")
            .and_then(Value::as_str)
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
            worker_pid: None,
            audio_pid: None,
            setup_pid: None,
        }));
        state
            .lock()
            .unwrap()
            .log("PortableEngine (native Rust) initialized");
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
            (
                s.root.clone(),
                s.data.clone(),
                target_backend,
                s.speech.clone(),
                false,
                allow_fallback && has_primary,
                s.diarization_model.clone(),
                Arc::clone(&s.cancelled),
                true,
            )
        };
        let state = Arc::clone(&self.state);
        let handle = thread::spawn(move || {
            run_setup_job(
                state, launch.0, launch.1, launch.2, launch.3, launch.4, launch.5, launch.6,
                launch.7, launch.8,
            );
        });
        *self.worker_thread.lock().unwrap() = Some(handle);
    }

    pub fn command(&self, value: Value) {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let mut launch_start = None;
        let mut launch_install = None;

        {
            let mut s = self.state.lock().unwrap();
            let running = s.is_running();
            match kind {
                "shutdown" | "quit" | "stop" | "finishNow" => {
                    s.quitting |= matches!(kind, "shutdown" | "quit");
                    if kind == "finishNow"
                        && let Some(pid) = s.worker_pid.take()
                    {
                        terminate_pid(pid);
                    }
                    s.cancelled.store(true, Ordering::SeqCst);
                    if running {
                        s.activity = Activity::Stopping;
                        s.activity_started = Instant::now();
                        s.notice = "Stopping…".into();
                    }
                    if let Some(pid) = s.audio_pid {
                        terminate_pid(pid);
                    }
                    if let Some(pid) = s.setup_pid {
                        terminate_pid(pid);
                    }
                    s.dirty = true;
                }
                "start" if !running => {
                    s.error.clear();
                    if !s.config_is_current(None, None) {
                        s.error = if s.offline_only {
                            "Local models have not been verified yet. Click Verify local models in Settings → Models.".into()
                        } else {
                            "Download / verify models for the selected compute backend first."
                                .into()
                        };
                        s.dirty = true;
                        return;
                    }
                    let cfg_path = s.config_path(None, None);
                    let Ok(raw) = fs::read_to_string(&cfg_path) else {
                        s.error = "Could not read saved runtime configuration.".into();
                        s.dirty = true;
                        return;
                    };
                    let Ok(mut cfg) = serde_json::from_str::<Value>(&raw) else {
                        s.error = "Saved runtime configuration is invalid JSON.".into();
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
                    if s.cohere_only {
                        cfg["allow_downloads"] = json!(false);
                    }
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
                    LIVE.lock().unwrap().receive(&LiveEvent::Begin);
                    HISTORY.lock().unwrap().receive(HistoryEvent::Begin {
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
                    });
                    launch_start = Some((
                        s.root.clone(),
                        s.data.clone(),
                        s.input.clone(),
                        cfg,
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
                    launch_install = Some((
                        s.root.clone(),
                        s.data.clone(),
                        s.backend.to_lowercase(),
                        s.speech.clone(),
                        s.online && !s.offline_only,
                        !s.explicit_backend && s.backend.to_lowercase() != "cpu",
                        s.diarization_model.clone(),
                        Arc::clone(&s.cancelled),
                    ));
                }
                "privacy" => {
                    if s.offline_only {
                        s.notice = "Offline package: local-only mode is always on.".into();
                    } else {
                        s.online = !s.online;
                        s.save_consent();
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
                    let mut live = LIVE.lock().unwrap();
                    live.receive(&LiveEvent::PreviewBegin);
                    live.receive(&LiveEvent::PreviewSource {
                        caption_id: "preview".into(),
                        revision: 1,
                        text: preview_text.into(),
                        final_text: true,
                    });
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
                        live.receive(&LiveEvent::PreviewTranslation {
                            caption_id: "preview".into(),
                            revision: 1,
                            language: lang.clone(),
                            text: sample,
                            final_text: true,
                        });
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
                        s.save_preferences();
                    }
                    s.dirty = true;
                }
                "clearDiarization" if !running && !s.cohere_only => {
                    s.diarization_model.clear();
                    s.save_preferences();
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
                                s.save_preferences();
                            }
                        } else if key == "diarizationModel" {
                            s.diarization_model = val.to_owned();
                            s.save_preferences();
                        }
                    }
                    s.dirty = true;
                }
                "set" => {
                    let key = value.get("key").and_then(Value::as_str).unwrap_or("");
                    let item = &value["value"];
                    match key {
                        "backend" if !running && !s.cohere_only => {
                            if let Some(v) = item.as_str() {
                                s.backend = v.to_owned();
                                s.explicit_backend = true;
                            }
                        }
                        "speech" if !running && !s.cohere_only => {
                            if let Some(v) = item.as_str() {
                                s.speech = v.to_owned();
                            }
                        }
                        "input" if !running => {
                            if let Some(v) = item.as_str() {
                                s.input = v.to_owned();
                            }
                        }
                        "sourceLanguage" if !running => {
                            if let Some(v) = item.as_str() {
                                s.source_language = v.to_owned();
                            }
                        }
                        "targets" if !running && !s.cohere_only => {
                            if let Some(arr) = item.as_array() {
                                let mut seen = HashSet::new();
                                let mut next = Vec::new();
                                for entry in arr {
                                    if let Some(t) = entry.as_str().map(str::trim)
                                        && !t.is_empty()
                                        && t.len() <= 80
                                        && seen.insert(t.to_owned())
                                    {
                                        next.push(t.to_owned());
                                    }
                                }
                                s.targets = next;
                            }
                        }
                        "captionPresentation" => {
                            if let Some(v) = item.as_str() {
                                s.original_style = v.to_owned();
                            }
                        }
                        "translationPresentation" if !s.cohere_only => {
                            if let Some(v) = item.as_str() {
                                s.translation_style = v.to_owned();
                            }
                        }
                        "captionVisibleLines" => {
                            if let Some(v) = item.as_i64() {
                                s.visible_lines = v.clamp(2, 4);
                            }
                        }
                        "captionClearAfter" => {
                            if let Some(v) = item.as_i64()
                                && matches!(v, 0 | 5 | 10)
                            {
                                s.clear_after = v;
                            }
                        }
                        "captionGentleAnimation" => {
                            if let Some(v) = item.as_bool() {
                                s.gentle_animation = v;
                            }
                        }
                        "fontSize" => {
                            if let Some(v) = item.as_f64() {
                                s.font_size = v.clamp(24.0, 120.0);
                            }
                        }
                        "typeface" => {
                            if let Some(v) = item.as_str()
                                && matches!(v, "System" | "Arial" | "Segoe UI" | "Georgia")
                            {
                                s.typeface = v.to_owned();
                            }
                        }
                        "displayMode" if !s.cohere_only => {
                            if let Some(v) = item.as_str()
                                && matches!(v, "Original" | "Translation" | "Both")
                            {
                                s.display_mode = v.to_owned();
                            }
                        }
                        _ => {}
                    }
                    s.save_preferences();
                    s.dirty = true;
                }
                _ => {}
            }
        }

        if let Some((root, data, mode, cfg, cancelled)) = launch_start {
            let state = Arc::clone(&self.state);
            let handle = thread::spawn(move || {
                run_capture_session(state, root, data, mode, cfg, cancelled);
            });
            *self.worker_thread.lock().unwrap() = Some(handle);
        } else if let Some((
            root,
            data,
            backend,
            speech,
            allow_network,
            allow_fallback,
            diar,
            cancelled,
        )) = launch_install
        {
            let state = Arc::clone(&self.state);
            let handle = thread::spawn(move || {
                run_setup_job(
                    state,
                    root,
                    data,
                    backend,
                    speech,
                    allow_network,
                    allow_fallback,
                    diar,
                    cancelled,
                    false,
                );
            });
            *self.worker_thread.lock().unwrap() = Some(handle);
        }
    }

    pub fn poll(&self) -> Option<Value> {
        let mut s = self.state.lock().unwrap();
        // A blocked pipe can prevent the capture thread from reaching its drain loop.
        if s.activity == Activity::Stopping
            && s.activity_started.elapsed() > Duration::from_secs(6)
            && let Some(pid) = s.worker_pid.take()
        {
            terminate_pid(pid);
        }
        let ticking = s.is_running();
        if s.dirty || ticking || (s.quitting && !s.smoke_written) {
            s.dirty = false;
            Some(s.snapshot())
        } else {
            None
        }
    }
}

impl Drop for PortableEngine {
    fn drop(&mut self) {
        let (worker_pid, audio_pid, setup_pid) = {
            let s = self.state.lock().unwrap();
            s.cancelled.store(true, Ordering::SeqCst);
            (s.worker_pid, s.audio_pid, s.setup_pid)
        };
        if let Some(pid) = audio_pid {
            terminate_pid(pid);
        }
        if let Some(pid) = worker_pid {
            terminate_pid(pid);
        }
        if let Some(pid) = setup_pid {
            terminate_pid(pid);
        }
        if let Some(handle) = self.worker_thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

fn spawn_worker(root: &Path, cfg: &Value) -> Result<(Child, bool), String> {
    let speech_backend = cfg["speech_backend"].as_str();
    let cohere = speech_backend
        .and_then(CohereModel::from_identity)
        .is_some();
    let native_speech = cohere || speech_backend == Some("nemo");
    let targets_empty = cfg
        .get("targets")
        .and_then(Value::as_array)
        .is_none_or(|a| a.is_empty());
    let is_llama = cfg.get("translation_backend").and_then(Value::as_str) == Some("llama");
    let can_native = native_speech && (targets_empty || is_llama);

    let (mut cmd, native) = if can_native && let Some(worker) = find_native_worker(root) {
        (Command::new(worker), true)
    } else if cohere {
        return Err("Cohere Transcribe 2 requires the native CaptionFlow worker.".into());
    } else {
        let python = find_python(root)
            .ok_or_else(|| "Python runtime not found for fallback speech worker.".to_owned())?;
        let mut c = Command::new(python);
        c.arg("-u")
            .arg(root.join("Sources/CaptionFlow/Resources/worker/worker.py"));
        (c, false)
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("HF_HUB_OFFLINE", "1")
        .env("HF_HUB_DISABLE_TELEMETRY", "1")
        .env("DO_NOT_TRACK", "1");
    configure_hidden(&mut cmd);
    let child = cmd
        .spawn()
        .map_err(|e| format!("Could not start inference worker: {e}"))?;
    Ok((child, native))
}

fn run_capture_session(
    state: Arc<Mutex<EngineState>>,
    root: PathBuf,
    data: PathBuf,
    mode: String,
    mut cfg: Value,
    cancelled: Arc<AtomicBool>,
) {
    let outcome: Result<(), String> = (|| {
        cfg["type"] = json!("configure");
        cfg["allow_downloads"] = json!(false);

        let (worker, native) = spawn_worker(&root, &cfg)?;
        // Early returns during startup or device selection must reap the child too.
        struct WorkerGuard(Child);
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                if !matches!(self.0.try_wait(), Ok(Some(_))) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        let mut guard = WorkerGuard(worker);
        let worker = &mut guard.0;
        state.lock().unwrap().worker_pid = Some(worker.id());
        let mut worker_in = worker.stdin.take().ok_or("worker stdin")?;
        let worker_out = worker.stdout.take().ok_or("worker stdout")?;
        let worker_err = worker.stderr.take().ok_or("worker stderr")?;

        let log_state = Arc::clone(&state);
        let err_thread = thread::spawn(move || {
            for line in BufReader::new(worker_err).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    log_state.lock().unwrap().log(&format!("worker: {line}"));
                }
            }
        });

        let ready_flag = Arc::new(AtomicBool::new(false));
        let worker_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let bg_ready = Arc::clone(&ready_flag);
        let bg_error = Arc::clone(&worker_error);
        let bg_state = Arc::clone(&state);

        let out_thread = thread::spawn(move || {
            let mut session: Option<String> = None;
            let mut sequence = 0;
            let mut complete = false;
            for line in BufReader::new(worker_out).lines().map_while(Result::ok) {
                let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(id) = ev["session_id"].as_str() {
                    sequence += 1;
                    if session.get_or_insert_with(|| id.to_string()) != id
                        || ev["sequence"] != sequence
                    {
                        *bg_error.lock().unwrap() =
                            Some("Missing worker events. Transcript may be incomplete.".into());
                        continue;
                    }
                    complete = ev["type"] == "session_completed";
                }
                match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                    "ready" => {
                        bg_ready.store(true, Ordering::SeqCst);
                    }
                    "source" | "translation" | "speaker" => {
                        if let Ok(live) = serde_json::from_value::<LiveEvent>(ev.clone()) {
                            LIVE.lock().unwrap().receive(&live);
                        }
                        if let Ok(hist) = serde_json::from_value::<HistoryEvent>(ev.clone()) {
                            HISTORY.lock().unwrap().receive(hist);
                        }
                        if ev.get("type").and_then(Value::as_str) == Some("source") {
                            let mut s = bg_state.lock().unwrap();
                            s.last_source_at = Some(Instant::now());
                            s.backlog = ev
                                .get("backlog_seconds")
                                .and_then(Value::as_f64)
                                .unwrap_or(0.0);
                            s.dirty = true;
                        }
                    }
                    "speech_activity" => {
                        LIVE.lock().unwrap().receive(&LiveEvent::SpeechActivity);
                    }
                    "status" => {
                        if let Some(msg) = ev.get("message").and_then(Value::as_str) {
                            let mut s = bg_state.lock().unwrap();
                            if msg.starts_with("Translation unavailable")
                                || msg.starts_with("Translation incomplete")
                            {
                                s.error = msg.to_owned();
                            }
                            s.notice = msg.to_owned();
                            s.dirty = true;
                        }
                    }
                    "error" => {
                        let msg = ev
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("Inference worker failed")
                            .to_owned();
                        *bg_error.lock().unwrap() = Some(msg);
                    }
                    _ => {}
                }
            }
            if session.is_some() && !complete {
                bg_error.lock().unwrap().get_or_insert_with(||"Worker stopped without confirming completion. Transcript may be incomplete.".to_string());
            }
        });

        let cfg_line = format!("{cfg}\n");
        worker_in
            .write_all(cfg_line.as_bytes())
            .and_then(|_| worker_in.flush())
            .map_err(|e| format!("Failed sending configure to worker: {e}"))?;

        let deadline = Instant::now() + Duration::from_secs(180);
        while !ready_flag.load(Ordering::SeqCst) {
            if cancelled.load(Ordering::SeqCst) {
                break;
            }
            if let Some(err) = worker_error.lock().unwrap().clone() {
                return Err(err);
            }
            if worker.try_wait().ok().flatten().is_some() {
                return Err("Inference worker exited during startup.".into());
            }
            if Instant::now() >= deadline {
                return Err("Inference worker startup exceeded 180 seconds.".into());
            }
            thread::sleep(Duration::from_millis(20));
        }

        let mut audio_error = None;
        if !cancelled.load(Ordering::SeqCst) {
            let diag = data.join(format!(
                "audio-{}.json",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let mut audio_cmd = if let Some(native_audio) = find_native_audio(&root) {
                let mut c = Command::new(native_audio);
                c.arg("--mode")
                    .arg(&mode)
                    .arg("--diagnostic")
                    .arg(&diag)
                    .env("CAPTIONFLOW_SOURCE_ROOT", &root);
                c
            } else {
                let python = find_python(&root).ok_or_else(|| {
                    "Audio capture runtime not found for live capture.".to_owned()
                })?;
                let mut c = Command::new(python);
                c.arg("-u")
                    .arg(root.join("portable/audio_capture.py"))
                    .arg("--mode")
                    .arg(&mode)
                    .arg("--diagnostic")
                    .arg(&diag);
                c
            };
            audio_cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            configure_hidden(&mut audio_cmd);
            let mut audio = audio_cmd
                .spawn()
                .map_err(|e| format!("Could not start audio capture helper: {e}"))?;
            state.lock().unwrap().audio_pid = Some(audio.id());
            let mut audio_out = audio.stdout.take().ok_or("audio stdout")?;
            let mut frame = vec![0u8; 1600 * 4];
            let mut first_frame = true;
            let mut audio_ended = false;
            while !cancelled.load(Ordering::SeqCst) {
                match audio_out.read_exact(&mut frame) {
                    Ok(()) => {
                        if first_frame {
                            let mut s = state.lock().unwrap();
                            if !cancelled.load(Ordering::SeqCst) {
                                s.activity = Activity::Listening;
                                s.activity_started = Instant::now();
                                s.notice = format!("Listening · {mode} · one transcription stream");
                                s.dirty = true;
                            }
                            first_frame = false;
                        }
                        if native {
                            let mut hdr = [0u8; 5];
                            hdr[0] = 0;
                            hdr[1..5].copy_from_slice(&(frame.len() as u32).to_le_bytes());
                            if worker_in.write_all(&hdr).is_err()
                                || worker_in.write_all(&frame).is_err()
                                || worker_in.flush().is_err()
                            {
                                audio_error = Some(
                                    "Audio delivery failed. Transcript may be incomplete.".into(),
                                );
                                break;
                            }
                        } else {
                            let line = format!(
                                "{}\n",
                                json!({"type": "audio", "pcm": STANDARD.encode(&frame)})
                            );
                            if worker_in.write_all(line.as_bytes()).is_err()
                                || worker_in.flush().is_err()
                            {
                                audio_error = Some(
                                    "Audio delivery failed. Transcript may be incomplete.".into(),
                                );
                                break;
                            }
                        }
                    }
                    Err(error) => {
                        audio_ended = error.kind() == std::io::ErrorKind::UnexpectedEof;
                        if !audio_ended {
                            audio_error = Some(format!("Could not read audio capture: {error}"));
                        }
                        break;
                    }
                }
            }
            if !audio_ended || cancelled.load(Ordering::SeqCst) {
                let _ = audio.kill();
            }
            let status = audio.wait();
            state.lock().unwrap().audio_pid = None;
            if audio_ended && !cancelled.load(Ordering::SeqCst) {
                match status {
                    Ok(status) if status.success() && first_frame => {
                        audio_error =
                            Some("Audio capture ended before receiving audio.".to_owned());
                    }
                    Ok(status) if !status.success() => {
                        let detail = fs::read_to_string(&diag)
                            .ok()
                            .and_then(|report| serde_json::from_str::<Value>(&report).ok())
                            .and_then(|report| report["failure_code"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| status.to_string());
                        audio_error = Some(format!("Audio capture failed ({mode}): {detail}"));
                    }
                    Err(error) => {
                        audio_error = Some(format!("Could not wait for audio capture: {error}"))
                    }
                    _ => {}
                }
            }
        }

        let stop_result = worker_in
            .write_all(b"{\"type\":\"stop\"}\n")
            .and_then(|_| worker_in.flush());
        drop(worker_in);

        let drain_deadline = Instant::now() + Duration::from_secs(5);
        let drained = loop {
            match worker.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(status)) => {
                    break Err(format!(
                        "Worker exited ({status}). Transcript may be incomplete."
                    ));
                }
                Ok(None) if Instant::now() < drain_deadline => {
                    thread::sleep(Duration::from_millis(25))
                }
                _ => {
                    let _ = worker.kill();
                    let _ = worker.wait();
                    break Err("Processing interrupted. Transcript may be incomplete.".to_owned());
                }
            }
        };
        state.lock().unwrap().worker_pid = None;
        let _ = out_thread.join();
        let _ = err_thread.join();

        if let Some(err) = worker_error.lock().unwrap().clone() {
            return Err(err);
        }
        drained?;
        stop_result.map_err(|_| {
            "Worker stopped before confirming completion. Transcript may be incomplete.".to_owned()
        })?;
        if let Some(error) = audio_error {
            return Err(error);
        }
        Ok(())
    })();

    HISTORY.lock().unwrap().receive(if outcome.is_err() {
        HistoryEvent::Interrupted
    } else {
        HistoryEvent::End
    });
    let mut s = state.lock().unwrap();
    s.archiving = false;
    s.activity = Activity::Idle;
    s.worker_pid = None;
    s.audio_pid = None;
    match outcome {
        Ok(()) => {
            s.notice = if cancelled.load(Ordering::SeqCst) {
                "Stopped".into()
            } else {
                "Finished".into()
            };
        }
        Err(err) => {
            s.log(&err);
            s.error = err;
            s.notice = "Failed".into();
        }
    }
    s.dirty = true;
}

#[allow(clippy::too_many_arguments)]
fn run_setup_job(
    state: Arc<Mutex<EngineState>>,
    root: PathBuf,
    data: PathBuf,
    backend: String,
    speech: String,
    allow_network: bool,
    allow_fallback: bool,
    diar: String,
    cancelled: Arc<AtomicBool>,
    auto: bool,
) {
    let cohere = CohereModel::from_identity(&speech);
    let cohere_only = state.lock().unwrap().cohere_only;
    let result: Result<Option<String>, String> = if speech == "nemotron" || cohere.is_some() {
        // Pure-Rust native runtime & model verification/installation (zero Python).
        (|| {
            let bundled_data = root.join("portable/data");
            let asset_root = if cohere_only {
                bundled_data.as_path()
            } else {
                runtime_assets::seed_bundled_data(&root, &data);
                data.as_path()
            };
            let progress_state = Arc::clone(&state);
            let progress = move |msg: &str| {
                let mut s = progress_state.lock().unwrap();
                s.notice = msg.to_owned();
                s.dirty = true;
            };
            let run_for = |candidate: &str| -> Result<(), String> {
                let mut cfg = if let Some(model) = cohere {
                    let mut cfg = runtime_assets::install_cohere(
                        asset_root,
                        model,
                        candidate,
                        allow_network && !cohere_only,
                        &cancelled,
                        &progress,
                    )?;
                    cfg["cache_dir"] = json!(data.join("models"));
                    let worker =
                        find_native_worker(&root).ok_or("Missing native CaptionFlow worker.")?;
                    let library = cfg["native_sdk"]
                        .as_str()
                        .ok_or("Missing Cohere runtime library.")?;
                    #[cfg(windows)]
                    if !cohere_only && let Some(directory) = Path::new(library).parent() {
                        runtime_assets::seed_windows_crt(&root.join("python"), directory);
                    }
                    progress("Checking Cohere compute backend…");
                    let mut probe = Command::new(worker);
                    probe.args(["--probe-cohere", library, candidate]);
                    configure_hidden(&mut probe);
                    let probe = probe
                        .output()
                        .map_err(|error| format!("Could not verify Cohere runtime: {error}"))?;
                    if !probe.status.success() {
                        return Err(format!(
                            "Cohere runtime verification failed: {}",
                            String::from_utf8_lossy(&probe.stderr).trim()
                        ));
                    }
                    cfg
                } else {
                    let cfg = runtime_assets::install_nemotron(
                        &data,
                        candidate,
                        false,
                        &diar,
                        allow_network,
                        &cancelled,
                        &progress,
                    )?;
                    runtime_assets::doctor(&cfg)?;
                    cfg
                };
                if !cohere_only {
                    runtime_assets::configure_translation(
                        &mut cfg,
                        &data,
                        candidate,
                        allow_network,
                        &cancelled,
                        &progress,
                    )?;
                    #[cfg(windows)]
                    if cohere.is_some()
                        && let Some(directory) = cfg["llama_server"]
                            .as_str()
                            .and_then(|v| Path::new(v).parent())
                    {
                        runtime_assets::seed_windows_crt(&root.join("python"), directory);
                    }
                }
                let dest = state
                    .lock()
                    .unwrap()
                    .config_path(Some(candidate), Some(&speech));
                fs::write(
                    dest,
                    serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            };
            match run_for(&backend) {
                Ok(()) => Ok(None),
                Err(err) => {
                    if allow_fallback && backend != "cpu" && !cancelled.load(Ordering::Relaxed) {
                        progress("Vulkan unavailable; verifying CPU mode…");
                        run_for("cpu")?;
                        Ok(Some("CPU".to_owned()))
                    } else {
                        Err(err)
                    }
                }
            }
        })()
    } else {
        // Phonon CPU model setup still uses Python's small_models helper.
        (|| {
            let python = find_python(&root).ok_or_else(|| {
                "Python setup runtime not found for model installation.".to_owned()
            })?;
            let mut cmd = Command::new(python);
            cmd.arg("-u")
                .arg("-c")
                .arg(SETUP_SCRIPT)
                .arg(&root)
                .arg(&data)
                .arg(&backend)
                .arg(&speech)
                .arg(if allow_network { "1" } else { "0" })
                .arg(if allow_fallback { "1" } else { "0" })
                .arg(&diar)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env("PYTHONIOENCODING", "utf-8");
            configure_hidden(&mut cmd);
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Could not launch model setup: {e}"))?;
            state.lock().unwrap().setup_pid = Some(child.id());
            let stdout = child.stdout.take().ok_or("setup stdout")?;
            let mut fallback_backend = None;
            let mut last_error = None;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(msg) = line.strip_prefix("STATUS:") {
                    let mut s = state.lock().unwrap();
                    s.notice = msg.to_owned();
                    s.dirty = true;
                } else if let Some(b) = line.strip_prefix("FALLBACK:") {
                    fallback_backend = Some(b.to_owned());
                } else if let Some(err) = line.strip_prefix("ERROR:") {
                    last_error = Some(err.to_owned());
                }
            }
            let status = child
                .wait()
                .map_err(|e| format!("Setup wait failed: {e}"))?;
            state.lock().unwrap().setup_pid = None;
            if !status.success() {
                return Err(last_error.unwrap_or_else(|| "Model setup failed.".into()));
            }
            Ok(fallback_backend)
        })()
    };

    let mut s = state.lock().unwrap();
    s.setup_pid = None;
    s.activity = Activity::Idle;
    match result {
        Ok(Some(fallback)) => {
            s.backend = fallback;
            s.save_preferences();
            s.notice = "Vulkan unavailable; ready in CPU mode.".into();
        }
        Ok(None) => {
            let warning = fs::read_to_string(s.config_path(None, None))
                .ok()
                .and_then(|bytes| serde_json::from_str::<Value>(&bytes).ok())
                .and_then(|cfg| cfg["translation_warning"].as_str().map(str::to_owned));
            s.notice = if let Some(message) = warning {
                message
            } else if auto {
                String::new()
            } else {
                "Models and runtime are ready".into()
            };
        }
        Err(err) => {
            if !s.cancelled.load(Ordering::SeqCst) {
                s.error = err;
            } else {
                s.notice = "Stopped".into();
            }
        }
    }
    s.dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "captionflow-portable-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn portable_engine_handles_settings_preview_and_smoke_shutdown() {
        let _guard = LIVE_TEST_LOCK.lock().unwrap();
        let root = temp_dir("smoke");
        let data = root.join("portable/data");
        fs::create_dir_all(&data).unwrap();
        let evidence = root.join("smoke.json");

        let engine =
            PortableEngine::load_with_data(&root, data.clone(), Some(evidence.clone())).unwrap();
        assert!(data.join("CaptionFlow-engine.log").is_file());

        let initial = engine.poll().unwrap();
        assert_eq!(initial["active"], false);
        assert_eq!(initial["shutdownComplete"], false);

        let speech = initial["sections"][2][0]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["key"] == "speech")
            .unwrap();
        let models = speech["options"].as_array().unwrap();
        for model in CohereModel::ALL {
            assert!(
                models
                    .iter()
                    .any(|option| option["value"] == model.identity())
            );
        }
        engine.command(
            json!({"type": "set", "key": "speech", "value": CohereModel::Full.identity()}),
        );

        engine.command(json!({"type": "set", "key": "fontSize", "value": 64}));
        engine.command(json!({"type": "set", "key": "targets", "value": ["French", "German"]}));
        let updated = engine.poll().unwrap();
        assert_eq!(
            updated["preferences"]["speech"],
            CohereModel::Full.identity()
        );
        assert_eq!(updated["preferences"]["fontSize"], 64.0);
        assert_eq!(
            updated["preferences"]["targets"],
            json!(["French", "German"])
        );

        engine.command(json!({"type": "preview"}));
        let _ = engine.poll().unwrap();

        engine.command(json!({"type": "shutdown"}));
        let done = engine.poll().unwrap();
        assert_eq!(done["shutdownComplete"], true);

        let written: Value = serde_json::from_str(&fs::read_to_string(&evidence).unwrap()).unwrap();
        assert_eq!(written["preview"], true);
        assert_eq!(written["shutdown_received"], true);
        assert!(written["original_characters"].as_u64().unwrap() > 10);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cohere_edition_ignores_saved_translation_and_download_settings() {
        let _guard = LIVE_TEST_LOCK.lock().unwrap();
        let root = temp_dir("cohere-offline");
        let bundled = root.join("portable/data");
        fs::create_dir_all(&bundled).unwrap();
        fs::write(
            bundled.join("offline-only.json"),
            r#"{"offline_only":true,"cohere_only":true}"#,
        )
        .unwrap();
        let data = root.join("user");
        fs::create_dir_all(&data).unwrap();
        fs::write(
            data.join("gpui-preferences.json"),
            r#"{"speech":"nemotron","backend":"Vulkan","displayMode":"Both","targets":["French"]}"#,
        )
        .unwrap();
        let engine =
            PortableEngine::load_with_data(&root, data.clone(), Some(root.join("smoke.json")))
                .unwrap();
        engine.command(json!({"type":"set","key":"targets","value":["German"]}));
        engine.command(json!({"type":"set","key":"displayMode","value":"Both"}));
        engine.command(json!({"type":"privacy"}));
        let snapshot = engine.poll().unwrap();
        assert_eq!(snapshot["offlineOnly"], true);
        assert_eq!(snapshot["online"], false);
        assert_eq!(
            snapshot["preferences"]["speech"],
            CohereModel::Nano.identity()
        );
        assert_eq!(snapshot["preferences"]["backend"], "CPU");
        assert_eq!(snapshot["preferences"]["displayMode"], "Original");
        assert_eq!(snapshot["preferences"]["targets"], json!([]));
        assert_eq!(snapshot["sections"][1].as_array().unwrap().len(), 1);
        assert!(
            !snapshot["sections"]
                .to_string()
                .contains("translationPresentation")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portable_engine_validates_saved_runtime_configuration() {
        let root = temp_dir("cfg");
        let data = root.join("portable/data");
        let models = data.join("models");
        let sdk = data.join("runtimes/nemo");
        fs::create_dir_all(&models).unwrap();
        fs::create_dir_all(&sdk).unwrap();
        let speech = models.join("nemotron.gguf");
        fs::write(&speech, b"gguf").unwrap();

        let engine = PortableEngine::load_with_data(&root, data.clone(), None).unwrap();
        let snap = engine.poll().unwrap();
        assert_eq!(snap["installed"], false);

        let backend = snap["preferences"]["backend"]
            .as_str()
            .unwrap()
            .to_lowercase();
        let cfg = json!({
            "cache_dir": models,
            "native_sdk": sdk,
            "speech_model": speech,
        });
        fs::write(
            data.join(format!("configuration-{backend}.json")),
            cfg.to_string(),
        )
        .unwrap();
        engine.command(json!({"type": "dismissNotice"}));
        let snap2 = engine.poll().unwrap();
        assert_eq!(snap2["installed"], true);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn portable_engine_streams_binary_pcm_to_native_worker_and_updates_live_document() {
        let _guard = LIVE_TEST_LOCK.lock().unwrap();
        use std::os::unix::fs::PermissionsExt;

        let root = temp_dir("live");
        let data = root.join("portable/data");
        let models = data.join("models");
        let sdk = data.join("runtimes/nemo");
        fs::create_dir_all(&models).unwrap();
        fs::create_dir_all(&sdk).unwrap();
        fs::create_dir_all(root.join("python/bin")).unwrap();
        let speech = models.join("nemotron.gguf");
        fs::write(&speech, b"gguf").unwrap();

        // Point python/bin/python3 to system python3 so the test needs no venv.
        let sys_py = ["/usr/bin/python3", "/opt/homebrew/bin/python3"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("python3 available");
        std::os::unix::fs::symlink(sys_py, root.join("python/bin/python3")).unwrap();

        // Mock audio_capture.py emitting 3 x 100ms raw f32 PCM frames (6400 bytes each).
        fs::write(
            root.join("portable/audio_capture.py"),
            "import sys\nsys.stdout.buffer.write(b'\\x00' * (6400 * 3))\nsys.stdout.buffer.flush()\n",
        )
        .unwrap();

        // Mock native CaptionFlowWorker reading configure + 3 binary PCM frames + stop.
        let mock_worker = root.join("CaptionFlowWorker");
        let worker_script = format!("#!{sys_py}\n")
            + r#"import json, struct, sys
cfg = json.loads(sys.stdin.buffer.readline().decode())
assert cfg["type"] == "configure" and cfg["speech_backend"] == "nemo"
sys.stdout.buffer.write(b'{"type":"ready","engine":"nemotron_native"}\n')
sys.stdout.buffer.flush()
frames = 0
while True:
    b = sys.stdin.buffer.read(1)
    if not b:
        break
    if b == b"\x00":
        n = struct.unpack("<I", sys.stdin.buffer.read(4))[0]
        assert len(sys.stdin.buffer.read(n)) == 6400
        frames += 1
    else:
        rest = b + sys.stdin.buffer.readline()
        if json.loads(rest.decode()).get("type") == "stop":
            break
sys.stdout.buffer.write((json.dumps({"type":"source","revision":1,"caption_id":"0","text":f"native frames {frames}","final":True,"backlog_seconds":0.0}) + "\n").encode())
sys.stdout.buffer.flush()
"#;
        fs::write(&mock_worker, &worker_script).unwrap();
        let mut perms = fs::metadata(&mock_worker).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_worker, perms).unwrap();

        let engine = PortableEngine::load_with_data(&root, data.clone(), None).unwrap();
        let snap = engine.poll().unwrap();
        let backend = snap["preferences"]["backend"]
            .as_str()
            .unwrap()
            .to_lowercase();
        let cfg = json!({
            "speech_backend": "nemo",
            "cache_dir": models,
            "native_sdk": sdk,
            "speech_model": speech,
            "targets": [],
        });
        fs::write(
            data.join(format!("configuration-{backend}.json")),
            cfg.to_string(),
        )
        .unwrap();
        engine.command(json!({"type": "set", "key": "displayMode", "value": "Original"}));
        engine.command(json!({"type": "start"}));

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut final_snap = None;
        while Instant::now() < deadline {
            if let Some(s) = engine.poll()
                && s["active"] == false
            {
                final_snap = Some(s);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let s = final_snap.expect("PortableEngine live session did not finish cleanly");
        assert_eq!(s["error"], "", "Unexpected portable engine error: {s}");
        assert_eq!(
            s["notice"], "Finished",
            "Unexpected portable engine state: {s}"
        );
        let text = LIVE
            .lock()
            .unwrap()
            .original
            .plain_text(PresentationMode::Transcript);
        assert!(
            text.contains("native frames 3"),
            "Expected live document to receive worker output, got: {text:?}"
        );

        // A worker can exit unsuccessfully without emitting a protocol error.
        fs::write(&mock_worker, format!("{worker_script}\nsys.exit(17)\n")).unwrap();
        engine.command(json!({"type":"start"}));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "Failed worker was not reaped");
            if let Some(snapshot) = engine.poll()
                && snapshot["active"] == false
            {
                assert_eq!(snapshot["notice"], "Failed");
                assert!(snapshot["error"].as_str().unwrap().contains("incomplete"));
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let _ = fs::remove_dir_all(&root);
    }
}
