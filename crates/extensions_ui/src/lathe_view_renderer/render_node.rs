use super::*;

impl ExtensionViewHost {
    pub(super) fn render_node(
        &self,
        view: &LatheView,
        index: u32,
        in_row: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = view.node(index);
        match &node.kind {
            NodeKind::Column => v_flex()
                .w_full()
                .when(index == 0, |root| root.size_full())
                .gap_1()
                .children(
                    node.children
                        .iter()
                        .map(|child| self.render_node(view, *child, false, window, cx)),
                )
                .into_any_element(),
            NodeKind::Row => h_flex()
                .w_full()
                .gap_1()
                .items_center()
                .children(
                    node.children
                        .iter()
                        .map(|child| self.render_node(view, *child, true, window, cx)),
                )
                .into_any_element(),
            // Grows into free space and shrinks to scroll when its parent has a
            // bounded height. `flex_1` would give it zero height inside a
            // column that sizes to its content.
            // Scrolls both ways. The inner column is as wide as its widest
            // row (and at least as wide as the scroll area), so long rows
            // scroll sideways instead of being cut off, and short rows still
            // fill the width.
            NodeKind::Scroll => v_flex()
                .id(("lathe-view-scroll", index as usize))
                .debug_selector(move || format!("lathe-view-scroll-{index}"))
                .w_full()
                .when(index == 0, |root| root.size_full())
                .flex_auto()
                .min_h_0()
                .items_start()
                .overflow_scroll()
                .child(
                    v_flex()
                        .debug_selector(move || format!("lathe-view-scroll-content-{index}"))
                        .min_w_full()
                        .flex_none()
                        .gap_1()
                        .whitespace_nowrap()
                        .children(
                            node.children
                                .iter()
                                .map(|child| self.render_node(view, *child, false, window, cx)),
                        ),
                )
                .into_any_element(),
            NodeKind::Text { text, style, tone } => {
                let color = tone_color(*tone);
                match style {
                    TextStyle::Heading => Headline::new(text.to_string())
                        .size(HeadlineSize::XSmall)
                        .color(color)
                        .into_any_element(),
                    TextStyle::Body => Label::new(text.to_string()).color(color).into_any_element(),
                    TextStyle::Muted => Label::new(text.to_string())
                        .color(if *tone == Tone::Neutral {
                            Color::Muted
                        } else {
                            color
                        })
                        .into_any_element(),
                    TextStyle::Code => Label::new(text.to_string())
                        .buffer_font(cx)
                        .color(color)
                        .into_any_element(),
                }
            }
            NodeKind::Badge { text, tone } => Chip::new(text.to_string())
                .label_color(tone_color(*tone))
                .into_any_element(),
            NodeKind::Button {
                id,
                label,
                icon,
                tooltip,
                disabled,
            } => {
                let on_click = cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.emit(id.clone(), ViewEvent::Clicked, cx)
                });
                let icon_spec = icon.as_deref().unwrap_or_default();
                let button = match icon_name(icon_spec) {
                    // No label: a compact icon button, muted unless toned, as
                    // in Lathe's own panels.
                    Some(icon) if label.is_empty() => {
                        let mut button = IconButton::new(element_id(&self.view_id, id), icon)
                            .icon_size(IconSize::Small)
                            .icon_color(icon_color(icon_spec, Color::Muted))
                            .disabled(*disabled)
                            .on_click(on_click);
                        if let Some(tooltip) = tooltip {
                            button = button.tooltip(Tooltip::text(tooltip.to_string()));
                        }
                        button.into_any_element()
                    }
                    icon => {
                        let mut button =
                            Button::new(element_id(&self.view_id, id), label.to_string())
                                .disabled(*disabled)
                                .on_click(on_click);
                        if let Some(icon) = icon {
                            button = button.start_icon(
                                Icon::new(icon)
                                    .size(IconSize::Small)
                                    .color(icon_color(icon_spec, Color::Default)),
                            );
                        }
                        if let Some(tooltip) = tooltip {
                            button = button.tooltip(Tooltip::text(tooltip.to_string()));
                        }
                        button.into_any_element()
                    }
                };
                self.focusable_wrapper(id, *disabled, ViewEvent::Clicked, button, cx)
            }
            kind @ NodeKind::ListItem { .. } => {
                let item = self.render_list_item(kind, cx);
                // In a row, a list item takes the room its siblings leave, so
                // its detail lines up at the right edge as it does in a column
                // instead of trailing the label.
                if in_row {
                    div().flex_1().min_w_0().child(item).into_any_element()
                } else {
                    item
                }
            }
            NodeKind::Checkbox {
                id,
                label,
                checked,
                disabled,
            } => {
                let checked = *checked;
                let checkbox = Checkbox::new(
                    element_id(&self.view_id, id),
                    if checked {
                        ToggleState::Selected
                    } else {
                        ToggleState::Unselected
                    },
                )
                .label(label.to_string())
                .disabled(*disabled)
                .on_click(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.emit(id.clone(), ViewEvent::Toggled(!checked), cx)
                }));
                self.focusable_wrapper(
                    id,
                    *disabled,
                    ViewEvent::Toggled(!checked),
                    checkbox.into_any_element(),
                    cx,
                )
            }
            NodeKind::TextInput { id, .. } => {
                let Some(input) = self.inputs.get(id) else {
                    return div().into_any_element();
                };
                let focus = input
                    .editor
                    .focus_handle(cx)
                    .tab_index(input.tab_index)
                    .tab_stop(!input.disabled);
                div()
                    .track_focus(&focus)
                    .debug_selector({
                        let id = id.clone();
                        move || format!("lathe-view-element-{id}")
                    })
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .on_action(cx.listener({
                        let id = id.clone();
                        move |this, _: &menu::Confirm, _, cx| this.submit_input(id.clone(), cx)
                    }))
                    .child(input.editor.clone())
                    .into_any_element()
            }
            NodeKind::Select {
                id,
                options,
                selected,
                placeholder,
                disabled,
            } => self.render_select(
                id,
                options,
                selected.as_deref(),
                placeholder.as_deref(),
                *disabled,
                window,
                cx,
            ),
            NodeKind::VirtualList { id, row_count, .. } => {
                let Some(state) = self.virtual_lists.get(id) else {
                    return div().into_any_element();
                };
                let list_id = id.clone();
                v_flex()
                    .debug_selector({
                        let id = id.clone();
                        move || format!("lathe-view-element-{id}")
                    })
                    .w_full()
                    .flex_auto()
                    .min_h_0()
                    .child(
                        uniform_list(
                            gpui::ElementId::Name(
                                format!("lathe-view-list:{}:{id}", self.view_id).into(),
                            ),
                            *row_count as usize,
                            cx.processor(move |this, range, _window, cx| {
                                this.render_rows(&list_id, range, cx)
                            }),
                        )
                        .track_scroll(&state.scroll)
                        .flex_grow_1(),
                    )
                    .into_any_element()
            }
            NodeKind::Progress { fraction, label } => {
                let label = label.as_ref().map(|label| {
                    Label::new(label.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                });
                match fraction {
                    Some(fraction) => v_flex()
                        .w_full()
                        .gap_1()
                        .children(label)
                        .child(ProgressBar::new(
                            ("lathe-view-progress", index as usize),
                            *fraction,
                            1.0,
                            cx,
                        ))
                        .into_any_element(),
                    None => h_flex()
                        .gap_1()
                        .child(SpinnerLabel::new().size(LabelSize::Small))
                        .children(label)
                        .into_any_element(),
                }
            }
            NodeKind::Markdown(_) => {
                let (Some(markdown), Some(style)) =
                    (self.markdown.get(&index), self.markdown_style.clone())
                else {
                    return div().into_any_element();
                };
                div()
                    .w_full()
                    .child(MarkdownElement::new(markdown.clone(), style).on_url_click(
                        |url, _, cx| {
                            if is_openable_url(&url) {
                                cx.open_url(&url);
                            }
                        },
                    ))
                    .into_any_element()
            }
            NodeKind::Icon(name) => match icon_name(name) {
                Some(icon) => Icon::new(icon)
                    .size(IconSize::Small)
                    .color(icon_color(name, Color::Default))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            NodeKind::Divider => {
                if in_row {
                    Divider::vertical().into_any_element()
                } else {
                    Divider::horizontal().into_any_element()
                }
            }
            NodeKind::Spacer => div().flex_1().into_any_element(),
            NodeKind::Image { alt, .. } => self.render_image(index, alt.as_deref()),
        }
    }
}
