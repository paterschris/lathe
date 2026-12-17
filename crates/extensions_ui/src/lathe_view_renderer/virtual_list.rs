use super::*;

impl ExtensionViewHost {
    /// Rows `range` of a virtual list: loaded rows as list items, others as
    /// placeholders while their page is fetched.
    pub(super) fn render_rows(
        &mut self,
        list_id: &Arc<str>,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut missing_pages = Vec::new();
        let mut rows = Vec::with_capacity(range.len());
        for index in range {
            let index = index as u32;
            let page = index / ROWS_PER_REQUEST;
            let row = self
                .virtual_lists
                .get(list_id)
                .and_then(|state| state.pages.get(&page))
                .and_then(|rows| rows.get((index % ROWS_PER_REQUEST) as usize))
                .cloned();
            rows.push(match row {
                Some(row) => self.render_list_item(&row, cx),
                None => {
                    if !missing_pages.contains(&page) {
                        missing_pages.push(page);
                    }
                    ListItem::new(("lathe-view-row-loading", index as usize))
                        .spacing(ListItemSpacing::Sparse)
                        .child(Label::new("…").color(Color::Muted))
                        .into_any_element()
                }
            });
        }
        for page in missing_pages {
            self.request_page(list_id.clone(), page, cx);
        }
        rows
    }

    pub(super) fn request_page(&mut self, list_id: Arc<str>, page: u32, cx: &mut Context<Self>) {
        let Some(state) = self.virtual_lists.get_mut(&list_id) else {
            return;
        };
        if !state.requested.insert(page) {
            return;
        }
        let revision = state.revision;
        let task = (self.row_source)(
            self.extension_id.clone(),
            self.view_id.clone(),
            list_id.clone(),
            page * ROWS_PER_REQUEST,
            ROWS_PER_REQUEST,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let rows = task.await;
            this.update(cx, |this, cx| {
                let Some(state) = this.virtual_lists.get_mut(&list_id) else {
                    return;
                };
                // Rows for an older revision are stale.
                if state.revision != revision {
                    return;
                }
                match rows {
                    Ok(rows) => {
                        state.requested.remove(&page);
                        state.pages.insert(page, rows);
                    }
                    // Stays in `requested`, so a failing extension isn't
                    // asked again until the list's revision changes.
                    Err(error) => log::error!("virtual list {list_id:?}: {error:#}"),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn render_list_item(&self, kind: &NodeKind, cx: &mut Context<Self>) -> AnyElement {
        let NodeKind::ListItem {
            id,
            label,
            detail,
            icon,
            tooltip,
            selected,
            disabled,
            indent,
            disclosure,
            menu,
        } = kind
        else {
            return div().into_any_element();
        };
        // `ListItem` draws its arrow 1rem left of the row's content, so tree
        // rows get one extra indent step to make room for it; otherwise a
        // top-level row's arrow lands outside the row.
        let in_tree = *disclosure != Disclosure::None || *indent > 0;
        let indent_levels = *indent as usize + usize::from(in_tree);
        let mut item = ListItem::new(element_id(&self.view_id, id))
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(*selected)
            .disabled(*disabled)
            .indent_level(indent_levels)
            .indent_step_size(TREE_INDENT_STEP)
            .start_slot::<Icon>(icon.as_deref().and_then(|spec| {
                icon_name(spec).map(|icon| {
                    Icon::new(icon)
                        .size(IconSize::Small)
                        .color(icon_color(spec, Color::Muted))
                })
            }))
            // The detail is laid out with the label rather than in
            // `ListItem`'s end slot, which is the part that gets clipped when
            // the row is too narrow. Here the label gives way, with an
            // ellipsis, and the detail (often a count) always shows whole.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .justify_between()
                    // `ListItem` is full width and also shifted right by its
                    // indent, so an indented row sticks out past its parent
                    // by the indent. Keep the detail clear of that part.
                    .pr(TREE_INDENT_STEP * indent_levels as f32)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(Label::new(label.to_string()).truncate()),
                    )
                    .children(detail.as_ref().map(|detail| {
                        div()
                            .debug_selector({
                                let id = id.clone();
                                move || format!("lathe-view-detail-{id}")
                            })
                            // The label's basis is zero, so it gives up all
                            // its room before the detail shrinks; the detail
                            // only shortens when it alone is wider than the row.
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                Label::new(detail.to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                    })),
            )
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, _, cx| this.emit(id.clone(), ViewEvent::Clicked, cx)
            }));
        if *disclosure != Disclosure::None {
            let expanded = *disclosure == Disclosure::Expanded;
            // Expanded rows otherwise hide their arrow until hovered.
            item = item
                .always_show_disclosure_icon(true)
                .toggle(expanded)
                .on_toggle(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.emit(id.clone(), ViewEvent::Toggled(!expanded), cx)
                }));
        }
        if let Some(tooltip) = tooltip {
            item = item.tooltip(Tooltip::text(tooltip.to_string()));
        }
        let item = if menu.is_empty() || *disabled {
            item.into_any_element()
        } else {
            self.with_menu(id, menu, item.into_any_element(), cx)
        };
        self.focusable_wrapper(id, *disabled, ViewEvent::Clicked, item, cx)
    }
}
