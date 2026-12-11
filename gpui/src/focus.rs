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
        if self.fullscreen {
            self.fullscreen_panel = !self.fullscreen_panel;
        } else {
            self.panel = !self.panel;
        }
        self.picker = None;
        cx.notify();
    }

    pub(super) fn show_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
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

    fn toolbar_button(
        id: &'static str,
        label: impl Into<SharedString>,
        selected: bool,
        disabled: bool,
        p: Palette,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .h(px(34.))
            .px(px(12.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .font_weight(FontWeight::MEDIUM)
            .bg(if selected { p.control_on } else { p.button })
            .text_color(if disabled { p.muted } else { p.text })
            .when(disabled, |el| el.opacity(0.6))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(if selected { p.control_on } else { p.line }))
            })
            .child(label.into())
    }

    #[cfg(target_os = "windows")]
    fn window_buttons(maximized: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SW_MAXIMIZE, SW_RESTORE, ShowWindowAsync,
        };

        let button = |id: &'static str, glyph: &'static str, close: bool| {
            div()
                .id(id)
                .w(px(42.))
                .h(px(38.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(17.))
                .hover(move |style| {
                    if close {
                        style.bg(rgb(0xb42731)).text_color(white())
                    } else {
                        style.bg(p.line)
                    }
                })
                .child(glyph)
        };
        div()
            .flex()
            .flex_none()
            .child(
                button("window-minimize", "−", false)
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                button("window-maximize", if maximized { "❐" } else { "□" }, false).on_click(
                    |_, window, _| {
                        if let Ok(handle) = HasWindowHandle::window_handle(&*window)
                            && let RawWindowHandle::Win32(handle) = handle.as_raw()
                        {
                            let command = if window.is_maximized() {
                                SW_RESTORE
                            } else {
                                SW_MAXIMIZE
                            };
                            // The platform window owns the HWND for the duration of this callback.
                            unsafe { ShowWindowAsync(handle.hwnd.get() as _, command) };
                        }
                    },
                ),
            )
            .child(
                button("window-close", "×", true)
                    .on_click(cx.listener(|this, _, _, cx| this.request_quit(cx))),
            )
    }

    pub(super) fn control_bar(
        &self,
        p: Palette,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
        let preferences = &self.state["preferences"];
        let display_mode = preferences["displayMode"].as_str().unwrap_or("Both");
        let orig_transcript = preferences["captionPresentation"] == "Transcript";
        let trn_transcript = preferences["translationPresentation"] == "Transcript";
        let has_targets = preferences["targets"]
            .as_array()
            .is_some_and(|targets| !targets.is_empty());
        let transcript_open = !history_open
            && match display_mode {
                "Original" => orig_transcript,
                "Translation" => has_targets && trn_transcript,
                _ => orig_transcript && (!has_targets || trn_transcript),
            };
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
        let transcript =
            Self::toolbar_button("bar-transcript", "Transcript", transcript_open, false, p)
                .on_click(cx.listener(move |this, _, _, cx| this.set_layout(!transcript_open, cx)));
        let history = Self::toolbar_button("bar-history", "History", history_open, false, p)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx)));
        let copy = (!history_open).then(|| {
            let can_copy = self.can_copy();
            Self::toolbar_button(
                "bar-copy",
                if self.copied_until.is_some() {
                    "Copied"
                } else {
                    "Copy transcript"
                },
                false,
                !can_copy,
                p,
            )
            .min_w(px(114.))
            .when(can_copy, |el| {
                el.on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
            })
        });
        let settings =
            Self::toolbar_button("bar-settings", "Settings", self.panel_visible(), false, p)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx)));
        let buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .child(transcript)
            .child(history)
            .children(copy)
            .child(settings);
        let status = div()
            .min_w_0()
            .truncate()
            .text_size(px(12.))
            .text_color(p.muted)
            .child(self.status_text());
        if !self.fullscreen {
            let status_slot = div().flex_1().min_w_0();
            #[cfg(target_os = "windows")]
            let status_slot = status_slot
                .h_full()
                .flex()
                .items_center()
                .window_control_area(gpui::WindowControlArea::Drag);
            let toolbar = div()
                .id("toolbar")
                .h(px(TOOLBAR))
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .pl(px(if cfg!(target_os = "windows") {
                    12.
                } else {
                    88.
                }))
                .pr(px(12.))
                .bg(p.background)
                .border_b_1()
                .border_color(p.line)
                .text_color(p.text)
                .text_size(px(13.))
                .child(listen.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                .child(status_slot.child(status))
                .child(buttons.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()));
            #[cfg(target_os = "windows")]
            let toolbar = toolbar.child(Self::window_buttons(_window.is_maximized(), p, cx));
            #[cfg(not(target_os = "windows"))]
            let toolbar = toolbar.on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count >= 2 {
                    window.titlebar_double_click();
                } else {
                    window.start_window_move();
                }
            });
            return toolbar;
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
            .child(
                buttons.child(
                    Self::toolbar_button("bar-exit", "Exit full screen", false, false, p)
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
        let error = crate::history::HISTORY
            .lock()
            .unwrap()
            .error
            .clone()
            .unwrap_or_else(|| self.state["error"].as_str().unwrap_or("").to_owned());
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
                                if is_error {
                                    if crate::history::HISTORY
                                        .lock()
                                        .unwrap()
                                        .error
                                        .take()
                                        .is_some()
                                    {
                                        cx.notify();
                                    } else {
                                        this.command(json!({"type":"dismissError"}), cx);
                                    }
                                } else {
                                    this.updates.dismiss();
                                    this.update_status.message.clear();
                                    this.command(json!({"type":"dismissNotice"}), cx);
                                }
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
