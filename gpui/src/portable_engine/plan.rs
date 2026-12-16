//! Freeze provider and transport choices before starting any helper.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Native(PathBuf),
    Python(PathBuf),
}

#[derive(Debug)]
pub(super) struct ExecutionPlan {
    pub worker: Program,
    pub capture: Program,
    pub config: Value,
    pub fallback: Option<&'static str>,
}

pub(super) struct Inventory {
    pub worker: Option<PathBuf>,
    pub audio: Option<PathBuf>,
    pub python: Option<PathBuf>,
}

impl Inventory {
    pub fn discover(root: &Path) -> Self {
        Self {
            worker: find_native_worker(root),
            audio: find_native_audio(root),
            python: find_python(root),
        }
    }

    pub fn resolve(self, mut config: Value, bundled: bool) -> Result<ExecutionPlan, String> {
        let backend = config["speech_backend"].as_str().unwrap_or_default();
        let cohere = CohereModel::from_identity(backend);
        let nemo = backend == "nemo";
        if bundled && cohere != Some(CohereModel::Nano) {
            return Err("Offline requires the bundled Cohere Nano configuration.".into());
        }
        if bundled {
            config["targets"] = json!([]);
            config["diarization_model"] = Value::Null;
            config["translation_backend"] = Value::Null;
        }
        // Downloads are a separate operation with explicit consent.
        config["allow_downloads"] = json!(false);
        config["type"] = json!("configure");
        let translate = config["targets"]
            .as_array()
            .is_some_and(|targets| !targets.is_empty());
        let native =
            (cohere.is_some() || nemo) && (!translate || config["translation_backend"] == "llama");
        let mut fallback = None;
        let worker = match self.worker {
            Some(path) if native => Program::Native(path),
            _ if cohere.is_some() => {
                return Err("Cohere Transcribe 2 requires the native CaptionFlow worker.".into());
            }
            _ => {
                if native {
                    fallback = Some("Native worker missing. Using the Python speech worker.");
                }
                Program::Python(
                    self.python
                        .clone()
                        .ok_or("Python runtime not found for speech worker.")?,
                )
            }
        };
        let capture = match self.audio {
            Some(path) => Program::Native(path),
            None if bundled => {
                return Err("Offline audio helper missing. Reinstall CaptionFlow Offline.".into());
            }
            None => Program::Python(
                self.python
                    .ok_or("Audio capture runtime not found for live capture.")?,
            ),
        };
        Ok(ExecutionPlan {
            worker,
            capture,
            config,
            fallback,
        })
    }
}
impl ExecutionPlan {
    /// Large files are checked on the session thread before either child starts.
    /// Custom model folders still belong to the Python adapter.
    pub fn verify(&mut self, cancelled: &AtomicBool) -> Result<(), String> {
        let config = &mut self.config;
        let backend = config["speech_backend"].as_str().unwrap_or_default();
        let pinned = match CohereModel::from_identity(backend) {
            Some(model) => Some(model.weights()),
            None if backend == "nemo" => Some(&runtime_assets::NEMOTRON_MODEL),
            _ => None,
        };
        if let Some(spec) = pinned {
            let path = Path::new(
                config["speech_model"]
                    .as_str()
                    .ok_or("Missing speech model.")?,
            );
            if path.file_name().and_then(|v| v.to_str()) == Some(spec.file)
                && runtime_assets::hash_cancellable(path, cancelled)? != spec.sha256
            {
                return Err(
                    "Speech model checksum mismatch. Verify local models before starting.".into(),
                );
            }
        }
        if config["targets"].as_array().is_some_and(|v| !v.is_empty())
            && config["translation_backend"] == "llama"
        {
            let spec = &runtime_assets::HY_MT2_MODEL;
            let model = Path::new(config["translation_model"].as_str().unwrap_or_default());
            let server = Path::new(config["llama_server"].as_str().unwrap_or_default());
            if !server.is_file()
                || !model.is_file()
                || (model.file_name().and_then(|v| v.to_str()) == Some(spec.file)
                    && runtime_assets::hash_cancellable(model, cancelled).as_deref()
                        != Ok(spec.sha256))
            {
                if config["dictation"] == true {
                    return Err("Requested translation is unavailable.".into());
                }
                config["targets"] = json!([]);
                config["translation_warning"] = json!(
                    "Translation unavailable. Verify local models. Original captions continue."
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inventory() -> Inventory {
        Inventory {
            worker: Some("worker".into()),
            audio: Some("audio".into()),
            python: Some("python".into()),
        }
    }
    #[test]
    fn edition_overrides_saved_requests() {
        let cfg = json!({"speech_backend":"cohere-nano","targets":["fr"],"allow_downloads":true,"diarization_model":"other"});
        let plan = inventory().resolve(cfg.clone(), true).unwrap();
        assert_eq!(plan.config["targets"], json!([]));
        assert_eq!(plan.config["allow_downloads"], false);
        assert!(plan.config["diarization_model"].is_null());
        let mut inv = inventory();
        inv.audio = None;
        assert!(inv.resolve(cfg, true).is_err());
        assert!(
            inventory()
                .resolve(json!({"speech_backend":"nemo"}), true)
                .is_err()
        );
    }
    #[test]
    fn capture_and_speech_fallback_are_independent() {
        let mut inv = inventory();
        inv.worker = None;
        let cfg = json!({"speech_backend":"nemo"});
        let p = inv.resolve(cfg.clone(), false).unwrap();
        assert!(p.fallback.is_some());
        assert!(matches!(p.capture, Program::Native(_)));
        assert!(matches!(p.worker, Program::Python(_)));
        let mut inv = inventory();
        inv.audio = None;
        let p = inv.resolve(cfg, false).unwrap();
        assert!(matches!(p.capture, Program::Python(_)));
        assert!(matches!(p.worker, Program::Native(_)));
    }
    #[test]
    fn managed_assets_reject_corruption_and_translation_can_degrade() {
        let root = super::super::tests::temp_dir("managed-assets");
        let model = root.join(runtime_assets::NEMOTRON_MODEL.file);
        fs::write(&model, b"bad").unwrap();
        let mut plan = inventory()
            .resolve(
                json!({"speech_backend":"nemo","speech_model":model,
            "translation_backend":"llama","targets":["French"]}),
                false,
            )
            .unwrap();
        let cancel = AtomicBool::new(false);
        assert!(plan.verify(&cancel).is_err());
        plan.config["speech_model"] = json!(root.join("custom"));
        plan.config["dictation"] = json!(true);
        assert!(plan.verify(&cancel).is_err());
        plan.config["dictation"] = json!(false);
        plan.verify(&cancel).unwrap();
        assert_eq!(plan.config["targets"], json!([]));
        assert!(plan.config["translation_warning"].is_string());
        fs::remove_dir_all(root).unwrap();
    }
}
