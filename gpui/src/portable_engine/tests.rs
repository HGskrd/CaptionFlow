use super::*;

static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn temp_dir(label: &str) -> PathBuf {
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
    engine.command(json!({"type": "set", "key": "speech", "value": CohereModel::Full.identity()}));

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
        PortableEngine::load_with_data(&root, data.clone(), Some(root.join("smoke.json"))).unwrap();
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

#[test]
fn reaps_helpers_on_startup_failure_blocked_write_and_restarts() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap();
    let root = temp_dir("lifecycle");
    let data = root.join("portable/data");
    fs::create_dir_all(data.join("models")).unwrap();
    let helper = |name: &str| root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let worker = helper("CaptionFlowWorker");
    let audio = helper("CaptionFlowAudio");
    if let Some(binary) = std::env::var_os("CAPTIONFLOW_TEST_HELPER") {
        // Cross-built runners may have a native fixture but no target compiler.
        fs::copy(binary, &worker).unwrap();
    } else {
        assert!(
            Command::new("rustc")
                .arg("--edition=2024")
                .arg("../scripts/fixtures/session_helper.rs")
                .arg("-o")
                .arg(&worker)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::copy(&worker, &audio).unwrap();
    let engine =
        PortableEngine::load_with_data(&root, data.clone(), Some(root.join("smoke"))).unwrap();
    let snap = engine.poll().unwrap();
    let backend = snap["preferences"]["backend"]
        .as_str()
        .unwrap()
        .to_lowercase();
    let cfg = json!({"speech_backend":"nemo","cache_dir":data.join("models"),"speech_model":&worker,"native_sdk":&root,"targets":[]});
    fs::write(
        data.join(format!("configuration-{backend}.json")),
        cfg.to_string(),
    )
    .unwrap();
    engine.command(json!({"type":"set","key":"displayMode","value":"Original"}));
    for mode in [
        "error",
        "silent",
        "blocked",
        "missing",
        "no-ack",
        "truncated",
    ]
    .into_iter()
    .map(String::from)
    .chain((0..100).map(|i| format!("cycle{i}")))
    {
        fs::write(root.join("scenario"), &mode).unwrap();
        for name in ["audio.pid", "worker.pid"] {
            let _ = fs::remove_file(root.join(name));
        }
        if mode == "missing" {
            fs::rename(&audio, root.join("disabled")).unwrap();
        }
        engine.command(json!({"type":"start"}));
        let started = Instant::now();
        let mut stopped = false;
        loop {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "stuck in {mode}"
            );
            let activity = engine.state.lock().unwrap().activity;
            if activity == Activity::Idle {
                break;
            }
            if !stopped
                && ((mode == "silent" && root.join("worker.pid").exists())
                    || (mode == "blocked" && activity == Activity::Listening)
                    || (mode.starts_with("cycle") && activity == Activity::Listening))
            {
                if mode == "blocked" {
                    thread::sleep(Duration::from_millis(100));
                }
                engine.command(json!({"type":"stop"}));
                stopped = true;
            }
            thread::sleep(Duration::from_millis(3));
        }
        let state = engine.poll().unwrap();
        if mode == "missing" {
            fs::rename(root.join("disabled"), &audio).unwrap();
        }
        if mode.starts_with("cycle") {
            assert!(stopped);
            assert_eq!(state["error"], "", "{mode}: {state}");
            assert_eq!(
                LIVE.lock()
                    .unwrap()
                    .original
                    .plain_text(PresentationMode::Transcript),
                mode
            );
        } else {
            assert_eq!(state["notice"], "Failed", "{mode}");
            if mode == "blocked" {
                assert!(stopped && started.elapsed() < Duration::from_secs(7));
            }
        }
        for file in ["worker.pid", "audio.pid"] {
            if let Ok(pid) = fs::read_to_string(root.join(file)) {
                assert!(
                    !crate::updater::process_exists(pid.parse().unwrap()),
                    "unreaped {file} in {mode}"
                );
            }
        }
    }
    drop(engine);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn settings_cache_is_reused_and_start_revalidates() {
    let dir = temp_dir("settings");
    let engine =
        PortableEngine::load_with_data(&dir, dir.clone(), Some(dir.join("smoke"))).unwrap();
    let path = engine.state.lock().unwrap().config_path(None, None);
    fs::write(
        &path,
        json!({"speech_backend":"nemo","speech_model":&dir,"native_sdk":&dir}).to_string(),
    )
    .unwrap();
    assert_eq!(engine.poll().unwrap()["installed"], true);
    fs::remove_file(path).unwrap();
    for _ in 0..100 {
        assert!(engine.poll().is_none());
    }
    engine.state.lock().unwrap().dirty = true;
    assert_eq!(engine.poll().unwrap()["installed"], true);
    engine.command(json!({"type":"start"}));
    let state = engine.poll().unwrap();
    assert_eq!(state["installed"], false);
    assert_eq!(state["active"], false);
    assert_ne!(state["error"], "");
    fs::remove_dir_all(dir).unwrap();
}
