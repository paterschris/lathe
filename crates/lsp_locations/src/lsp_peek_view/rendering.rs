//! Drawing the peek view: its header, location list, divider and the element that keeps it above the minimap.

use super::*;

impl PeekView {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let match_count = self.matches.len();
        let file_count = self.file_count();
        let summary = format!(
            "{match_count} {} in {file_count} {}",
            self.kind.result_noun(match_count),
            if file_count == 1 { "file" } else { "files" },
        );

        h_flex()
            .flex_none()
            .w_full()
            .px_2()
            .py_0p5()
            .gap_1()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Label::new(summary)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                IconButton::new("close-peek", IconName::Close)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::for_action_title("Close Peek", &menu::Cancel))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
    }

    /// Turns a divider drag into a new split. The pointer position is absolute,
    /// so it is measured against the captured bounds of the row it is dragging
    /// inside.
    pub(super) fn resize(&mut self, pointer_x: Pixels, cx: &mut Context<Self>) {
        let width = self.body_bounds.size.width;
        if width <= px(0.) {
            return;
        }
        let list_width = self.body_bounds.right() - pointer_x;
        let fraction = (list_width / width).clamp(MIN_LIST_WIDTH_FRACTION, MAX_LIST_WIDTH_FRACTION);
        if fraction == self.list_width_fraction {
            return;
        }
        self.list_width_fraction = fraction;
        set_list_width_fraction(fraction, cx);
        cx.notify();
    }

    fn render_divider(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("lsp-peek-divider")
            .occlude()
            .flex_none()
            .w(DIVIDER_WIDTH)
            .h_full()
            .cursor_col_resize()
            .bg(cx.theme().colors().border_variant)
            .hover(|style| style.bg(cx.theme().colors().border_focused))
            .on_drag(PeekDivider, |_, _, _, cx| cx.new(|_| PeekDividerGhost))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // The drag only updates the session-wide value; the write to disk
            // waits for the drag to finish so a single resize is one write
            // rather than one per frame.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    persist_list_width_fraction(this.list_width_fraction, cx);
                }),
            )
    }

    /// Renders one row of the list. Called on demand by the virtualized list, so
    /// it must not depend on any other row having been rendered.
    fn render_entry(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.entries.get(index) {
            None => div().into_any_element(),
            Some(Entry::Separator) => div()
                .py(DynamicSpacing::Base04.rems(cx))
                .child(Divider::horizontal())
                .into_any_element(),
            Some(Entry::Header(path)) => render_file_header(path, &self.project, cx),
            Some(Entry::Match(match_index)) => {
                let Some(location_match) = self.matches.get(*match_index) else {
                    return div().into_any_element();
                };
                ListItem::new(index)
                    .spacing(ListItemSpacing::Sparse)
                    .inset(true)
                    .toggle_state(index == self.selected_index)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        // Single click previews, double click jumps, so the
                        // list can be browsed with the mouse without the
                        // peek closing under the pointer.
                        this.focus_handle.focus(window, cx);
                        this.select(index, cx);
                        if event.click_count() > 1 {
                            this.open_selected(false, window, cx);
                        }
                    }))
                    .child(render_location_row(
                        location_match,
                        self.max_line_number,
                        cx,
                    ))
                    .into_any_element()
            }
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_none()
            .w(relative(self.list_width_fraction))
            .h_full()
            .child(
                list(
                    self.list_state.clone(),
                    cx.processor(|this, index, _, cx| this.render_entry(index, cx)),
                )
                .size_full(),
            )
    }
}

/// Paints its child after the rest of the editor, so the peek sits on top of the
/// minimap and the scrollbar rather than underneath them. Ordinary blocks are
/// painted before [`EditorElement::paint_minimap`], so nothing an ordinary block
/// draws can ever cover it.
///
/// The child keeps its place in the layout, so this changes paint order only and
/// never the peek's width.
///
/// The deferred draw is clipped to the content mask that was active during
/// prepaint, which the editor sets to its own bounds around the whole prepaint
/// pass. That is exactly the right clip and it must not be widened: a block's
/// laid-out width can exceed the visible editor (it grows with the longest line,
/// and the editor normally re-clips blocks when painting them), so without this
/// mask the peek spills over whatever is docked to the right.
pub(super) struct PaintAboveMinimap {
    pub(super) child: Option<AnyElement>,
}

impl PaintAboveMinimap {
    pub(super) fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(child.into_any_element()),
        }
    }
}

impl Element for PaintAboveMinimap {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let Some(child) = self.child.as_mut() else {
            return (window.request_layout(gpui::Style::default(), [], cx), ());
        };
        (child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let mask = window.content_mask();
        let offset = window.element_offset();
        window.defer_draw(child, offset, 0, Some(mask));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Drag payload for the divider between the preview and the list.
#[derive(Clone)]
struct PeekDivider;

struct PeekDividerGhost;

impl Render for PeekDividerGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Focusable for PeekView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PeekView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            // `menu` matters as much as the name: Vim's normal-mode bindings are
            // all guarded by `VimControl && !menu`, so without it `j`, `k` and
            // friends would drive the editor behind the peek while the peek has
            // focus. Declaring it is how every other menu-like widget, such as
            // `ContextMenu`, steps out of Vim's way.
            .key_context("LspPeekView menu")
            .track_focus(&self.focus_handle)
            .block_mouse_except_scroll()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::secondary_confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::editor_cancel))
            .size_full()
            .overflow_hidden()
            .border_y_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .child(self.render_header(cx))
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .on_drag_move(
                        cx.listener(|this, event: &DragMoveEvent<PeekDivider>, _, cx| {
                            this.resize(event.event.position.x, cx);
                        }),
                    )
                    .child(
                        canvas(
                            {
                                let this = cx.entity().downgrade();
                                move |bounds, _, cx| {
                                    this.update(cx, |this, _| this.body_bounds = bounds).ok();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(self.preview_editor.clone()),
                    )
                    .child(self.render_divider(cx))
                    .child(self.render_list(cx)),
            )
    }
}
