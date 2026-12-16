use super::*;
impl EngineState {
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

    pub(super) fn snapshot(&mut self) -> Value {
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

        let installing = running && self.activity == Activity::Setup;
        if self
            .settings_cache
            .as_ref()
            .is_none_or(|(r, i, _)| (*r, *i) != (running, installing))
        {
            self.settings_cache = Some((running, installing, self.settings_snapshot(running)));
        }
        let mut snapshot = self.settings_cache.as_ref().unwrap().2.clone();
        self.maybe_write_smoke_evidence();
        let shutdown_complete = self.quitting && !running;

        let status = serde_json::to_value(captionflow_gpui::protocol::SessionStatus {
            active: running,
            listening: running && self.activity == Activity::Listening,
            stopping: running && self.cancelled.load(Ordering::Relaxed),
            busy: running && self.activity == Activity::Loading,
            installing,
            online: self.online,
            offline_only: self.offline_only,
            phase: &phase,
            input_status: &phase,
            audio_state: "Waiting for speech…",
            notice: &self.notice,
            error: &self.error,
            shutdown_complete,
        })
        .expect("serializable status");
        if let (Value::Object(obj), Value::Object(changes)) = (&mut snapshot, status) {
            obj.extend(changes);
        }
        snapshot
    }

    fn settings_snapshot(&self, running: bool) -> Value {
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
            spoken_languages.extend(
                COHERE_LANGUAGES
                    .iter()
                    .filter(|(_, code)| !matches!(*code, "fr" | "en"))
                    .map(|(name, _)| (*name, *name)),
            );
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

        json!({"preferences":preferences,"sections":[style,language,models],"installed":installed})
    }
}
