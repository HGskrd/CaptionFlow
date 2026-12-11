#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod canvas;
mod captions;
mod controls;
mod document;
mod engine;
mod focus;
mod history;
mod history_view;
mod local_job;
mod paths;
mod portable_engine;
mod runtime_assets;
mod updater;
use engine::Engine;
use gpui::{
    App, Application, Bounds, ClipboardItem, Context, CursorStyle, Div, FocusHandle, Hsla,
    KeyBinding, Menu, MenuItem, SharedString, TitlebarOptions, Window, WindowAppearance,
    WindowBounds, WindowOptions, actions, div, point, prelude::*, px, rgb, size,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};
actions!(
    captionflow,
    [
        Quit,
        Close,
        Listen,
        FinishNow,
        TranscribeAudioFile,
        DictationShortcut,
        Preview,
        Inspector,
        Fullscreen,
        CopyCaptions,
        ShowHistory,
        Audience,
        FreezeAudience,
        Privacy,
        Settings,
        Escape,
        BackToLive,
        ShowCaptions,
        ShowTranscript,
        ShowStyle,
        ShowLanguages,
        ShowModels,
        CheckForUpdates
    ]
);
#[cfg(target_os = "macos")]
actions!(captionflow, [Hide]);

#[derive(Clone, Copy)]
struct Palette {
    background: Hsla,
    panel: Hsla,
    text: Hsla,
    muted: Hsla,
    line: Hsla,
    button: Hsla,
    card: Hsla,
    control: Hsla,
    control_on: Hsla,
    menu: Hsla,
    menu_line: Hsla,
    accent: Hsla,
}
impl Palette {
    fn new(dark: bool) -> Self {
        let values = if dark {
            [
                0x25272b, 0x202226, 0xf2f3f5, 0xa9afb9, 0x3b3e44, 0x34373e, 0x2b2e33, 0x1b1d21,
                0x4a4e56, 0x2c2f35, 0x43474e, 0x2f6fe8,
            ]
        } else {
            [
                0xf5f6f8, 0xebeef2, 0x202631, 0x646e7c, 0xd9dde4, 0xffffff, 0xffffff, 0xe3e6eb,
                0xffffff, 0xfbfbfc, 0xd3d6dc, 0x2f6fe8,
            ]
        };
        let [
            background,
            panel,
            text,
            muted,
            line,
            button,
            card,
            control,
            control_on,
            menu,
            menu_line,
            accent,
        ] = values.map(|v| rgb(v).into());
        Self {
            background,
            panel,
            text,
            muted,
            line,
            button,
            card,
            control,
            control_on,
            menu,
            menu_line,
            accent,
        }
    }
}
fn string(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn color(v: &Value) -> Hsla {
    gpui::Rgba {
        r: v["r"].as_f64().unwrap_or(0.) as f32,
        g: v["g"].as_f64().unwrap_or(0.) as f32,
        b: v["b"].as_f64().unwrap_or(0.) as f32,
        a: v["a"].as_f64().unwrap_or(1.) as f32,
    }
    .into()
}
struct CaptionFlow {
    margin: f32,
    translation_scale: f32,
    final_only: std::collections::BTreeSet<String>,
    calibrating: bool,
    calibration: Option<String>,
    profile: &'static str,
    audience: bool,
    frozen: Option<Rc<document::LiveState>>,
    focus: FocusHandle,
    engine: Rc<Engine>,
    state: Value,
    tab: usize,
    panel: bool,
    fullscreen_panel: bool,
    bar_hover: bool,
    fullscreen: bool,
    controls_until: Option<Instant>,
    controls_shown: bool,
    caption_presentation: HashMap<&'static str, Value>,
    picker: Option<String>,
    picker_closed: Option<(String, Instant)>,
    quitting: bool,
    copied_until: Option<Instant>,
    live_version: u64,
    history_version: u64,
    history_view: Option<history_view::HistoryView>,
    presentation: canvas::PresentationState,
    updates: updater::Updates,
    update_status: updater::Status,
    installing_update: bool,
    offline_only: bool,
    custom_language: Option<String>,
}
impl CaptionFlow {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        engine: Rc<Engine>,
        offline_only: bool,
        initial: Option<Value>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let audience = initial.is_some();
        let state = initial.or_else(|| engine.poll()).unwrap_or(json!({}));
        Self {
            margin: 0.065,
            translation_scale: 1.,
            final_only: paths::data_directory()
                .and_then(|d| std::fs::read(d.join("final-only.json")).ok())
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
            calibrating: false,
            calibration: None,
            profile: "Automatic",
            audience,
            frozen: None,
            focus,
            engine,
            state,
            tab: 0,
            panel: true,
            fullscreen_panel: false,
            bar_hover: false,
            fullscreen: false,
            controls_until: None,
            controls_shown: true,
            caption_presentation: HashMap::new(),
            picker: None,
            picker_closed: None,
            quitting: false,
            copied_until: None,
            live_version: document::LIVE.lock().unwrap().version,
            history_version: history::HISTORY.lock().unwrap().version,
            history_view: None,
            presentation: Default::default(),
            updates: updater::Updates::new(),
            update_status: Default::default(),
            installing_update: false,
            offline_only,
            custom_language: None,
        }
    }
    fn open_audience(&self, cx: &mut Context<Self>) {
        let owner = cx.entity();
        let margin = self.margin;
        let scale = self.translation_scale;
        let initial = self.state.clone();
        let engine = self.engine.clone();
        let offline = self.offline_only;
        let frozen = self.frozen.clone();
        let result = cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("CaptionFlow Audience".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut view = Self::new(window, cx, engine, offline, Some(initial));
                    view.margin = margin;
                    view.translation_scale = scale;
                    view.frozen = frozen;
                    cx.observe(&owner, |this, owner, cx| {
                        let parent = owner.read(cx);
                        if parent.frozen.is_none() {
                            this.state = parent.state.clone();
                        }
                        this.margin = parent.margin;
                        this.translation_scale = parent.translation_scale;
                        this.frozen = parent.frozen.clone();
                        cx.notify();
                    })
                    .detach();
                    view
                })
            },
        );
        if let Err(e) = result {
            eprintln!("Cannot open audience window: {e}");
        }
    }

    fn start_polling(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if let Some(state) = this.engine.poll()
                            && this.state != state
                        {
                            this.state = state;
                            cx.notify();
                        }
                        let clear_after = this.state["preferences"]["captionClearAfter"]
                            .as_u64()
                            .unwrap_or(0);
                        let live_version = {
                            let mut live = document::LIVE.lock().unwrap();
                            live.clear_if_idle(clear_after);
                            live.version
                        };
                        if this.live_version != live_version {
                            this.live_version = live_version;
                            cx.notify();
                        }
                        let history_version = history::HISTORY.lock().unwrap().version;
                        if this.history_version != history_version {
                            this.history_version = history_version;
                            cx.notify();
                        }
                        if this
                            .copied_until
                            .is_some_and(|until| Instant::now() >= until)
                        {
                            this.copied_until = None;
                            cx.notify();
                        }
                        if this.controls_shown != this.controls_visible() {
                            cx.notify();
                        }
                        this.updates.set_online(
                            !this.offline_only && !this.flag("offlineOnly") && this.flag("online"),
                        );
                        let status = this.updates.status();
                        if this.update_status != status {
                            this.update_status = status;
                            cx.notify();
                        }
                        if this.quitting && this.flag("shutdownComplete") {
                            if this.installing_update
                                && let Err(error) = this.updates.launch_helper()
                            {
                                this.updates.failed(error.to_string());
                                this.quitting = false;
                                this.installing_update = false;
                                return true;
                            }
                            cx.quit();
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }
    fn flag(&self, key: &str) -> bool {
        self.state[key].as_bool().unwrap_or(false)
    }
    fn command(&mut self, mut value: Value, cx: &mut Context<Self>) {
        if matches!(value["type"].as_str(), Some("start" | "transcribeFile")) {
            value["profile"] = json!(self.profile);
            value["final_only"] = json!(self.final_only);
        }
        self.engine.command(value);
        if let Some(state) = self.engine.poll() {
            self.state = state;
        }
        self.picker = None;
        cx.notify();
    }
    fn listen(&mut self, cx: &mut Context<Self>) {
        if self.flag("stopping") || self.flag("installing") {
            return;
        }
        let active = self.flag("active");
        if !active {
            self.history_view = None;
            self.frozen = None;
        }
        self.command(json!({"type": if active { "stop" } else { "start" }}), cx);
    }
    fn update_app(&mut self, cx: &mut Context<Self>) {
        if self.offline_only || self.flag("offlineOnly") {
            return;
        }
        match self.update_status.phase.as_str() {
            "available" => self.updates.download(),
            "ready" => {
                self.installing_update = true;
                self.request_quit(cx);
            }
            "checking" | "downloading" => {}
            _ => self.updates.check(),
        }
        cx.notify();
    }
    fn request_quit(&mut self, cx: &mut Context<Self>) {
        self.quitting = true;
        self.command(json!({"type":"shutdown"}), cx);
    }
    fn can_copy(&self) -> bool {
        history::HISTORY.lock().unwrap().has_text()
            || document::LIVE.lock().unwrap().has_text()
            || self.state["original"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
            || self.state["translations"]
                .as_object()
                .is_some_and(|translations| {
                    translations
                        .values()
                        .any(|value| value.as_str().is_some_and(|text| !text.trim().is_empty()))
                })
    }
    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &mut self.history_view {
            view.copy_original(cx);
            return;
        }
        let transcript = history::HISTORY.lock().unwrap().current();
        let live = document::LIVE.lock().unwrap();
        let preferences = &self.state["preferences"];
        let mut lanes: Vec<String> = Vec::new();
        if preferences["displayMode"] != "Translation" {
            let text = match &transcript {
                Some(transcript) => transcript.original.clone(),
                None => live
                    .original
                    .plain_text(document::PresentationMode::Transcript),
            };
            lanes.push(text);
        }
        if preferences["displayMode"] != "Original" {
            for language in preferences["targets"].as_array().into_iter().flatten() {
                let language = language.as_str().unwrap_or("");
                let text = match &transcript {
                    Some(transcript) => transcript
                        .translations
                        .get(language)
                        .cloned()
                        .unwrap_or_default(),
                    None => live
                        .translations
                        .get(language)
                        .map(|doc| doc.plain_text(document::PresentationMode::Transcript))
                        .unwrap_or_default(),
                };
                lanes.push(text);
            }
        }
        drop(live);
        lanes.retain(|lane| !lane.trim().is_empty());
        if lanes.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(lanes.join("\n\n")));
        self.copied_until = Some(Instant::now() + Duration::from_secs(2));
        cx.notify();
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        if !self.flag("active") {
            history::HISTORY.lock().unwrap().clear_current();
            self.history_view = None;
        }
        self.command(json!({"type":"preview"}), cx);
    }
    fn button(
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        disabled: bool,
        p: Palette,
    ) -> gpui::Stateful<Div> {
        div()
            .id(id)
            .px_3()
            .py_1p5()
            .rounded_md()
            .cursor_pointer()
            .text_size(px(12.))
            .bg(if primary {
                rgb(0x2468d8).into()
            } else {
                p.button
            })
            .text_color(if primary {
                rgb(0xffffff).into()
            } else {
                p.text
            })
            .when(disabled, |el| el.opacity(0.45).cursor_default())
            .when(!disabled, |el| {
                el.hover(move |s| {
                    s.bg(if primary {
                        rgb(0x1b59bd).into()
                    } else {
                        p.line
                    })
                })
            })
            .child(label.into())
    }
}
impl Render for CaptionFlow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.audience {
            let canvas = self.render_canvas(window, false, 0., 0., cx);
            return div()
                .size_full()
                .flex()
                .key_context("CaptionFlow")
                .track_focus(&self.focus)
                .on_action(|_: &Close, window, _| window.remove_window())
                .on_action(|_: &Fullscreen, window, _| window.toggle_fullscreen())
                .child(canvas)
                .into_any_element();
        }
        let p = Palette::new(matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ));
        let fullscreen = window.is_fullscreen();
        if fullscreen != self.fullscreen {
            self.fullscreen = fullscreen;
            self.fullscreen_panel = false;
            self.picker = None;
            self.controls_until = Some(Instant::now() + Duration::from_millis(2500));
        }
        let controls = self.controls_visible();
        self.controls_shown = controls;
        let toolbar = if fullscreen { 0. } else { focus::TOOLBAR };
        let panel = self.panel_visible();
        let content = if self.history_view.is_some() {
            self.render_history(p, cx).into_any_element()
        } else {
            self.render_canvas(
                window,
                controls,
                toolbar,
                if panel { focus::PANEL } else { 0. },
                cx,
            )
            .into_any_element()
        };
        let toast = self.toast(p, cx);
        div()
            .key_context("CaptionFlow")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.background)
            // Full screen at rest: hide the pointer too (it returns when moved).
            .when(fullscreen && !controls, |el| el.cursor(CursorStyle::None))
            .text_color(p.text)
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .on_mouse_move(cx.listener(|this, _, _, cx| this.reveal_controls(cx)))
            .on_action(cx.listener(|this, _: &Audience, _, cx| this.open_audience(cx)))
            .on_action(cx.listener(|this, _: &FreezeAudience, _, cx| {
                this.frozen = if this.frozen.is_some() {
                    None
                } else {
                    Some(Rc::new(document::LIVE.lock().unwrap().clone()))
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FinishNow, _, cx| {
                if this.flag("active") || this.flag("stopping") {
                    this.command(json!({"type":"finishNow"}), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Listen, _, cx| this.listen(cx)))
            .on_action(cx.listener(|this, _: &TranscribeAudioFile, _, cx| {
                if !this.flag("active") && !this.flag("installing") {
                    this.command(json!({"type":"transcribeFile"}), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DictationShortcut, _, cx| {
                this.command(json!({"type": "dictationShortcut"}), cx)
            }))
            .on_action(cx.listener(|this, _: &Preview, _, cx| this.preview(cx)))
            .on_action(cx.listener(|this, _: &CopyCaptions, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &ShowHistory, _, cx| this.toggle_history(cx)))
            .on_action(cx.listener(|this, _: &Inspector, _, cx| this.toggle_panel(cx)))
            .on_action(cx.listener(|this, _: &Privacy, _, cx| {
                if !this.offline_only && !this.flag("offlineOnly") {
                    this.command(json!({"type":"privacy"}), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Settings, _, cx| this.show_tab(2, cx)))
            .on_action(|_: &Fullscreen, window, _| window.toggle_fullscreen())
            .on_action(cx.listener(|this, _: &Close, _, cx| this.request_quit(cx)))
            .on_action(cx.listener(|this, _: &BackToLive, _, cx| {
                if this.history_view.take().is_some() {
                    cx.notify();
                } else {
                    this.back_to_live(None, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowCaptions, _, cx| this.set_layout(false, cx)))
            .on_action(cx.listener(|this, _: &ShowTranscript, _, cx| this.set_layout(true, cx)))
            .on_action(cx.listener(|this, _: &ShowStyle, _, cx| this.show_tab(0, cx)))
            .on_action(cx.listener(|this, _: &ShowLanguages, _, cx| this.show_tab(1, cx)))
            .on_action(cx.listener(|this, _: &ShowModels, _, cx| this.show_tab(2, cx)))
            .on_action(cx.listener(|this, _: &CheckForUpdates, _, cx| this.update_app(cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if let Some(v) = this
                    .history_view
                    .as_mut()
                    .filter(|v| v.searching || v.rename.is_some() || v.edit.is_some())
                {
                    v.searching = false;
                    v.rename = None;
                    v.edit = None;
                    v.query.clear();
                    v.hits = None;
                    cx.notify();
                } else if this.custom_language.take().is_some() {
                    cx.notify();
                } else {
                    this.handle_escape(window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if let Some(v) = this
                    .history_view
                    .as_mut()
                    .filter(|v| v.searching || v.rename.is_some() || v.edit.is_some())
                {
                    let key = &event.keystroke;
                    if v.edit.is_some() {
                        v.edit_key(key, cx);
                        cx.notify();
                        return;
                    }
                    let buf = v.rename.as_mut().unwrap_or(&mut v.query);
                    match key.key.as_str() {
                        "enter" => v.submit_input(),
                        "backspace" => {
                            buf.pop();
                        }
                        "v" if key.modifiers.platform || key.modifiers.control => {
                            if let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            {
                                buf.extend(
                                    text.chars()
                                        .filter(|c| !c.is_control())
                                        .take(120usize.saturating_sub(buf.chars().count())),
                                );
                            }
                        }
                        _ if !key.modifiers.control
                            && !key.modifiers.platform
                            && buf.chars().count() < 120 =>
                        {
                            if let Some(ch) = key
                                .key_char
                                .as_ref()
                                .filter(|s| !s.chars().any(char::is_control))
                            {
                                buf.push_str(ch);
                            }
                        }
                        _ => {}
                    }
                    cx.notify();
                    return;
                }
                if let Some(buf) = this.custom_language.as_mut() {
                    match event.keystroke.key.as_str() {
                        "enter" => {
                            let submitted = buf.trim().to_owned();
                            this.custom_language = None;
                            if !submitted.is_empty() && submitted.len() <= 80 {
                                this.command(
                                    json!({"type": "edit", "key": "language", "value": submitted}),
                                    cx,
                                );
                            } else {
                                cx.notify();
                            }
                        }
                        "escape" => {
                            this.custom_language = None;
                            cx.notify();
                        }
                        "backspace" => {
                            buf.pop();
                            cx.notify();
                        }
                        _ => {
                            if !event.keystroke.modifiers.control
                                && !event.keystroke.modifiers.platform
                                && let Some(ch) = &event.keystroke.key_char
                                && !ch.chars().any(char::is_control)
                                && buf.len() + ch.len() <= 80
                            {
                                buf.push_str(ch);
                                cx.notify();
                            }
                        }
                    }
                }
            }))
            .when(!fullscreen, |el| el.child(self.control_bar(p, window, cx)))
            .when(self.frozen.is_some(), |el| {
                el.child(
                    Self::button("unfreeze", "Audience paused · Resume", true, false, p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.frozen = None;
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(content)
                    .when(panel, |el| el.child(self.inspector(p, cx))),
            )
            .children(toast)
            .when(fullscreen && controls, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(26.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(self.control_bar(p, window, cx)),
                )
            })
            .into_any_element()
    }
}
fn main() {
    if updater::run_helper() {
        return;
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    Application::new().run(|cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-w", Close, Some("CaptionFlow")),
            KeyBinding::new("cmd-r", Listen, Some("CaptionFlow")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-o", TranscribeAudioFile, Some("CaptionFlow")),
            KeyBinding::new("cmd-shift-p", Preview, Some("CaptionFlow")),
            KeyBinding::new("cmd-alt-i", Inspector, Some("CaptionFlow")),
            KeyBinding::new("ctrl-cmd-f", Fullscreen, Some("CaptionFlow")),
            KeyBinding::new("cmd-shift-c", CopyCaptions, Some("CaptionFlow")),
            KeyBinding::new("cmd-shift-a", Audience, Some("CaptionFlow")),
            KeyBinding::new("cmd-shift-f", FreezeAudience, Some("CaptionFlow")),
            KeyBinding::new("cmd-shift-h", ShowHistory, Some("CaptionFlow")),
            KeyBinding::new("cmd-,", Settings, Some("CaptionFlow")),
            KeyBinding::new("escape", Escape, Some("CaptionFlow")),
            KeyBinding::new("cmd-down", BackToLive, Some("CaptionFlow")),
            KeyBinding::new("cmd-1", ShowCaptions, Some("CaptionFlow")),
            KeyBinding::new("cmd-2", ShowTranscript, Some("CaptionFlow")),
            KeyBinding::new("cmd-3", ShowStyle, Some("CaptionFlow")),
            KeyBinding::new("cmd-4", ShowLanguages, Some("CaptionFlow")),
            KeyBinding::new("cmd-5", ShowModels, Some("CaptionFlow")),
        ]);
        let executable = std::env::current_exe().expect("app executable path");
        let offline_only = paths::is_offline_only(executable.parent());
        let mut app_menu_items = vec![MenuItem::action("Settings…", Settings)];
        if !offline_only {
            app_menu_items.push(MenuItem::action("Privacy & Sharing…", Privacy));
            app_menu_items.push(MenuItem::action("Check for Updates…", CheckForUpdates));
        }
        app_menu_items.push(MenuItem::separator());
        #[cfg(target_os = "macos")]
        app_menu_items.push(MenuItem::action("Hide CaptionFlow", Hide));
        app_menu_items.push(MenuItem::action("Quit CaptionFlow", Quit));
        cx.set_menus(vec![
            Menu {
                name: "CaptionFlow".into(),
                items: app_menu_items,
            },
            Menu {
                name: "Session".into(),
                items: vec![
                    MenuItem::action("Start or Stop Listening", Listen),
                    #[cfg(target_os = "macos")]
                    MenuItem::action("Transcribe Audio File…", TranscribeAudioFile),
                    #[cfg(target_os = "macos")]
                    MenuItem::action("Dictation Shortcut…", DictationShortcut),
                    MenuItem::action("Finish Now and Cancel Pending Captions", FinishNow),
                    MenuItem::action("Preview Appearance", Preview),
                    MenuItem::separator(),
                    MenuItem::action("Copy Transcript", CopyCaptions),
                    MenuItem::action("Transcript History", ShowHistory),
                    MenuItem::action("Back to Live", BackToLive),
                ],
            },
            Menu {
                name: "View".into(),
                items: vec![
                    MenuItem::action("Open Audience Window", Audience),
                    MenuItem::action("Pause or Resume Audience", FreezeAudience),
                    MenuItem::action("Captions", ShowCaptions),
                    MenuItem::action("Transcript", ShowTranscript),
                    MenuItem::separator(),
                    MenuItem::action("Style", ShowStyle),
                    MenuItem::action("Languages", ShowLanguages),
                    MenuItem::action("Models", ShowModels),
                    MenuItem::separator(),
                    MenuItem::action("Show or Hide Settings", Inspector),
                    MenuItem::action("Enter or Exit Full Screen", Fullscreen),
                ],
            },
            Menu {
                name: "Window".into(),
                items: vec![MenuItem::action("Close Window", Close)],
            },
        ]);
        #[cfg(target_os = "macos")]
        let library = executable
            .parent()
            .unwrap()
            .join("../Frameworks/libCaptionFlowEngine.dylib");
        #[cfg(not(target_os = "macos"))]
        let library = executable.parent().unwrap().to_path_buf();
        let engine = Rc::new(Engine::load(&library).expect("load the bundled CaptionFlow engine"));
        let quit_engine = engine.clone();
        cx.on_action(move |_: &Quit, _| quit_engine.command(json!({"type":"quit"})));
        #[cfg(target_os = "macos")]
        cx.on_action(|_: &Hide, cx| cx.hide());
        let smoke_test = std::env::args().any(|arg| arg == "--smoke-test");
        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(540.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("CaptionFlow".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(18.), px(22.))),
                }),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| CaptionFlow::new(window, cx, engine, offline_only, None));
                view.update(cx, |_, cx| CaptionFlow::start_polling(cx));
                if smoke_test {
                    view.update(cx, |this, cx| {
                        this.command(json!({"type":"preview"}), cx);
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            this.update(cx, |this, cx| this.request_quit(cx)).ok();
                        })
                        .detach();
                    });
                }
                let handle = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    handle.update(cx, |this, cx| this.request_quit(cx)).ok();
                    false
                });
                view
            },
        )
        .expect("open CaptionFlow window");
        cx.activate(true);
    });
}
