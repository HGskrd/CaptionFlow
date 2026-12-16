use super::*;
pub(super) fn resolve(mut cfg: Value, proto: &Arc<Protocol>) -> Result<Value, String> {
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

    Ok(cfg)
}
