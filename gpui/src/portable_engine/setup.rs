use super::*;
pub(super) struct Setup {
    pub root: PathBuf,
    pub data: PathBuf,
    pub backend: String,
    pub speech: String,
    pub allow_network: bool,
    pub allow_fallback: bool,
    pub diar: String,
    pub cancelled: Arc<AtomicBool>,
    pub auto: bool,
}
pub(super) fn run_setup_job(state: Arc<Mutex<EngineState>>, job: Setup) {
    let Setup {
        root,
        data,
        backend,
        speech,
        allow_network,
        allow_fallback,
        diar,
        cancelled,
        auto,
    } = job;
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
                    probe_output(probe, &state, "Cohere runtime")?;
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
                    let result = probe_output(
                        runtime_assets::doctor_command(&cfg)?,
                        &state,
                        "NeMo runtime",
                    )?;
                    runtime_assets::validate_doctor(&cfg, &result)?;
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
                if cancelled.load(Ordering::Acquire) {
                    return Err("Stopped".into());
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
                .stderr(Stdio::null())
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env("PYTHONIOENCODING", "utf-8");
            configure_hidden(&mut cmd);
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Could not launch model setup: {e}"))?;

            let stdout = child.stdout.take().ok_or("setup stdout")?;
            let child = Process::own(
                child,
                state.clone(),
                false,
                Arc::new(AtomicBool::new(false)),
            );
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

            if !status.success() {
                return Err(last_error.unwrap_or_else(|| "Model setup failed.".into()));
            }
            Ok(fallback_backend)
        })()
    };

    let warning = if matches!(result, Ok(None)) {
        let path = state.lock().unwrap().config_path(None, None);
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|cfg| cfg["translation_warning"].as_str().map(str::to_owned))
    } else {
        None
    };
    let mut s = state.lock().unwrap();
    s.activity = Activity::Idle;
    s.settings_cache = None;
    if cancelled.load(Ordering::Acquire) {
        s.notice = "Stopped".into();
        s.dirty = true;
        return;
    }
    let mut preferences = None;
    match result {
        Ok(Some(fallback)) => {
            s.backend = fallback;
            preferences = Some(s.clone());
            s.notice = "Vulkan unavailable. Ready in CPU mode.".into();
        }
        Ok(None) => {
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
    drop(s);
    if let Some(frozen) = preferences {
        frozen.save_preferences();
    }
}

fn probe_output(
    mut cmd: Command,
    state: &Arc<Mutex<EngineState>>,
    name: &str,
) -> Result<Vec<u8>, String> {
    configure_hidden(&mut cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not launch {name} check: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped probe output");
    let mut process = Process::own(
        child,
        state.clone(),
        false,
        Arc::new(AtomicBool::new(false)),
    );
    process.startup_deadline();
    let (tx, rx) = std::sync::mpsc::channel();
    process.reader(thread::spawn(move || {
        let mut data = Vec::new();
        if stdout
            .by_ref()
            .take(1024 * 1024)
            .read_to_end(&mut data)
            .is_ok()
        {
            let _ = tx.send(data);
        }
    }));
    if !process.wait()?.success() {
        return Err(format!(
            "{name} verification failed. Check the selected compute backend."
        ));
    }
    rx.recv()
        .map_err(|_| format!("Missing {name} check output."))
}
