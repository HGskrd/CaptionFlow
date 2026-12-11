use super::{CaptionFlow, Palette, color};
use crate::document::{
    CaptionLineLayout, LIVE, LayoutLine, LiveCaptionDocument, PresentationMode,
    TranscriptScrollPosition, anchor_at, position_for,
};
use gpui::{
    Animation, AnimationExt, Context, Div, FontWeight, ScrollWheelEvent, SharedString, TextRun,
    UniformListScrollHandle, Window, div, font, point, prelude::*, px, relative, uniform_list,
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct PresentationState {
    session: u64,
    modes: Vec<String>,
    layouts: HashMap<String, CaptionLineLayout>,
    lane_modes: HashMap<String, PresentationMode>,
    scrolls: HashMap<String, UniformListScrollHandle>,
    local_positions: HashMap<String, TranscriptScrollPosition>,
    linked_position: TranscriptScrollPosition,
    linked: bool,
    pending_scroll: HashSet<String>,
    motions: HashMap<String, LineMotion>,
}

struct LineMotion {
    from: f32,
    to: f32,
    began: Instant,
    generation: usize,
}

impl LineMotion {
    fn position(&self) -> f32 {
        let progress = (self.began.elapsed().as_secs_f32() / 0.16).min(1.);
        self.from + (self.to - self.from) * (1. - (1. - progress).powi(3))
    }
}

fn speaker_color(speaker: &str, light_background: bool) -> gpui::Hsla {
    let hash = speaker.bytes().fold(2166136261u32, |hash, byte| {
        (hash ^ byte as u32).wrapping_mul(16777619)
    });
    let hues = [0.56, 0.09, 0.77, 0.36, 0.94, 0.49, 0.16, 0.66];
    gpui::Hsla {
        h: hues[(hash as usize) % hues.len()],
        s: 0.72,
        l: if light_background { 0.34 } else { 0.73 },
        a: 1.,
    }
}

fn render_line(
    row: &LayoutLine,
    speaker: Option<&str>,
    entering: &HashSet<String>,
    key: &str,
    line_height: f32,
    animate: bool,
    light_background: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(SharedString::from(key.to_owned()))
        .flex()
        .h(px(line_height))
        .flex_none()
        .line_height(px(line_height))
        .when_some(speaker.filter(|s| !s.is_empty()), |el, speaker| {
            el.text_color(speaker_color(speaker, light_background))
        })
        .children(row.words.iter().map(|word| {
            let id = format!("{key}/{}", word.id);
            let element = div()
                .id(SharedString::from(id.clone()))
                .opacity(match word.confidence {
                    crate::document::Stability::Final => 1.,
                    crate::document::Stability::Repeated => 0.94,
                    crate::document::Stability::Draft => 0.82,
                })
                .w(px(word.width))
                .h(px(line_height))
                .flex_none()
                .whitespace_nowrap()
                .child(word.text.clone());
            if animate && entering.contains(&word.id) {
                element
                    .with_animation(
                        SharedString::from(format!("appear/{id}")),
                        Animation::new(Duration::from_millis(100)),
                        |el, t| el.opacity(t),
                    )
                    .into_any_element()
            } else {
                element.into_any_element()
            }
        }))
}

impl CaptionFlow {
    pub(super) fn back_to_live(&mut self, lane: Option<&str>, cx: &mut Context<Self>) {
        if self.presentation.linked || lane.is_none() {
            self.presentation.linked_position = TranscriptScrollPosition::default();
            self.presentation.local_positions.clear();
        } else if let Some(lane) = lane {
            self.presentation
                .local_positions
                .insert(lane.to_owned(), TranscriptScrollPosition::default());
        }
        cx.notify();
    }

    pub(super) fn render_canvas(
        &mut self,
        window: &Window,
        chrome: bool,
        top_inset: f32,
        right_inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let preferences = &self.state["preferences"];
        let display_mode = preferences["displayMode"].as_str().unwrap_or("Both");
        let original_mode = PresentationMode::from_str(
            preferences["captionPresentation"]
                .as_str()
                .unwrap_or("Rolling lines"),
        );
        let translation_mode = PresentationMode::from_str(
            preferences["translationPresentation"]
                .as_str()
                .unwrap_or("Phrase blocks"),
        );
        let visible_lines = preferences["captionVisibleLines"]
            .as_u64()
            .unwrap_or(3)
            .clamp(2, 4) as usize;
        let targets: Vec<String> = preferences["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();

        let foreground = color(&preferences["foreground"]);
        let background = color(&preferences["background"]);
        let light_background = preferences["background"]["r"].as_f64().unwrap_or(0.) * 0.2126
            + preferences["background"]["g"].as_f64().unwrap_or(0.) * 0.7152
            + preferences["background"]["b"].as_f64().unwrap_or(0.) * 0.0722
            > 0.5;
        let font_size = preferences["fontSize"].as_f64().unwrap_or(54.) as f32;
        let typeface = preferences["typeface"].as_str().unwrap_or("System");
        let system_font = typeface == "System";
        let family = if system_font {
            if cfg!(target_os = "windows") {
                "Segoe UI".to_owned()
            } else {
                ".SystemUIFont".to_owned()
            }
        } else {
            typeface.to_owned()
        };
        let weight = if system_font {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        };
        let reduce_motion = self.state["reduceMotion"].as_bool().unwrap_or(false);
        let animate = preferences["captionGentleAnimation"]
            .as_bool()
            .unwrap_or(true)
            && !reduce_motion;

        let mut selected_font = font(SharedString::from(family.clone()));
        selected_font.weight = weight;

        let sample_run = TextRun {
            len: 2,
            font: selected_font.clone(),
            color: foreground,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let sample =
            window
                .text_system()
                .shape_line("Ag".into(), px(font_size), &[sample_run], None);
        let measured_line_height =
            (f32::from(sample.ascent) + f32::from(sample.descent)).ceil() + 5.0;
        let line_height = measured_line_height.max((font_size * 1.2).ceil());

        let mut lane_specs: Vec<(String, PresentationMode)> = Vec::new();
        if display_mode != "Translation" {
            lane_specs.push(("original".to_owned(), original_mode));
        }
        if display_mode != "Original" {
            for language in &targets {
                lane_specs.push((format!("translation:{language}"), translation_mode));
            }
        }

        let linked = display_mode == "Both"
            && !targets.is_empty()
            && original_mode == PresentationMode::Transcript
            && translation_mode == PresentationMode::Transcript;
        if self.presentation.linked != linked {
            self.presentation.linked = linked;
            self.presentation.linked_position = TranscriptScrollPosition::default();
            self.presentation.local_positions.clear();
        }

        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - right_inset).max(1.);
        let height = (f32::from(viewport.height) - top_inset).max(1.);
        let padding = (width * self.margin).max(24.);
        let usable = (width - padding * 2.).max(1.);
        let lane_height = ((height - 64. - lane_specs.len().saturating_sub(1) as f32 * 32.)
            / lane_specs.len().max(1) as f32)
            .max(font_size * 1.5);
        let capacity = ((lane_height / line_height) as usize)
            .min(visible_lines)
            .max(1);

        let guard = LIVE.lock().unwrap();
        let live = if self.audience {
            self.frozen.as_deref().unwrap_or(&guard)
        } else {
            &guard
        };
        let session = live.session_id;
        let modes: Vec<String> = lane_specs
            .iter()
            .map(|(id, mode)| format!("{id}:{}", mode.as_str()))
            .collect();
        if session != self.presentation.session || modes != self.presentation.modes {
            self.presentation.session = session;
            self.presentation.modes = modes;
            self.presentation.motions.clear();
            self.presentation.layouts.clear();
            self.presentation.lane_modes.clear();
            self.presentation.linked_position = TranscriptScrollPosition::default();
            self.presentation.local_positions.clear();
        }

        let timeline = live.original.utterance_ids();
        let empty_doc = LiveCaptionDocument::new();

        let measure = |value: &str| {
            let flat = value.replace(['\n', '\r'], " ");
            let run = TextRun {
                len: flat.len(),
                font: selected_font.clone(),
                color: foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            f32::from(
                window
                    .text_system()
                    .shape_line(flat.into(), px(font_size), &[run], None)
                    .width,
            )
        };

        let p = Palette::new(matches!(
            window.appearance(),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        ));

        let mut rendered = Vec::new();
        let mut visible_motion_keys = HashSet::new();
        let mut all_empty = true;

        for (id, mode) in &lane_specs {
            let mode = *mode;
            let scale = if id == "original" {
                1.0
            } else {
                self.translation_scale
            };
            let font_size = font_size * scale;
            let line_height = line_height * scale;
            let capacity = if scale == 1.0 {
                capacity
            } else {
                ((lane_height / line_height) as usize)
                    .min(visible_lines)
                    .max(1)
            };
            let font_key = format!("{family}:{font_size}");
            let measure = |value: &str| measure(value) * scale;
            if self.presentation.lane_modes.get(id) != Some(&mode) {
                self.presentation.lane_modes.insert(id.clone(), mode);
                self.presentation.layouts.remove(id);
                self.presentation
                    .local_positions
                    .insert(id.clone(), TranscriptScrollPosition::default());
            }

            let lane_key = format!("{session}/{id}");
            let pane = div()
                .id(SharedString::from(format!("lane/{lane_key}")))
                .h(px(lane_height))
                .w_full()
                .flex_none()
                .font_family(SharedString::from(family.clone()))
                .font_weight(weight)
                .text_size(px(font_size))
                .text_color(foreground);

            if mode == PresentationMode::Classic {
                let text = if id == "original" {
                    self.state["classicOriginal"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| live.original.plain_text(PresentationMode::Rolling))
                } else {
                    let lang = id.strip_prefix("translation:").unwrap_or(id);
                    self.state["classicTranslations"][lang]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            live.translations
                                .get(lang)
                                .map(|d| d.plain_text(PresentationMode::Phrase))
                                .unwrap_or_default()
                        })
                };
                if !text.is_empty() {
                    all_empty = false;
                }
                let cap = capacity.clamp(1, 3);
                let lines = super::captions::page(&text, usable, cap, measure);
                rendered.push(
                    pane.flex()
                        .flex_col()
                        .justify_center()
                        .overflow_hidden()
                        .child(div().h(px(cap as f32 * line_height)).flex_none().children(
                            lines.into_iter().map(|line| {
                                div()
                                    .h(px(line_height))
                                    .line_height(px(line_height))
                                    .whitespace_nowrap()
                                    .child(line)
                            }),
                        ))
                        .into_any_element(),
                );
            } else {
                let doc: &LiveCaptionDocument = if id == "original" {
                    &live.original
                } else {
                    let lang = id.strip_prefix("translation:").unwrap_or(id);
                    live.translations.get(lang).unwrap_or(&empty_doc)
                };

                let layout = self.presentation.layouts.entry(id.clone()).or_default();
                layout.update(doc, mode, usable, line_height, &font_key, measure);

                if !layout.lines.is_empty() {
                    all_empty = false;
                }

                if mode == PresentationMode::Transcript {
                    let handle = self
                        .presentation
                        .scrolls
                        .entry(id.clone())
                        .or_default()
                        .clone();
                    let base = handle.0.borrow().base_handle.clone();
                    let position = if linked {
                        &self.presentation.linked_position
                    } else {
                        self.presentation
                            .local_positions
                            .get(id)
                            .unwrap_or(&self.presentation.linked_position)
                    };
                    let follows = position.follows_live;
                    let offset = position
                        .anchor
                        .as_ref()
                        .and_then(|anchor| position_for(anchor, &layout.spans, &timeline))
                        .unwrap_or(0.0);
                    let pending = position.anchor.as_ref().is_some_and(|anchor| {
                        linked
                            && timeline.iter().any(|item| item == &anchor.caption_id)
                            && !layout
                                .spans
                                .iter()
                                .any(|span| span.caption_id == anchor.caption_id)
                    });

                    if follows {
                        base.scroll_to_bottom();
                    } else {
                        base.set_offset(point(px(0.), px(-offset)));
                    }

                    let footer = if chrome { 28. } else { 0. };
                    let list_id = SharedString::from(format!("transcript/{lane_key}"));
                    let row_key = lane_key.clone();
                    let rows = layout.lines.clone();
                    let entering = layout.entering_words.clone();
                    let speakers = live.speakers.clone();

                    let list = uniform_list(list_id, rows.len(), move |range, _, _| {
                        range
                            .map(|index| {
                                let row = &rows[index];
                                let key = format!("{row_key}/{}", row.id);
                                let speaker = speakers.get(&row.caption_id).map(String::as_str);
                                render_line(
                                    row,
                                    speaker,
                                    &entering,
                                    &key,
                                    line_height,
                                    animate,
                                    light_background,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .h(px((lane_height - footer).max(1.)))
                    .w_full()
                    .track_scroll(handle)
                    .on_scroll_wheel(cx.listener({
                        let id = id.clone();
                        let base = base.clone();
                        move |this, _: &ScrollWheelEvent, window, cx| {
                            if this.presentation.linked {
                                this.presentation.linked_position.follows_live = false;
                            } else {
                                this.presentation
                                    .local_positions
                                    .entry(id.clone())
                                    .or_default()
                                    .follows_live = false;
                            }
                            if this.presentation.pending_scroll.insert(id.clone()) {
                                let lane = id.clone();
                                let handle = base.clone();
                                cx.on_next_frame(window, move |this, _, cx| {
                                    this.presentation.pending_scroll.remove(&lane);
                                    let offset = (-f32::from(handle.offset().y)).max(0.0);
                                    let anchor = this
                                        .presentation
                                        .layouts
                                        .get(&lane)
                                        .and_then(|layout| anchor_at(offset, &layout.spans));
                                    let pos = TranscriptScrollPosition {
                                        follows_live: false,
                                        anchor,
                                    };
                                    if this.presentation.linked {
                                        this.presentation.linked_position = pos;
                                    } else {
                                        this.presentation.local_positions.insert(lane, pos);
                                    }
                                    cx.notify();
                                });
                            }
                            cx.notify();
                        }
                    }));

                    let paused = !follows;
                    rendered.push(
                        pane.flex()
                            .flex_col()
                            .child(list)
                            .when(chrome, |el| {
                                el.child(
                                    div()
                                        .h(px(28.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .text_size(px(11.))
                                        .child(if pending {
                                            "This passage is not available yet."
                                        } else if linked {
                                            "Linked scrolling"
                                        } else {
                                            ""
                                        })
                                        .child(
                                            Self::button(
                                                SharedString::from(format!("live/{id}")),
                                                if paused { "Back to live" } else { "Live" },
                                                false,
                                                !paused,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener({
                                                    let id = id.clone();
                                                    move |this, _, _, cx| {
                                                        this.back_to_live(Some(&id), cx)
                                                    }
                                                }),
                                            ),
                                        ),
                                )
                            })
                            .into_any_element(),
                    );
                } else {
                    let visible_rows: &[LayoutLine] = match mode {
                        PresentationMode::Rolling => {
                            let start = layout.lines.len().saturating_sub(capacity);
                            &layout.lines[start..]
                        }
                        PresentationMode::Phrase => {
                            let start = if layout.lines.is_empty() {
                                0
                            } else {
                                (layout.lines.len() - 1) / capacity * capacity
                            };
                            &layout.lines[start..]
                        }
                        _ => &layout.lines,
                    };
                    let mut elements = Vec::new();
                    for (index, row) in visible_rows.iter().enumerate() {
                        let key = format!("{lane_key}/{}", row.id);
                        visible_motion_keys.insert(key.clone());
                        let top = index as f32 * line_height;
                        let motion =
                            self.presentation
                                .motions
                                .entry(key.clone())
                                .or_insert(LineMotion {
                                    from: top,
                                    to: top,
                                    began: Instant::now(),
                                    generation: 0,
                                });
                        if !animate {
                            motion.from = top;
                            motion.to = top;
                        } else if (motion.to - top).abs() > f32::EPSILON {
                            motion.from = motion.position();
                            motion.to = top;
                            motion.began = Instant::now();
                            motion.generation += 1;
                        }
                        let speaker = live.speakers.get(&row.caption_id).map(String::as_str);
                        let line_el = render_line(
                            row,
                            speaker,
                            &layout.entering_words,
                            &key,
                            line_height,
                            animate,
                            light_background,
                        )
                        .absolute()
                        .left_0()
                        .top(px(top));
                        if animate
                            && (motion.from - motion.to).abs() > f32::EPSILON
                            && motion.began.elapsed() < Duration::from_millis(160)
                        {
                            let from = motion.from;
                            let to = motion.to;
                            let generation = motion.generation;
                            elements.push(
                                line_el
                                    .with_animation(
                                        SharedString::from(format!("move/{key}/{generation}")),
                                        Animation::new(Duration::from_millis(160)),
                                        move |el, t| {
                                            el.top(px(from + (to - from) * (1. - (1. - t).powi(3))))
                                        },
                                    )
                                    .into_any_element(),
                            );
                        } else {
                            elements.push(line_el.into_any_element());
                        }
                    }
                    rendered.push(
                        pane.flex()
                            .flex_col()
                            .justify_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .relative()
                                    .h(px(capacity as f32 * line_height))
                                    .w_full()
                                    .flex_none()
                                    .overflow_hidden()
                                    .children(elements),
                            )
                            .into_any_element(),
                    );
                }
            }

            if chrome && let Some(content) = rendered.pop() {
                let label = if id == "original" {
                    "Original"
                } else {
                    id.strip_prefix("translation:").unwrap_or(id)
                };
                rendered.push(
                    div()
                        .relative()
                        .child(content)
                        .child(
                            // Sits in the left margin so it never covers caption text.
                            div()
                                .absolute()
                                .top(px(6.))
                                .right(relative(1.))
                                .pr(px(14.))
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(p.muted)
                                .child(label.to_owned()),
                        )
                        .into_any_element(),
                );
            }
        }
        drop(guard);

        self.presentation
            .motions
            .retain(|key, _| visible_motion_keys.contains(key));

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(background)
            .text_color(foreground)
            .overflow_hidden()
            .when(all_empty && !self.audience, |el| {
                el.flex().items_center().justify_center().child(
                    div().text_size(px(26.)).opacity(0.7).child(
                        if self.flag("busy") || self.flag("installing") {
                            self.state["phase"].as_str().unwrap_or("").to_owned()
                        } else if self.flag("listening") {
                            self.state["audioState"]
                                .as_str()
                                .unwrap_or("Listening…")
                                .to_owned()
                        } else {
                            "Ready to listen".to_owned()
                        },
                    ),
                )
            })
            .when(!all_empty, |el| {
                el.child(
                    div()
                        .id("canvas-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .child(
                            div()
                                .min_h_full()
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap_8()
                                .px(px(padding))
                                .py_8()
                                .children(rendered),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod speaker_tests {
    use super::*;
    #[test]
    fn colors_are_stable_across_lanes_and_adapt_to_background() {
        assert_eq!(speaker_color("1", false), speaker_color("1", false));
        assert_ne!(speaker_color("1", false), speaker_color("2", false));
        assert!(speaker_color("1", false).l > speaker_color("1", true).l);
    }
}
