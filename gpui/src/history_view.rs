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
    pub rename: Option<String>,
    pub searching: bool,
    pub hits: Option<Vec<String>>,
    error: Option<String>,
}

impl HistoryView {
    fn select(&mut self, summary: Summary) {
        self.rename = None;
        self.copied = None;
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
