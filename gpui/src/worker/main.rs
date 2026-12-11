//! Native Rust inference worker (`CaptionFlowWorker`) for NeMo-Speech.cpp ASR,
//! Sortformer speaker diarization, and llama.cpp GGUF translation.
//!
//! Drop-in wire-compatible with `Sources/CaptionFlow/Resources/worker/worker.py`,
//! plus zero-copy binary PCM framing (`0x00` + u32_le length + f32_le samples).

mod cohere;
mod history_job;
mod inbox;
mod nemo;
#[path = "../runtime_assets.rs"]
mod runtime_assets;
mod translate;

use cohere::CohereRecognizer;
use inbox::{AudioInbox, SAMPLE_RATE};
use nemo::{LiveDiarization, NemoRecognizer};
use runtime_assets::CohereModel;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};
use translate::{LlamaConfig, LlamaTranslator, TranslationDispatcher};

const DIAR_MODEL_ID: &str = "nvidia/Nemotron-3-Diarization";
const DIAR_MODEL_FILE: &str = "Nemotron-3-Diarization.q8_0.gguf";

struct Protocol {
    writer: Mutex<ProtocolOutput>,
    session_id: String,
    started: Instant,
}

struct ProtocolOutput {
    stream: Box<dyn Write + Send>,
    sequence: u64,
}

impl Protocol {
    fn open() -> Self {
        #[cfg(unix)]
        let writer: Box<dyn Write + Send> = unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            // Redirect C stdout (fd 1) -> stderr (fd 2) so native library logs
            // can never corrupt the JSON-lines protocol channel.
            let proto_fd = libc::dup(1);
            if proto_fd >= 0 {
                libc::dup2(2, 1);
                use std::os::unix::io::FromRawFd;
                Box::new(std::fs::File::from_raw_fd(proto_fd))
            } else {
                Box::new(io::stdout())
            }
        };
        #[cfg(not(unix))]
        let writer: Box<dyn Write + Send> = Box::new(io::stdout());

        Self {
            writer: Mutex::new(ProtocolOutput {
                stream: writer,
                sequence: 0,
            }),
            session_id: format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ),
            started: Instant::now(),
        }
    }

    fn emit(&self, mut value: Value) {
        let mut output = self.writer.lock().unwrap();
        output.sequence += 1;
        value["sequence"] = json!(output.sequence);
        value["session_id"] = json!(self.session_id);
        value["elapsed_ms"] = json!(self.started.elapsed().as_millis());
        let Ok(mut line) = serde_json::to_vec(&value) else {
            return;
        };
        line.push(b'\n');
        let _ = output.stream.write_all(&line);
        let _ = output.stream.flush();
    }

    fn status(&self, message: &str) {
        self.emit(json!({"type": "status", "message": message}));
    }

    fn error(&self, message: &str) {
        self.emit(json!({"type": "error", "message": message}));
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

fn resolve_diarization_path(value: &str, cache_dir: Option<&str>) -> PathBuf {
    if value == DIAR_MODEL_ID
        && let Some(cache) = cache_dir
    {
        return expand_tilde(cache).join(DIAR_MODEL_FILE);
    }
    expand_tilde(value)
}

#[cfg(unix)]
extern "C" fn handle_termination_signal(sig: libc::c_int) {
    translate::terminate_active_child();
    unsafe { libc::_exit(128 + sig) };
}

#[cfg(unix)]
fn install_signal_handlers() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_termination_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "--probe-cohere") {
        let result = match args.as_slice() {
            [_, _, library, backend] => {
                cohere::probe(Path::new(library), &backend.to_string_lossy())
            }
            _ => Err("Expected Cohere library path and backend.".into()),
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(unix)]
    install_signal_handlers();
    let proto = Arc::new(Protocol::open());
    match run_worker(&proto) {
        Ok(()) => {
            proto.emit(json!({"type":"session_completed"}));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("CaptionFlowWorker error: {err}");
            proto.error(&err);
            ExitCode::FAILURE
        }
    }
}

fn run_worker(proto: &Arc<Protocol>) -> Result<(), String> {
    let mut reader = BufReader::new(io::stdin());

    let mut first_line = String::new();
    let n = reader
        .read_line(&mut first_line)
        .map_err(|e| format!("Failed reading configuration: {e}"))?;
    if n == 0 {
        return Err("Expected a configuration message.".into());
    }
    let mut cfg: Value = serde_json::from_str(first_line.trim())
        .map_err(|e| format!("Invalid configuration JSON: {e}"))?;
    if cfg["type"] == "translate_session" {
        return history_job::run(&cfg, proto);
    }
    if cfg.get("type").and_then(Value::as_str) != Some("configure") {
        return Err("Expected a configuration message.".into());
    }

    // Native managed runtime resolution (zero-Python first-run download & verification).
    if cfg.get("speech_model").and_then(Value::as_str) == Some(runtime_assets::NEMOTRON_MODEL.repo)
        && cfg
            .get("native_sdk")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        let cache = cfg
            .get("cache_dir")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing cache_dir for managed Nemotron runtime.".to_owned())?;
        let support_root = expand_tilde(cache)
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "Invalid cache_dir path.".to_owned())?;
        let intel = runtime_assets::platform_key() == "macos-x86_64";
        let backend = if intel {
            "cpu"
        } else if cfg!(target_os = "macos") {
            "metal"
        } else {
            "vulkan"
        };
        let has_targets = cfg
            .get("targets")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|s| !s.is_empty())));
        let selected_tx = cfg
            .get("translation_model")
            .and_then(Value::as_str)
            .unwrap_or("");
        let want_tx = has_targets && (intel || selected_tx == runtime_assets::HY_MT2_MODEL.repo);
        let diar = cfg
            .get("diarization_model")
            .and_then(Value::as_str)
            .unwrap_or("");
        let allow_network = cfg
            .get("allow_downloads")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cancelled = AtomicBool::new(false);
        let managed = runtime_assets::install_nemotron(
            &support_root,
            backend,
            false,
            diar,
            allow_network,
            &cancelled,
            &|msg| proto.status(msg),
        )?;
        for key in [
            "speech_backend",
            "native_backend",
            "native_sdk",
            "speech_model",
            "gpu",
            "nemotron_right_context",
        ] {
            cfg[key] = managed[key].clone();
        }
        if want_tx {
            cfg["translation_backend"] = managed["translation_backend"].clone();
            cfg["translation_model_type"] = managed["translation_model_type"].clone();
            runtime_assets::configure_translation(
                &mut cfg,
                &support_root,
                backend,
                allow_network,
                &cancelled,
                &|msg| proto.status(msg),
            )?;
        }
    }

    if let Some(model) = cfg["speech_model"]
        .as_str()
        .and_then(CohereModel::from_repo)
    {
        let cache = cfg["cache_dir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Missing cache_dir for Cohere Transcribe 2.")?;
        let cache = expand_tilde(cache);
        let root = cache.parent().ok_or("Invalid cache_dir path.")?;
        let backend = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "metal"
        } else {
            "cpu"
        };
        let allow_network = cfg["allow_downloads"].as_bool().unwrap_or(false);
        let cancelled = AtomicBool::new(false);
        let progress = |msg: &str| proto.status(msg);
        let managed = runtime_assets::install_cohere(
            root,
            model,
            backend,
            allow_network,
            &cancelled,
            &progress,
        )?;
        for key in [
            "speech_backend",
            "native_backend",
            "native_sdk",
            "speech_model",
            "gpu",
        ] {
            cfg[key] = managed[key].clone();
        }
        if cfg["targets"]
            .as_array()
            .is_some_and(|targets| !targets.is_empty())
        {
            cfg["translation_backend"] = managed["translation_backend"].clone();
            cfg["translation_model_type"] = managed["translation_model_type"].clone();
            runtime_assets::configure_translation(
                &mut cfg,
                root,
                backend,
                allow_network,
                &cancelled,
                &progress,
            )?;
        }
    }

    if let Some(message) = cfg["translation_warning"].as_str() {
        proto.status(message);
    }
    let native_sdk = cfg
        .get("native_sdk")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing native_sdk in configuration.".to_owned())?;
    let speech_model = cfg
        .get("speech_model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing speech_model in configuration.".to_owned())?;
    let gpu = cfg.get("gpu").and_then(Value::as_i64).unwrap_or(-1) as i32;
    let right_context = cfg
        .get("nemotron_right_context")
        .and_then(Value::as_i64)
        .unwrap_or(3) as i32;
    let default_backend = if gpu < 0 { "cpu" } else { "metal" };
    let native_backend = cfg
        .get("native_backend")
        .and_then(Value::as_str)
        .unwrap_or(default_backend)
        .to_owned();
    let source_language = cfg
        .get("source_language")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_owned();
    let silence_threshold = cfg
        .get("silence_threshold")
        .and_then(Value::as_f64)
        .unwrap_or(0.008) as f32;
    let dictation = cfg
        .get("dictation")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cache_dir = cfg.get("cache_dir").and_then(Value::as_str);

    let mut cohere = None;
    let mut nemotron = None;
    let cohere_variant = cfg["speech_backend"]
        .as_str()
        .and_then(CohereModel::from_identity);
    if let Some(variant) = cohere_variant {
        proto.status(&format!("Loading {}…", variant.label()));
        cohere = Some(CohereRecognizer::new(
            &expand_tilde(native_sdk),
            &expand_tilde(speech_model),
            &native_backend,
            &source_language,
        )?);
    } else {
        proto.status("Loading Nemotron Native…");
        nemotron = Some(NemoRecognizer::new(
            &expand_tilde(native_sdk),
            &expand_tilde(speech_model),
            gpu,
            right_context,
        )?);
    }

    let diarization = if let Some(recognizer) = &nemotron
        && let Some(diar_val) = cfg
            .get("diarization_model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        proto.status("Loading optional speaker detection model…");
        let diar_path = resolve_diarization_path(diar_val, cache_dir);
        let status_proto = Arc::clone(proto);
        let speaker_proto = Arc::clone(proto);
        match LiveDiarization::start(
            recognizer.library(),
            Path::new(&diar_path),
            gpu,
            Arc::new(move |msg| status_proto.status(msg)),
            Arc::new(move |caption_id, speaker_id| {
                speaker_proto.emit(json!({
                    "type": "speaker",
                    "caption_id": caption_id,
                    "speaker_id": speaker_id,
                }));
            }),
        ) {
            Ok(d) => Some(d),
            Err(err) => {
                proto.status(&format!(
                    "Speaker detection unavailable; captions continue: {err}"
                ));
                None
            }
        }
    } else {
        None
    };

    let mut seen_targets = HashSet::new();
    let targets: Vec<String> = cfg
        .get("targets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|t| !t.is_empty() && seen_targets.insert((*t).to_owned()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let observer = diarization.as_ref().map(|d| {
        let d = Arc::clone(d);
        Arc::new(move |frame: &[f32]| d.feed(frame)) as Arc<dyn Fn(&[f32]) + Send + Sync>
    });
    let activity_proto = Arc::clone(proto);
    let on_activity: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        activity_proto.emit(json!({"type": "speech_activity"}));
    });
    let inbox = Arc::new(AudioInbox::new(
        silence_threshold,
        dictation,
        observer,
        Some(on_activity),
    ));

    let profile = cfg
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or("Automatic");
    let translations = if !targets.is_empty() {
        let start = || -> Result<TranslationDispatcher, String> {
            let backend = cfg
                .get("translation_backend")
                .and_then(Value::as_str)
                .unwrap_or("");
            if backend != "llama" {
                return Err(format!(
                    "Native worker only supports llama translation backend (got '{backend}')."
                ));
            }
            let llama_server = cfg
                .get("llama_server")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing llama_server in configuration.".to_owned())?
                .to_owned();
            let translation_model = cfg
                .get("translation_model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing translation_model in configuration.".to_owned())?
                .to_owned();
            let translation_model_type = cfg
                .get("translation_model_type")
                .and_then(Value::as_str)
                .unwrap_or("hunyuan_v1_dense")
                .to_owned();
            let translation_threads = cfg
                .get("translation_threads")
                .and_then(Value::as_u64)
                .unwrap_or(2) as u32;
            let llama_device = cfg
                .get("llama_device")
                .and_then(Value::as_str)
                .map(str::to_owned);

            proto.status("Loading translation model…");
            let llama_cfg = LlamaConfig {
                llama_server,
                translation_model,
                translation_model_type,
                gpu,
                translation_threads,
                llama_device,
            };
            let tx_proto = Arc::clone(proto);
            let err_proto = Arc::clone(proto);
            let backlog_inbox = Arc::clone(&inbox);
            TranslationDispatcher::start(
                targets,
                cfg["final_only"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                Duration::from_millis(if profile == "Live" { 400 } else { 600 }),
                Arc::new(move || backlog_inbox.queued_samples()),
                dictation,
                Arc::new(move |msg| {
                    if dictation {
                        err_proto.error(msg)
                    } else {
                        err_proto.status(&format!(
                            "Translation unavailable. Original captions continue. {msg}"
                        ))
                    }
                }),
                move || {
                    let emit_tx = Arc::new(
                        move |revision: u64,
                              caption_id: &str,
                              language: &str,
                              text: &str,
                              is_final: bool| {
                            tx_proto.emit(json!({
                                "type": "translation",
                                "revision": revision,
                                "caption_id": caption_id,
                                "language": language,
                                "text": text,
                                "cached_tokens": 0,
                                "final": is_final,
                            }));
                        },
                    );
                    let translator = LlamaTranslator::start(&llama_cfg, emit_tx)?;
                    Ok(Box::new(translator))
                },
            )
        };
        match start() {
            Ok(tx) => Some(tx),
            Err(e) if dictation => return Err(e),
            Err(e) => {
                proto.status(&format!(
                    "Translation unavailable. Original captions continue. {e}"
                ));
                None
            }
        }
    } else {
        None
    };

    let translation_partials = !matches!(profile, "Accurate" | "Battery saver")
        && cfg
            .get("translation_partials")
            .and_then(Value::as_bool)
            .unwrap_or(native_backend != "cpu");

    let reader_inbox = Arc::clone(&inbox);
    let reader_thread = thread::spawn(move || {
        reader_inbox.read_stream(&mut reader);
    });

    proto.emit(json!({
        "type": "ready",
        "engine": match cohere_variant {
            Some(CohereModel::Nano) => "cohere_nano",
            Some(CohereModel::Full) => "cohere_full",
            None => "nemotron_native",
        },
        "backend": native_backend,
        "runtime_version": nemotron.as_ref().map_or(runtime_assets::COHERE_VERSION, |model| model.version.as_str()),
        "runtime_details": Value::Null,
        "translation_gpu_layers": translations.as_ref().and_then(|t| t.gpu_layers()),
        "streaming": cohere.is_none(),
    }));

    let mut warned = false;
    let mut revision: u64 = 0;
    let mut publish = |utterance: u64,
                       text: &str,
                       is_final: bool,
                       latency: f64,
                       audio_processed: Option<f64>|
     -> Result<(), String> {
        if dictation && !is_final {
            return Ok(());
        }
        revision += 1;
        let caption_id = utterance.to_string();
        if let Some(diar) = &diarization
            && let Some((start, end)) = inbox.utterance_range(utterance)
        {
            diar.register(&caption_id, start, end);
        }
        let backlog_seconds = inbox.queued_samples() as f64 / SAMPLE_RATE as f64;
        let mut payload = json!({
            "type": "source",
            "revision": revision,
            "caption_id": caption_id,
            "text": text,
            "language": source_language,
            "final": is_final,
            "latency": latency,
            "backlog_seconds": backlog_seconds,
            "revisable": true,
            "audio_range":inbox.utterance_range(utterance),
        });
        if let Some(processed) = audio_processed {
            payload["audio_processed_seconds"] = json!(processed);
        }
        proto.emit(payload);
        if let Some(tx) = &translations
            && (is_final || translation_partials)
            && let Err(e) = tx.submit(
                utterance,
                text.to_owned(),
                source_language.clone(),
                revision,
                is_final,
            )
        {
            if dictation {
                return Err(e);
            }
            if !warned {
                proto.status(&format!(
                    "Translation incomplete. Original captions continue. {e}"
                ));
                warned = true;
            }
        }
        Ok(())
    };

    let stream_result = if let Some(model) = &mut cohere {
        let draft_interval = if cohere_variant == Some(CohereModel::Full) {
            SAMPLE_RATE * 3
        } else {
            SAMPLE_RATE * 3 / 2
        };
        let draft_interval = match profile {
            "Live" => draft_interval / 2,
            "Battery saver" => draft_interval * 2,
            _ => draft_interval,
        };
        run_cohere(&inbox, model, draft_interval, dictation, &mut publish)
    } else if let Some(recognizer) = nemotron {
        (|| {
            let mut stream = None;
            let mut last_text = String::new();
            while let Some(job) = inbox.next_stream() {
                if stream.is_none() {
                    stream = Some(recognizer.open_stream(&source_language)?);
                    last_text.clear();
                }
                let started = Instant::now();
                let mut got_final = false;
                let results = stream.as_mut().unwrap().push(&job.samples, job.is_final)?;
                for res in results {
                    if !res.text.is_empty() && (res.text != last_text || res.is_final) {
                        last_text = res.text.clone();
                        publish(
                            job.utterance,
                            &res.text,
                            res.is_final,
                            started.elapsed().as_secs_f64(),
                            Some(res.audio_processed_seconds),
                        )?;
                        got_final |= res.is_final;
                    }
                }
                if job.is_final {
                    if !last_text.is_empty() && !got_final {
                        publish(
                            job.utterance,
                            &last_text,
                            true,
                            started.elapsed().as_secs_f64(),
                            None,
                        )?;
                    }
                    stream = None;
                }
            }
            Ok(())
        })()
    } else {
        unreachable!("one speech engine was opened")
    };

    // Ensure reader thread exits before draining sidecars.
    if stream_result.is_ok() {
        let _ = reader_thread.join();
    }
    if let Some(diar) = &diarization {
        diar.finish();
    }
    let tx_result = if let Some(tx) = &translations {
        tx.finish()
    } else {
        Ok(())
    };

    stream_result?;
    if dictation {
        tx_result?;
    }
    if let Some(err) = inbox.error() {
        return Err(err);
    }
    Ok(())
}

fn draft_stride(base: usize, backlog: usize) -> usize {
    if backlog >= SAMPLE_RATE * 2 {
        usize::MAX
    } else if backlog >= SAMPLE_RATE / 2 {
        base * 2
    } else {
        base
    }
}

fn run_cohere(
    inbox: &AudioInbox,
    model: &mut CohereRecognizer,
    draft_interval: usize,
    dictation: bool,
    publish: &mut impl FnMut(u64, &str, bool, f64, Option<f64>) -> Result<(), String>,
) -> Result<(), String> {
    const MIN_AUDIO: usize = SAMPLE_RATE / 5;
    let mut samples = Vec::new();
    let mut decoded_samples = 0;
    let mut last_text = String::new();
    while let Some(job) = inbox.next_stream() {
        samples.extend(job.samples);
        let started = Instant::now();
        if samples.len() >= MIN_AUDIO
            && (job.is_final && samples.len() > decoded_samples
                || !dictation
                    && samples.len() - decoded_samples
                        >= draft_stride(draft_interval, inbox.queued_samples()))
        {
            let text = model.transcribe(&samples)?;
            decoded_samples = samples.len();
            if !job.is_final && !text.is_empty() && text != last_text {
                publish(
                    job.utterance,
                    &text,
                    false,
                    started.elapsed().as_secs_f64(),
                    Some(decoded_samples as f64 / SAMPLE_RATE as f64),
                )?;
            }
            if !text.is_empty() {
                last_text = text;
            }
        }
        if job.is_final {
            if !last_text.is_empty() {
                publish(
                    job.utterance,
                    &last_text,
                    true,
                    started.elapsed().as_secs_f64(),
                    Some(decoded_samples as f64 / SAMPLE_RATE as f64),
                )?;
            }
            samples.clear();
            decoded_samples = 0;
            last_text.clear();
        }
    }
    Ok(())
}
