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
    pending: Option<std::sync::mpsc::Receiver<std::io::Result<Arc<Transcript>>>>,
    copied: Option<String>,
    error: Option<String>,
}

impl HistoryView {
    fn select(&mut self, summary: Summary) {
        self.copied = None;
        self.error = None;
        self.pending = Some(HISTORY.lock().unwrap().open(summary.clone()));
        self.selection = Some((summary, None));
    }
    pub(crate) fn poll(&mut self, index_changed: bool) -> bool {
        if index_changed {
            let entries = HISTORY.lock().unwrap().entries.clone();
            if self
                .selection
                .as_ref()
                .is_none_or(|(s, _)| !entries.iter().any(|e| e.id == s.id))
            {
                *self = Self::default();
                if let Some(first) = entries.first() {
                    self.select(first.clone());
                }
                return true;
            }
        }
        let Some(rx) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(t)) => {
                if let Some((_, body)) = &mut self.selection {
                    *body = Some(t)
                }
            }
            Ok(Err(e)) => self.error = Some(format!("Could not read transcript. {e}")),
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(_) => self.error = Some("History unavailable.".into()),
        }
        self.pending = None;
        true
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

    fn confirm_transcript_deletion(
        &self,
        summary: &Summary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = format!(
            "{} · {}\n\nThis permanently removes the transcript and its translations from History.",
            summary.source,
            display_date(&summary.date)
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
                this.update(cx, |_, cx| {
                    HISTORY.lock().unwrap().delete(id);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn render_history(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.history_view.as_ref().expect("history is open");
        let (entries, error, private) = {
            let history = HISTORY.lock().unwrap();
            (
                history.entries.clone(),
                history.error.clone(),
                history.private,
            )
        };
        let has_entries = !entries.is_empty();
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
            .children(entries.iter().enumerate().map(|(index, summary)| {
                let summary = summary.clone();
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
                    .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(
                        if summary.incomplete {
                            format!("{} · Incomplete", summary.source)
                        } else {
                            summary.source.clone()
                        },
                    ))
                    .child(
                        div()
                            .text_color(p.muted)
                            .text_size(px(12.))
                            .child(display_date(&summary.date)),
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
                                        let mut store = HISTORY.lock().unwrap();
                                        store.private = !store.private;
                                        store.version += 1;
                                        cx.notify();
                                    },
                                )),
                            )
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

fn display_date(raw: &str) -> String {
    if raw.len() == 10
        && let Ok(seconds) = raw.parse::<i64>()
        && let Ok(t) = jiff::Timestamp::from_second(seconds)
    {
        return t.strftime("%Y-%m-%d %H:%M UTC").to_string();
    }
    raw.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_dates_are_preserved_and_epoch_is_rendered() {
        assert_eq!(display_date("Dec 1, 2025"), "Dec 1, 2025");
        assert_eq!(display_date("1704067200"), "2024-01-01 00:00 UTC");
        assert_eq!(display_date("not a date"), "not a date");
    }
}
