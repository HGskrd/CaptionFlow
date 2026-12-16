use super::*;
impl CaptionFlow {
    pub(crate) fn section_group(&self, section: &Value, p: Palette, cx: &mut Context<Self>) -> Div {
        let fields = section["fields"].as_array().cloned().unwrap_or_default();
        let note = section["note"].as_str().unwrap_or("").trim().to_owned();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .px_1()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.muted)
                    .child(string(&section["title"])),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .overflow_hidden()
                    .children(fields.iter().enumerate().map(|(i, field)| {
                        div()
                            .when(i > 0, |el| el.border_t_1().border_color(p.line))
                            .child(self.field_row(field, p, cx))
                    })),
            )
            .when(!note.is_empty(), |el| {
                el.child(
                    div()
                        .px_1()
                        .text_size(px(11.))
                        .text_color(p.muted)
                        .child(note),
                )
            })
    }

    pub(crate) fn inspector(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let sections = self.state["sections"][self.tab]
            .as_array()
            .cloned()
            .unwrap_or_default();
        div()
            .w(px(340.))
            .h_full()
            .flex_none()
            .bg(p.panel)
            .border_l_1()
            .border_color(p.line)
            .flex()
            .flex_col()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths = paths
                    .paths()
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect::<Vec<_>>();
                this.command(json!({"type":"dropRoots","paths":paths}), cx)
            }))
            .child(
                div().p_3().child(
                    div()
                        .flex()
                        .p(px(2.))
                        .rounded(px(8.))
                        .bg(p.control)
                        .children(
                            ["Style", "Languages", "Models"]
                                .into_iter()
                                .enumerate()
                                .map(|(i, title)| {
                                    let on = self.tab == i;
                                    div()
                                        .id(("tab", i))
                                        .flex_1()
                                        // Flex centring: a hover style resets text alignment.
                                        .flex()
                                        .justify_center()
                                        .py(px(4.))
                                        .rounded(px(6.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(on, |el| el.bg(p.control_on).shadow_sm())
                                        .when(!on, |el| {
                                            el.text_color(p.muted)
                                                .cursor_pointer()
                                                .hover(move |s| s.text_color(p.text))
                                        })
                                        .child(title)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.tab = i;
                                            this.picker = None;
                                            cx.notify();
                                        }))
                                }),
                        ),
                ),
            )
            .child(
                div()
                    .id(("inspector-scroll", self.tab))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap(px(18.))
                    .children(
                        sections
                            .iter()
                            .map(|section| self.section_group(section, p, cx)),
                    ),
            )
    }
}
