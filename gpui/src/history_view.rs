use crate::{
    CaptionFlow, Palette,
    history::{HISTORY, Summary, Transcript},
};
use gpui::{
    ClipboardItem, Context, FontWeight, ParentElement, PromptButton, PromptLevel, SharedString,
    Styled, Window, div, prelude::*, px,
};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct HistoryView {
    selection: Option<(Summary, Option<Arc<Transcript>>)>,
    copied: Option<String>,
    pub query: String,
    pub edit: Option<(usize, String, usize)>,
    translating: Option<Arc<()>>,
    pub rename: Option<String>,
    pub searching: bool,
    pub hits: Option<Vec<String>>,
    error: Option<String>,
}

impl HistoryView {
    fn select(&mut self, summary: Summary) {
        self.rename = None;
        self.edit = None;
        self.copied = None;
        self.translating = None;
        self.error = None;
        let transcript = match HISTORY.lock().unwrap().open(&summary) {
            Ok(transcript) => Some(transcript),
            Err(error) => {
                self.error = Some(format!("Could not read transcript. {error}"));
                None
            }
        };
        self.selection = Some((summary, transcript));
    }

    fn begin_edit(&mut self, index: usize) {
        if let Some((_, Some(t))) = &self.selection
            && let Some((_, text)) = t.cues().find(|(i, _)| *i == index)
        {
            self.edit = Some((index, text.to_owned(), text.len()));
            self.searching = false;
            self.rename = None;
        }
    }

    fn save_edit(&mut self) {
        if let Some((i, text, _)) = &self.edit
            && let Some((s, Some(t))) = &self.selection
        {
            let result = HISTORY.lock().unwrap().correct(&s.id, t, *i, text);
            match result {
                Ok(summary) => self.select(summary),
                Err(e) => self.error = Some(e.to_string()),
            }
        }
    }

    pub fn edit_key(&mut self, key: &gpui::Keystroke, cx: &mut Context<CaptionFlow>) {
        let Some((_, text, pos)) = &mut self.edit else {
            return;
        };
        let prev = text[..*pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = *pos + text[*pos..].chars().next().map_or(0, char::len_utf8);
        let shortcut = key.modifiers.platform || key.modifiers.control;
        match key.key.as_str() {
            "enter" => self.save_edit(),
            "left" => *pos = prev,
            "right" => *pos = next,
            "home" => *pos = 0,
            "end" => *pos = text.len(),
            "backspace" => {
                text.replace_range(prev..*pos, "");
                *pos = prev;
            }
            "delete" => text.replace_range(*pos..next, ""),
            _ => {
                let content = if shortcut && key.key == "v" {
                    cx.read_from_clipboard().and_then(|item| item.text())
                } else if !shortcut {
                    key.key_char.clone()
                } else {
                    None
                };
                if let Some(value) = content {
                    let value: String = value.chars().filter(|c| !c.is_control()).collect();
                    text.insert_str(*pos, &value);
                    *pos += value.len();
                }
            }
        }
    }

    pub fn submit_input(&mut self) {
        if let Some(name) = self.rename.take() {
            let Some((summary, _)) = &self.selection else {
                return;
            };
            let name = name.trim();
            if name.is_empty() {
                return;
            }
            let result = HISTORY.lock().unwrap().rename(&summary.id, name);
            match result {
                Ok(s) => self.select(s),
                Err(e) => self.error = Some(format!("Could not rename session. {e}")),
            }
            return;
        }
        self.searching = false;
        let q = self.query.trim().to_lowercase();
        let h = HISTORY.lock().unwrap();
        self.hits = (!q.is_empty()).then(|| {
            h.entries
                .iter()
                .filter(|s| h.matches(s, &q))
                .map(|s| s.id.clone())
                .collect()
        });
        let next = h
            .entries
            .iter()
            .find(|s| self.hits.as_ref().is_none_or(|ids| ids.contains(&s.id)))
            .cloned();
        drop(h);
        self.translating = None;
        self.selection = None;
        if let Some(s) = next {
            self.select(s);
        }
    }

    fn copy(&mut self, language: Option<&str>, cx: &mut Context<CaptionFlow>) {
        let Some((_, Some(transcript))) = &self.selection else {
            return;
        };
        let text = match language {
            Some(language) => transcript.translations.get(language).map(String::as_str),
            None => Some(transcript.original.as_str()),
        };
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            self.copied = Some(language.unwrap_or("").to_owned());
            cx.notify();
        }
    }

    pub(crate) fn copy_original(&mut self, cx: &mut Context<CaptionFlow>) {
        let Some((_, Some(transcript))) = &self.selection else {
            return;
        };
        if transcript.original.is_empty() {
            let language = transcript.translations.keys().next().cloned();
            self.copy(language.as_deref(), cx);
        } else {
            self.copy(None, cx);
        }
    }

    fn lane(
        &self,
        language: Option<&str>,
        text: &str,
        p: Palette,
        cx: &mut Context<CaptionFlow>,
    ) -> gpui::Div {
        let key = language.unwrap_or("");
        let copied = self.copied.as_deref() == Some(key);
        let language = language.map(str::to_owned);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(language.clone().unwrap_or_else(|| "Original".to_owned())),
                    )
                    .child(
                        CaptionFlow::button(
                            SharedString::from(format!("copy-history-{key}")),
                            if copied { "Copied" } else { "Copy" },
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(view) = &mut this.history_view {
                                view.copy(language.as_deref(), cx);
                            }
                        })),
                    ),
            )
            .children(text.lines().map(|line| div().child(line.to_owned())))
    }
}

impl CaptionFlow {
    pub(crate) fn toggle_history(&mut self, cx: &mut Context<Self>) {
        if self.history_view.take().is_none() {
            let latest = HISTORY.lock().unwrap().entries.first().cloned();
            let mut view = HistoryView::default();
            if let Some(summary) = latest {
                view.select(summary);
            }
            self.picker = None;
            self.history_view = Some(view);
        }
        cx.notify();
    }

    fn edit_controls(
        &self,
        view: &HistoryView,
        transcript: &Transcript,
        first: usize,
        p: Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let mut row = div().flex().flex_wrap().items_center().gap_2();
        if let Some((index, text, pos)) = &view.edit {
            let prev = transcript.cues().take_while(|(i, _)| i < index).last();
            let next = transcript.cues().find(|(i, _)| i > index);
            let dirty = transcript
                .cues()
                .find(|(i, _)| i == index)
                .is_some_and(|(_, original)| original != text);
            row = row.child(format!("Cue {}", index + 1));
            for (label, cue) in [("Previous", prev), ("Next", next)] {
                if !dirty && let Some((i, _)) = cue {
                    row = row.child(Self::button(label, label, false, false, p).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if let Some(v) = &mut this.history_view {
                                v.begin_edit(i);
                                cx.notify();
                            }
                        }),
                    ));
                }
            }
            row = row.child(
                Self::button("save-edit", "Save correction", true, false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(v) = &mut this.history_view {
                            v.save_edit();
                            cx.notify();
                        }
                    },
                )),
            );
            row=row.child(div().w_full().child(format!("{}▏{}",&text[..*pos],&text[*pos..])))
                            .child(div().text_color(p.muted).child("Changing the source clears this cue’s translations. Save before moving. Esc cancels."));
        } else if view.translating.is_none() {
            row = row.child(
                Self::button("edit-cue", "Edit source…", false, false, p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(v) = &mut this.history_view {
                            v.begin_edit(first);
                            cx.notify();
                        }
                    },
                )),
            );
            if !self.offline_only && !self.flag("offlineOnly") && !self.flag("active") {
                for (i, lang) in self.state["preferences"]["targets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .enumerate()
                {
                    let lang = lang.to_owned();
                    row = row.child(
                        Self::button(
                            ("translate-history", i),
                            format!("Retranslate · {lang}"),
                            false,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.retranslate(lang.clone(), cx)),
                        ),
                    );
                }
            }
        }
        row
    }

    fn retranslate(&mut self, language: String, cx: &mut Context<Self>) {
        if self.flag("active") || self.offline_only || self.flag("offlineOnly") {
            return;
        }
        let backend = crate::local_job::backend(&self.state);
        let Some(view) = self
            .history_view
            .as_mut()
            .filter(|v| v.translating.is_none())
        else {
            return;
        };
        let Some((_, Some(old))) = &view.selection else {
            return;
        };
        let old = old.clone();
        let data = old.clone();
        let token = Arc::new(());
        let job = Arc::downgrade(&token);
        let pending = job.clone();
        view.translating = Some(token);
        view.error = Some(format!("Translating into {language} locally with Hy-MT2…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { data.translated(&language, &backend, pending) })
                .await;
            this.update(cx, |this, cx| {
                let Some(view) = &mut this.history_view else {
                    return;
                };
                let Some((s, Some(t))) = &view.selection else {
                    return;
                };
                if job.upgrade().is_none() || !Arc::ptr_eq(t, &old) {
                    return;
                }
                view.translating = None;
                let result =
                    result.and_then(|next| HISTORY.lock().unwrap().replace(&s.id, &old, next));
                match result {
                    Ok(s) => {
                        view.select(s);
                        view.error = Some("Translation saved.".into());
                    }
                    Err(e) => view.error = Some(format!("Translation unchanged. {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn export_selected(&self, ext: &'static str, cx: &mut Context<Self>) {
        let Some((summary, Some(t))) = self
            .history_view
            .as_ref()
            .and_then(|v| v.selection.as_ref())
        else {
            return;
        };
        let transcript = t.clone();
        let dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let response =
            cx.prompt_for_new_path(&dir, Some(&format!("CaptionFlow-{}.{}", summary.id, ext)));
        cx.spawn(async move |this, cx| {
            let path = match response.await {
                Ok(Ok(Some(path))) => path,
                _ => return,
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    use std::io::Write;
                    let data = transcript.export(ext)?;
                    let mut options = std::fs::OpenOptions::new();
                    options.write(true).create_new(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        options.mode(0o600);
                    }
                    let mut file = options.open(&path)?;
                    let result = file
                        .write_all(data.as_bytes())
                        .and_then(|_| file.sync_all());
                    if result.is_err() {
                        drop(file);
                        let _ = std::fs::remove_file(path);
                    }
                    result
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(view) = &mut this.history_view {
                    view.error = Some(match result {
                        Ok(()) => "Transcript exported.".to_string(),
                        Err(e) => format!("Export failed. Choose a new filename. {e}"),
                    });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn confirm_transcript_deletion(
        &self,
        summary: &Summary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = format!(
            "{} · {}\n\nThis permanently removes the transcript and its translations from History.",
            summary.source, summary.date
        );
        let response = window.prompt(
            PromptLevel::Warning,
            "Delete this transcript?",
            Some(&detail),
            &[PromptButton::cancel("Cancel"), PromptButton::new("Delete")],
            cx,
        );
        let id = summary.id.clone();
        cx.spawn(async move |this, cx| {
            if matches!(response.await, Ok(1)) {
                this.update(cx, |this, cx| {
                    let result = HISTORY.lock().unwrap().delete(&id);
                    if let Some(view) = &mut this.history_view {
                        match result {
                            Ok(next)
                                if view
                                    .selection
                                    .as_ref()
                                    .is_some_and(|(summary, _)| summary.id == id) =>
                            {
                                *view = HistoryView::default();
                                if let Some(summary) = next {
                                    view.select(summary);
                                }
                            }
                            Ok(_) => {}
                            Err(error) => {
                                view.error = Some(format!("Could not delete transcript. {error}"))
                            }
                        }
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn render_history(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.history_view.as_ref().expect("history is open");
        let (mut entries, error, private, days) = {
            let history = HISTORY.lock().unwrap();
            (
                history.entries.clone(),
                history.error.clone(),
                history.private,
                history.retention_days,
            )
        };
        let has_entries = !entries.is_empty();
        if let Some(hits) = &view.hits {
            entries.retain(|s| hits.contains(&s.id));
        }
        let selection = view.selection.as_ref().map(|(summary, _)| summary);
        let selected = selection.map(|summary| &summary.id);
        let sidebar = div()
            .id("history-list")
            .w(px(285.))
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .border_r_1()
            .border_color(p.line)
            .bg(p.panel)
            .overflow_y_scroll()
            .child(
                Self::button(
                    "search-history",
                    if view.searching {
                        format!("{}▏", view.query)
                    } else if view.query.is_empty() {
                        "Search transcripts…".to_owned()
                    } else {
                        format!("Search · {}", view.query)
                    },
                    view.searching,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(v) = &mut this.history_view {
                        v.rename = None;
                        v.edit = None;
                        v.searching = true;
                        cx.notify();
                    }
                })),
            )
            .when(entries.is_empty(), |el| el.child("No matching sessions"))
            .children(entries.into_iter().enumerate().map(|(index, summary)| {
                div()
                    .id(("history-entry", index))
                    .flex_none()
                    .rounded_md()
                    .p_3()
                    .cursor_pointer()
                    .bg(if selected == Some(&summary.id) {
                        p.control_on
                    } else {
                        p.card
                    })
                    .hover(move |style| style.bg(p.control_on))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(summary.source.clone()),
                    )
                    .child(
                        div()
                            .text_color(p.muted)
                            .text_size(px(12.))
                            .child(summary.date.clone()),
                    )
                    .child(div().mt_1().truncate().child(summary.preview.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(view) = &mut this.history_view {
                            view.select(summary.clone());
                            cx.notify();
                        }
                    }))
            }));
        let detail = if let Some((summary, Some(transcript))) = &view.selection {
            div()
                .id(SharedString::from(format!(
                    "history-transcript-{}",
                    summary.id
                )))
                .overflow_y_scroll()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_6()
                .p_6()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(
                            Self::button(
                                "rename-session",
                                if let Some(name) = &view.rename {
                                    format!("Name · {name}▏")
                                } else {
                                    "Rename…".to_string()
                                },
                                view.rename.is_some(),
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(v) = &mut this.history_view {
                                    v.searching = false;
                                    v.edit = None;
                                    v.rename = Some(String::new());
                                    cx.notify();
                                }
                            })),
                        )
                        .child("Export")
                        .children(
                            ["txt", "md", "json", "srt", "vtt"]
                                .into_iter()
                                .filter(|ext| transcript.timed() || !matches!(*ext, "vtt" | "srt"))
                                .map(|ext| {
                                    Self::button(ext, ext.to_uppercase(), false, false, p).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.export_selected(ext, cx)
                                        }),
                                    )
                                }),
                        ),
                )
                .when_some(transcript.cues().next(), |el, (first, _)| {
                    el.child(self.edit_controls(view, transcript, first, p, cx))
                })
                .when(summary.incomplete, |el| {
                    el.child(div().text_color(p.muted).child(
                        "This session was interrupted or has missing captions or translations.",
                    ))
                })
                .when(!transcript.original.is_empty(), |element| {
                    element.child(view.lane(None, &transcript.original, p, cx))
                })
                .children(
                    transcript
                        .translations
                        .iter()
                        .map(|(language, text)| view.lane(Some(language), text, p, cx)),
                )
                .into_any_element()
        } else if selection.is_some() {
            div().flex_1().into_any_element()
        } else {
            div()
                .flex_1()
                .p_6()
                .text_color(p.muted)
                .child(if has_entries {
                    "Choose a session to read or copy its transcript."
                } else {
                    "Transcripts appear here after you stop listening."
                })
                .into_any_element()
        };
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Transcript History"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Self::button(
                                    "private-session",
                                    if private {
                                        "Next session · private"
                                    } else {
                                        "Next session · save"
                                    },
                                    private,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |_, _, _, cx| {
                                        let mut h = HISTORY.lock().unwrap();
                                        h.private = !h.private;
                                        cx.notify();
                                    },
                                )),
                            )
                            .when(!private, |el| {
                                el.child(
                                    Self::button(
                                        "history-retention",
                                        if days == 0 {
                                            "Keep indefinitely".to_string()
                                        } else {
                                            format!("Keep {days} days")
                                        },
                                        false,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |_, _, _, cx| {
                                            let mut h = HISTORY.lock().unwrap();
                                            h.retention_days = match h.retention_days {
                                                0 => 7,
                                                7 => 30,
                                                30 => 90,
                                                _ => 0,
                                            };
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when_some(selection.cloned(), |row, summary| {
                                row.child(
                                    Self::button(
                                        "delete-transcript",
                                        "Delete transcript…",
                                        false,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.confirm_transcript_deletion(&summary, window, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                Self::button("close-history", "Back to live", false, false, p)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.toggle_history(cx)),
                                    ),
                            ),
                    ),
            )
            .when_some(view.error.clone().or(error), |element, error| {
                element.child(div().px_4().py_2().text_color(p.muted).child(error))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(has_entries, |element| element.child(sidebar))
                    .child(detail),
            )
    }
}
