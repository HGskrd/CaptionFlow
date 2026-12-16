use super::plan::{ExecutionPlan, Program};
use super::*;
fn spawn_worker(root: &Path, program: Program) -> Result<(Child, bool), String> {
    let (mut cmd, native) = match program {
        Program::Native(worker) => (Command::new(worker), true),
        Program::Python(python) => {
            let mut c = Command::new(python);
            c.arg("-u")
                .arg(root.join("Sources/CaptionFlow/Resources/worker/worker.py"));
            (c, false)
        }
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

pub(super) fn run_capture_session(
    state: Arc<Mutex<EngineState>>,
    root: PathBuf,
    data: PathBuf,
    mode: String,
    mut plan: ExecutionPlan,
    cancelled: Arc<AtomicBool>,
    generation: u64,
) {
    let outcome: Result<(), String> = (|| {
        let verified = plan.verify(&cancelled);
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        verified?;
        let cfg = plan.config;
        if let Some(reason) = plan.fallback {
            EngineState::log(&data, reason);
        }
        let (mut child, native) = spawn_worker(&root, plan.worker)?;
        let failed = Arc::new(AtomicBool::new(false));
        let mut worker_in = child.stdin.take().ok_or("worker stdin")?;
        let worker_out = child.stdout.take().ok_or("worker stdout")?;
        let worker_err = child.stderr.take().ok_or("worker stderr")?;

        let mut worker = Process::own(child, state.clone(), true, failed.clone());
        worker.reader(thread::spawn(move || {
            // Diagnostics may contain model prompts. Drain without persisting payloads.
            let _ = std::io::copy(&mut BufReader::new(worker_err), &mut std::io::sink());
        }));
        let reader_failed = failed.clone();
        let ready_flag = Arc::new(AtomicBool::new(false));
        let worker_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let bg_ready = Arc::clone(&ready_flag);
        let bg_error = Arc::clone(&worker_error);
        let bg_state = Arc::clone(&state);

        let read_events = move || {
            use captionflow_gpui::protocol::{WorkerMessage, WorkerStream};
            let mut stream = WorkerStream::default();
            let fail = |message: String| {
                *bg_error.lock().unwrap() = Some(message);
                reader_failed.store(true, Ordering::Release);
            };
            for line in BufReader::new(worker_out).lines() {
                let Ok(line) = line else {
                    return fail("Worker output interrupted.".into());
                };
                match stream.decode(&line) {
                    Err(message) => return fail(message.into()),
                    Ok(WorkerMessage::Failed(message)) => return fail(message),
                    Ok(WorkerMessage::Ready) => bg_ready.store(true, Ordering::SeqCst),
                    Ok(WorkerMessage::Caption(event, backlog)) => {
                        let source = matches!(event, LiveEvent::Source { .. });
                        if crate::engine::deliver(event, Some(generation)).is_some() && source {
                            let mut s = bg_state.lock().unwrap();
                            s.last_source_at = Some(Instant::now());
                            s.backlog = backlog;
                            s.dirty = true;
                        }
                    }
                    Ok(WorkerMessage::Status(msg)) => {
                        let mut s = bg_state.lock().unwrap();
                        if msg.starts_with("Translation unavailable")
                            || msg.starts_with("Translation incomplete")
                        {
                            s.error = msg.clone();
                        }
                        s.notice = msg;
                        s.dirty = true;
                    }
                    Ok(WorkerMessage::Other) => {}
                }
            }
            if !stream.finished() {
                fail(
                    "Worker stopped without confirming completion. Transcript may be incomplete."
                        .into(),
                );
            }
        };
        worker.reader(thread::spawn(read_events));

        let cfg_line = format!("{cfg}\n");
        worker_in
            .write_all(cfg_line.as_bytes())
            .and_then(|_| worker_in.flush())
            .map_err(|e| format!("Failed sending configure to worker: {e}"))?;

        let deadline = Instant::now() + supervisor::STARTUP;
        while !ready_flag.load(Ordering::SeqCst) {
            if cancelled.load(Ordering::SeqCst) {
                break;
            }
            if let Some(err) = worker_error.lock().unwrap().clone() {
                return Err(err);
            }
            if worker.finished() {
                return Err("Inference worker exited during startup.".into());
            }
            if Instant::now() >= deadline {
                return Err("Inference worker startup exceeded 180 seconds.".into());
            }
            thread::sleep(Duration::from_millis(20));
        }

        worker.ready();
        let mut audio_error = None;
        if !cancelled.load(Ordering::SeqCst) {
            let diag = data.join(format!(
                "audio-{}.json",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let mut audio_cmd = match plan.capture {
                Program::Native(native_audio) => {
                    let mut c = Command::new(native_audio);
                    c.arg("--mode")
                        .arg(&mode)
                        .arg("--diagnostic")
                        .arg(&diag)
                        .env("CAPTIONFLOW_SOURCE_ROOT", &root);
                    c
                }
                Program::Python(python) => {
                    let mut c = Command::new(python);
                    c.arg("-u")
                        .arg(root.join("portable/audio_capture.py"))
                        .arg("--mode")
                        .arg(&mode)
                        .arg("--diagnostic")
                        .arg(&diag);
                    c
                }
            };
            audio_cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            configure_hidden(&mut audio_cmd);
            let mut audio = audio_cmd
                .spawn()
                .map_err(|e| format!("Could not start audio capture helper: {e}"))?;

            let mut audio_out = audio.stdout.take().ok_or("audio stdout")?;
            let audio = Process::own(audio, state.clone(), false, failed.clone());
            let mut frame = vec![0u8; 1600 * 4];
            let mut first_frame = true;
            let mut audio_ended = false;
            while !cancelled.load(Ordering::SeqCst) {
                let mut filled = 0;
                let read = loop {
                    match audio_out.read(&mut frame[filled..]) {
                        Ok(0) if filled > 0 => {
                            break Err(std::io::Error::other("Truncated capture frame"));
                        }
                        Ok(0) => break Err(std::io::ErrorKind::UnexpectedEof.into()),
                        Ok(n) => {
                            filled += n;
                            if filled == frame.len() {
                                break Ok(());
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => break Err(e),
                    }
                };
                match read {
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
                        if captionflow_gpui::protocol::write_frame(&mut worker_in, &frame, native)
                            .is_err()
                        {
                            audio_error =
                                Some("Audio delivery failed. Transcript may be incomplete.".into());
                            break;
                        }
                    }
                    Err(error) => {
                        audio_ended = error.kind() == std::io::ErrorKind::UnexpectedEof;
                        if !audio_ended && !cancelled.load(Ordering::Acquire) {
                            audio_error = Some(format!("Could not read audio capture: {error}"));
                        }
                        break;
                    }
                }
            }
            worker.drain();
            if !audio_ended || cancelled.load(Ordering::Acquire) {
                drop(audio);
            } else {
                audio.drain();
                let status = audio.wait();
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
                                .and_then(|report| {
                                    report["failure_code"].as_str().map(str::to_owned)
                                })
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
        }
        worker.drain();
        let stop_result = worker_in
            .write_all(b"{\"type\":\"stop\"}\n")
            .and_then(|_| worker_in.flush());
        drop(worker_in);

        let drained = worker.wait();
        if let Some(err) = worker_error.lock().unwrap().clone() {
            return Err(err);
        }
        let status = drained?;
        if !status.success() {
            return Err(format!(
                "Worker exited ({status}). Transcript may be incomplete."
            ));
        }
        stop_result.map_err(|_| {
            "Worker stopped before confirming completion. Transcript may be incomplete.".to_owned()
        })?;
        if let Some(error) = audio_error {
            return Err(error);
        }
        Ok(())
    })();

    crate::engine::deliver(
        if outcome.is_err() {
            HistoryEvent::Interrupted
        } else {
            HistoryEvent::End
        },
        Some(generation),
    );
    if outcome.is_err() {
        EngineState::log(&data, "Session failed. Transcript may be incomplete.");
    }
    let mut s = state.lock().unwrap();
    s.archiving = false;
    s.activity = Activity::Idle;

    match outcome {
        Ok(()) => {
            s.notice = if cancelled.load(Ordering::SeqCst) {
                "Stopped".into()
            } else {
                "Finished".into()
            };
        }
        Err(err) => {
            s.error = err;
            s.notice = "Failed".into();
        }
    }
    s.dirty = true;
}
