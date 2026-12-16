use super::*;
impl EngineState {
    pub(super) fn search_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.data.clone()];
        let bundled = self.root.join("portable/data");
        if bundled != self.data {
            roots.push(bundled);
        }
        roots
    }

    pub(super) fn has_local_file(&self, rel: &str) -> bool {
        self.search_roots()
            .iter()
            .any(|root| root.join(rel).is_file())
    }

    pub(super) fn has_local_diarization(&self) -> bool {
        self.has_local_file(&format!("models/{DIAR_MODEL_FILE}"))
    }

    pub(super) fn config_path(&self, backend: Option<&str>, speech: Option<&str>) -> PathBuf {
        let b = backend.unwrap_or(&self.backend).to_lowercase();
        let s = speech.unwrap_or(&self.speech);
        let suffix = if s == "nemotron" {
            String::new()
        } else {
            format!("-{s}")
        };
        self.data.join(format!("configuration-{b}{suffix}.json"))
    }

    pub(super) fn config_is_current(&self, backend: Option<&str>, speech: Option<&str>) -> bool {
        self.read_config(backend, speech).is_some()
    }

    pub(super) fn read_config(&self, backend: Option<&str>, speech: Option<&str>) -> Option<Value> {
        let raw = fs::read(self.config_path(backend, speech)).ok()?;
        let cfg: Value = serde_json::from_slice(&raw).ok()?;
        if cfg["speech_model"].as_str().is_none_or(str::is_empty) {
            return None;
        }
        if (self.speech == "nemotron" || self.cohere_only)
            && cfg["native_sdk"].as_str().is_none_or(str::is_empty)
        {
            return None;
        }
        if self.cohere_only
            && (cfg["native_backend"] != "cpu"
                || cfg.get("speech_backend").and_then(Value::as_str)
                    != Some(CohereModel::Nano.identity())
                || cfg.get("speech_model").and_then(Value::as_str).is_none()
                || cfg.get("native_sdk").and_then(Value::as_str).is_none())
        {
            return None;
        }
        if let Some(cache) = cfg.get("cache_dir").and_then(Value::as_str) {
            let expected = self.data.join("models");
            let actual_canon = Path::new(cache)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(cache));
            let expected_canon = expected.canonicalize().unwrap_or(expected);
            if actual_canon != expected_canon {
                return None;
            }
        }
        for key in ["native_sdk", "speech_model"] {
            if let Some(val) = cfg.get(key).and_then(Value::as_str)
                && !val.is_empty()
                && !Path::new(val).exists()
            {
                return None;
            }
        }
        Some(cfg)
    }

    pub(super) fn is_running(&self) -> bool {
        self.archiving
            || matches!(
                self.activity,
                Activity::Setup | Activity::Loading | Activity::Listening | Activity::Stopping
            )
    }

    pub(super) fn save_preferences(&self) {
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

    pub(super) fn save_consent(&self) {
        let payload = json!({
            "consent": self.online,
            "consent_version": 1,
        });
        let _ = fs::write(
            self.data.join("network-consent.json"),
            serde_json::to_string_pretty(&payload).unwrap_or_default() + "\n",
        );
    }
}

impl EngineState {
    pub(super) fn set(&mut self, setting: captionflow_gpui::protocol::Setting) -> bool {
        use captionflow_gpui::protocol::Setting::*;
        let idle = !self.is_running();
        let light = !self.cohere_only;
        match setting {
            Backend(v) if idle && light && valid_backend(&v) => {
                self.backend = v;
                self.explicit_backend = true;
            }
            Speech(v) if idle && light && valid_speech(&v) => self.speech = v,
            Input(v) if idle && valid_input(&v) => self.input = v,
            SourceLanguage(v) if idle => self.source_language = v,
            Targets(v) if idle && light => {
                let mut seen = HashSet::new();
                self.targets = v
                    .iter()
                    .map(|t| t.trim())
                    .filter(|t| !t.is_empty() && t.len() <= 80 && seen.insert(*t))
                    .map(str::to_owned)
                    .collect();
            }
            CaptionPresentation(v) => self.original_style = v,
            TranslationPresentation(v) if light => self.translation_style = v,
            CaptionVisibleLines(v) => self.visible_lines = v.clamp(2, 4),
            CaptionClearAfter(v @ (0 | 5 | 10)) => self.clear_after = v,
            CaptionGentleAnimation(v) => self.gentle_animation = v,
            FontSize(v) => self.font_size = v.clamp(24., 120.),
            Typeface(v) if matches!(v.as_str(), "System" | "Arial" | "Segoe UI" | "Georgia") => {
                self.typeface = v
            }
            DisplayMode(v)
                if light && matches!(v.as_str(), "Original" | "Translation" | "Both") =>
            {
                self.display_mode = v
            }
            _ => return false,
        }
        true
    }
}

pub(super) fn valid_backend(v: &str) -> bool {
    matches!(v, "CPU" | "Metal" | "Vulkan")
}
pub(super) fn valid_speech(v: &str) -> bool {
    matches!(v, "nemotron" | "phonon") || CohereModel::from_identity(v).is_some()
}
pub(super) fn valid_input(v: &str) -> bool {
    matches!(v, "mixed" | "microphone" | "system")
}
