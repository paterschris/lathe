//! How Search Everywhere's rows are matched, rendered and confirmed in the picker.

use super::*;

fn render_source_match<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    ix: usize,
    selected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    source.update(cx, |picker, cx| {
        picker
            .delegate
            .render_match(ix, selected, window, cx)
            .map(IntoElement::into_any_element)
    })
}

fn confirm_source_match<D: PickerDelegate>(
    source: &Entity<Picker<D>>,
    ix: usize,
    secondary: bool,
    window: &mut Window,
    cx: &mut App,
) {
    source.update(cx, |picker, cx| {
        picker.delegate.set_selected_index(ix, window, cx);
        picker.delegate.confirm(secondary, window, cx);
    });
}

impl PickerDelegate for SearchEverywhereDelegate {
    type ListItem = AnyElement;

    fn name() -> &'static str {
        "search everywhere"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search files, symbols and actions...".into()
    }

    fn match_count(&self) -> usize {
        self.rows.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        !matches!(self.rows.get(ix), Some(Row::Header(_)) | None)
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        if self.query.as_ref() != Some(&query) {
            // Replacing each source's in-flight query drops its pending task,
            // which is how stale file searches and language server replies get
            // cancelled.
            self.files.update(cx, |files, cx| {
                files.update_matches(query.clone(), window, cx);
            });
            self.actions.update(cx, |actions, cx| {
                actions.update_matches(query.clone(), window, cx);
            });
            if !query.trim().is_empty() {
                self.symbols_source(window, cx).update(cx, |symbols, cx| {
                    symbols.update_matches(query.clone(), window, cx);
                });
            }
            self.query = Some(query);
            self.rebuild_rows(false, cx);
        } else {
            self.rebuild_rows(true, cx);
        }
        Task::ready(())
    }

    fn finalize_update_matches(
        &mut self,
        query: String,
        duration: std::time::Duration,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        // Matching actions is in-memory and fast, so give it the same short
        // synchronous window the command palette gets. That keeps Enter right
        // after typing from confirming the previous query's action.
        self.actions.update(cx, |actions, cx| {
            actions
                .delegate
                .finalize_update_matches(query, duration, window, cx)
        });
        self.rebuild_rows(true, cx);
        true
    }

    fn confirm_completion(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<String> {
        // Tab is bound to `ConfirmCompletion` in pickers. Returning the query
        // unchanged keeps the action from falling through to the editor (which
        // would insert a tab) and makes the picker refresh into the new tab.
        self.category = self.category.cycle(1);
        Self::refresh_deferred(window, cx);
        Some(query)
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        match self.rows.get(self.selected_index).copied() {
            Some(Row::ShowAll(category, _)) => {
                self.category = category;
                Self::refresh_deferred(window, cx);
            }
            Some(Row::Match(source, ix)) => {
                // Dismiss first, as the command palette does, so an action that
                // opens its own modal doesn't find this one still in the way.
                self.search_everywhere
                    .update(cx, |_, cx| cx.emit(DismissEvent))
                    .ok();
                match source {
                    Source::Files => confirm_source_match(&self.files, ix, secondary, window, cx),
                    Source::Symbols => {
                        if let Some(symbols) = &self.symbols {
                            confirm_source_match(symbols, ix, secondary, window, cx)
                        }
                    }
                    Source::Actions => {
                        confirm_source_match(&self.actions, ix, secondary, window, cx)
                    }
                }
            }
            Some(Row::Header(_)) | None => {}
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.search_everywhere
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn render_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        Some(
            h_flex()
                .px_2()
                .py_1()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .children(Category::TABS.into_iter().map(|category| {
                    Button::new(category.label(), category.label())
                        .label_size(LabelSize::Small)
                        .toggle_state(category == self.category)
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .on_click(cx.listener(move |picker, _, window, cx| {
                            Self::set_category(picker, category, window, cx);
                        }))
                }))
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        match *self.rows.get(ix)? {
            Row::Header(category) => Some(
                ListSubHeader::new(category.label())
                    .inset(true)
                    .into_any_element(),
            ),
            Row::Match(Source::Files, ix) => {
                render_source_match(&self.files, ix, selected, window, cx)
            }
            Row::Match(Source::Symbols, ix) => {
                render_source_match(self.symbols.as_ref()?, ix, selected, window, cx)
            }
            Row::Match(Source::Actions, ix) => {
                render_source_match(&self.actions, ix, selected, window, cx)
            }
            Row::ShowAll(category, count) => Some(
                ListItem::new(("show-all", ix))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected)
                    .child(
                        Label::new(format!(
                            "Show all {count} {}",
                            category.label().to_lowercase()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .into_any_element(),
            ),
        }
    }
}
