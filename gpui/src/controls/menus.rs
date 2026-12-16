use super::*;
impl CaptionFlow {
    pub(crate) fn toggle_picker(&mut self, key: &str, disabled: bool, cx: &mut Context<Self>) {
        if disabled {
            return;
        }
        if let Some((closed, at)) = &self.picker_closed
            && closed == key
            && at.elapsed() < Duration::from_millis(250)
        {
            self.picker_closed = None;
            return;
        }
        self.picker = if self.picker.as_deref() == Some(key) {
            None
        } else {
            Some(key.to_owned())
        };
        cx.notify();
    }

    /// The floating menu surface. Clicking anywhere outside closes it.
    pub(crate) fn menu_panel(
        &self,
        key: &str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = key.to_owned();
        div()
            .id(SharedString::from(format!("menu-{key}")))
            .occlude()
            .min_w(px(200.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .p(px(5.))
            .rounded(px(10.))
            .bg(p.menu)
            .border_1()
            .border_color(p.menu_line)
            .shadow_lg()
            .text_size(px(13.))
            .text_color(p.text)
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if this.picker.as_deref() == Some(key.as_str()) {
                    this.picker = None;
                    this.picker_closed = Some((key.clone(), Instant::now()));
                    cx.notify();
                }
            }))
    }

    fn option_menu(
        &self,
        key: &str,
        options: &[Value],
        value: &Value,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.menu_panel(key, p, cx)
            .children(options.iter().enumerate().map(|(i, option)| {
                let chosen = option["value"].clone();
                let key = key.to_owned();
                menu_item(
                    SharedString::from(format!("option-{key}-{i}")),
                    chosen == *value,
                    string(&option["label"]),
                    None,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.command(json!({"type":"set","key":key,"value":chosen}), cx)
                }))
            }))
    }

    /// A Mac-style pop-up button that opens a checkmarked menu below itself.
    pub(crate) fn popup(
        &self,
        key: &str,
        options: &[Value],
        value: &Value,
        disabled: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.picker.as_deref() == Some(key) && !disabled;
        let trigger_key = key.to_owned();
        div()
            .relative()
            .flex_none()
            .child(
                div()
                    .id(SharedString::from(format!("popup-{key}")))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(24.))
                    .px(px(8.))
                    .max_w(px(196.))
                    .rounded(px(6.))
                    .bg(if open { p.control_on } else { p.control })
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .when(disabled, |el| el.opacity(0.45))
                    .when(!disabled, |el| {
                        el.cursor_pointer().hover(move |s| s.bg(p.control_on))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(option_label(options, value)),
                    )
                    .child(div().text_size(px(9.)).text_color(p.muted).child("▼"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_picker(&trigger_key, disabled, cx)
                    })),
            )
            .when(open, |el| {
                el.child(div().absolute().top(relative(1.)).right_0().child(overlay(
                    Corner::TopRight,
                    4.,
                    self.option_menu(key, options, value, p, cx),
                )))
            })
    }
}
