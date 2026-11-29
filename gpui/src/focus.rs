//! Windowed: a toolbar plus the settings panel, both always visible.
//! Full screen: only captions. Moving the pointer reveals a small bar that
//! hides again, together with the pointer, after a moment.
use super::{CaptionFlow, Palette};
use gpui::{
    Context, Div, FontWeight, MouseButton, SharedString, Stateful, Window, div, prelude::*, px,
    rgb, white,
};
use serde_json::json;
use std::time::{Duration, Instant};

const REVEAL: Duration = Duration::from_millis(2500);
pub(super) const TOOLBAR: f32 = 56.;
pub(super) const PANEL: f32 = 340.;

impl CaptionFlow {
    pub(super) fn controls_visible(&self) -> bool {
        !self.fullscreen
            || self.history_view.is_some()
            || self.panel_visible()
            || self.picker.is_some()
            || self.bar_hover
            || self.controls_until.is_some_and(|t| Instant::now() < t)
    }

    pub(super) fn panel_visible(&self) -> bool {
        if self.fullscreen {
            self.fullscreen_panel
        } else {
            self.panel
        }
    }

    pub(super) fn reveal_controls(&mut self, cx: &mut Context<Self>) {
        let was = self.controls_visible();
        self.controls_until = Some(Instant::now() + REVEAL);
        if !was {
            cx.notify();
        }
    }

    pub(super) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        if self.history_view.take().is_some() {
            if self.fullscreen {
                self.fullscreen_panel = true;
            } else {
                self.panel = true;
            }
        } else if self.fullscreen {
            self.fullscreen_panel = !self.fullscreen_panel;
        } else {
            self.panel = !self.panel;
        }
        self.picker = None;
        cx.notify();
    }

    pub(super) fn show_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        self.history_view = None;
        self.tab = tab;
        self.picker = None;
        if self.fullscreen {
            self.fullscreen_panel = true;
        } else {
            self.panel = true;
        }
        cx.notify();
    }

    fn status_text(&self) -> String {
        if self.flag("installing")
            || self.flag("fileSession")
            || (self.flag("busy") && !self.flag("listening"))
        {
            super::string(&self.state["phase"])
        } else if self.flag("listening") {
            super::string(&self.state["audioState"])
        } else {
            String::new()
        }
    }

    fn pill(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        on: bool,
        p: Palette,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .h(px(30.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(px(8.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(on, |el| el.bg(p.control_on).shadow_sm())
            .when(!on, |el| {
                el.text_color(p.muted).hover(move |s| s.text_color(p.text))
            })
            .child(label.into())
    }

    pub(super) fn control_bar(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.flag("active");
        let setting_up = self.flag("installing");
        let locked = self.flag("stopping") || setting_up;
        let seconds = self.state["capturedSeconds"].as_f64().unwrap_or(0.) as u64;
        let listen_label = if setting_up {
            "Setting up…".to_owned()
        } else if self.flag("stopping") {
            "Stopping…".to_owned()
        } else if active && seconds > 0 {
            format!("Stop   {:02}:{:02}", seconds / 60, seconds % 60)
        } else if active {
            "Stop".to_owned()
        } else {
            "Start listening".to_owned()
        };
        let history_open = self.history_view.is_some();
        let transcript = self.state["preferences"]["captionPresentation"] == "Transcript";
        let listen = div()
            .id("bar-listen")
            .h(px(34.))
            .px(px(14.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .rounded(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(white())
            .bg(if active { rgb(0xe5484d) } else { rgb(0x2f6fe8) })
            .when(locked, |el| el.opacity(0.6))
            .when(!locked, |el| el.cursor_pointer())
            .child(
                div()
                    .size(px(10.))
                    .rounded(px(if active { 2. } else { 5. }))
                    .bg(white()),
            )
            .child(listen_label)
            .on_click(cx.listener(|this, _, _, cx| this.listen(cx)));
        let layout = div()
            .flex()
            .flex_none()
            .p(px(3.))
            .rounded(px(10.))
            .bg(p.control)
            .child(
                self.pill(
                    "layout-captions",
                    "Captions",
                    !history_open && !transcript,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.set_layout(false, cx))),
            )
            .child(
                self.pill(
                    "layout-transcript",
                    "Transcript",
                    !history_open && transcript,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.set_layout(true, cx))),
            );
        let copy_button = (!history_open).then(|| {
            Self::button(
                "bar-copy",
                if self.copied_until.is_some() {
                    "Copied"
                } else {
                    "Copy transcript"
                },
                false,
                !self.can_copy(),
                p,
            )
            .flex_none()
            .min_w(px(108.))
            .text_center()
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
        });
        let history = self
            .pill("bar-history", "History", history_open, p)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx)));
        let settings = div()
            .flex()
            .flex_none()
            .p(px(3.))
            .rounded(px(10.))
            .bg(p.control)
            .child(
                self.pill(
                    "bar-settings",
                    "Settings",
                    !history_open && self.panel_visible(),
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
            );
        let status = div()
            .min_w_0()
            .truncate()
            .text_size(px(12.))
            .text_color(p.muted)
            .child(self.status_text());
        if !self.fullscreen {
            return div()
                .id("toolbar")
                .h(px(TOOLBAR))
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .pl(px(88.))
                .pr(px(12.))
                .bg(p.background)
                .border_b_1()
                .border_color(p.line)
                .text_color(p.text)
                .text_size(px(13.))
                // Behaves like a title bar: drag to move, double-click to zoom
                // (or whatever the system double-click setting says).
                .on_mouse_down(MouseButton::Left, |event, window, _| {
                    if event.click_count >= 2 {
                        window.titlebar_double_click();
                    } else {
                        window.start_window_move();
                    }
                })
                .child(listen.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                .child(div().flex_1().min_w_0().child(status))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(layout)
                        .children(copy_button)
                        .child(history)
                        .child(settings),
                );
        }
        div()
            .id("control-bar")
            .occlude()
            .flex()
            .items_center()
            .gap_2()
            .p(px(6.))
            .rounded(px(16.))
            .bg(p.menu)
            .border_1()
            .border_color(p.menu_line)
            .shadow_lg()
            .text_color(p.text)
            .text_size(px(13.))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.bar_hover = *hovered;
                if !*hovered {
                    this.controls_until = Some(Instant::now() + REVEAL);
                }
                cx.notify();
            }))
            .child(listen)
            .child(layout)
            .children(copy_button)
            .child(history)
            .child(settings)
            .child(
                div().flex().p(px(3.)).rounded(px(10.)).bg(p.control).child(
                    self.pill("bar-exit", "Exit full screen", false, p)
                        .on_click(|_, window, _| window.toggle_fullscreen()),
                ),
            )
    }

    pub(super) fn set_layout(&mut self, transcript: bool, cx: &mut Context<Self>) {
        self.history_view = None;
        let preferences = &self.state["preferences"];
        if transcript {
            for key in ["captionPresentation", "translationPresentation"] {
                if preferences[key] != "Transcript" {
                    self.caption_presentation
                        .insert(key, preferences[key].clone());
                }
            }
        }
        for key in ["captionPresentation", "translationPresentation"] {
            let value = if transcript {
                json!("Transcript")
            } else {
                self.caption_presentation
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| json!("Rolling lines"))
            };
            self.command(json!({"type":"set","key":key,"value":value}), cx);
        }
    }

    /// Errors and notices float at the top; they are not hidden with the controls.
    pub(super) fn toast(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let error = self.state["error"].as_str().unwrap_or("").to_owned();
        let notice = [
            self.state["notice"].as_str().unwrap_or(""),
            self.update_status.message.as_str(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        if error.is_empty() && notice.is_empty() {
            return None;
        }
        let is_error = !error.is_empty();
        let small = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(p.control)
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(p.control_on))
                .child(label)
        };
        Some(
            div()
                .absolute()
                .top(px(if self.fullscreen { 14. } else { TOOLBAR + 12. }))
                .left_0()
                .right(px(if self.panel_visible() { PANEL } else { 0. }))
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("toast")
                        .occlude()
                        .max_w(px(640.))
                        .flex()
                        .items_center()
                        .gap_3()
                        .pl(px(14.))
                        .pr(px(8.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(p.menu)
                        .border_1()
                        .border_color(p.menu_line)
                        .shadow_lg()
                        .text_color(p.text)
                        .text_size(px(13.))
                        .when(is_error, |el| {
                            el.child(
                                div()
                                    .size(px(8.))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(rgb(0xe5484d)),
                            )
                        })
                        .child(div().min_w_0().child(if is_error { error } else { notice }))
                        .when(self.flag("capturePermissionIssue") && is_error, |el| {
                            el.child(small("toast-settings", "Open System Settings").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.command(json!({"type":"captureSettings"}), cx)
                                }),
                            ))
                        })
                        .child(small("toast-dismiss", "Dismiss").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.command(
                                json!({"type":if is_error {"dismissError"} else {"dismissNotice"}}),
                                cx,
                            )
                            },
                        ))),
                ),
        )
    }

    pub(super) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() || self.history_view.take().is_some() {
            cx.notify();
        } else if self.fullscreen && self.fullscreen_panel {
            self.fullscreen_panel = false;
            cx.notify();
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }
}
