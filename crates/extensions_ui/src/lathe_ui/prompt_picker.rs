use super::*;

pub(super) fn open_picker(
    mut delegate: ExtensionPromptDelegate,
    cx: &mut AsyncApp,
) -> Result<oneshot::Receiver<Option<String>>> {
    let (sender, receiver) = oneshot::channel();
    delegate.answer = Some(sender);
    cx.update(|cx| {
        let (window, workspace) = active_workspace(cx).context("no open window to ask in")?;
        window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    Picker::uniform_list(delegate, window, cx)
                });
            });
        })?;
        anyhow::Ok(())
    })?;
    Ok(receiver)
}

/// A picker that either returns the chosen item's id, or in input mode
/// returns the typed text. Dropping it without an answer yields `None`.
pub(super) struct ExtensionPromptDelegate {
    title: Arc<str>,
    items: Vec<PickItem>,
    input_mode: bool,
    matches: Vec<StringMatch>,
    selected_index: usize,
    query: String,
    pub(super) answer: Option<oneshot::Sender<Option<String>>>,
}

impl ExtensionPromptDelegate {
    pub(super) fn input(title: String) -> Self {
        Self {
            title: title.into(),
            items: Vec::new(),
            input_mode: true,
            matches: Vec::new(),
            selected_index: 0,
            query: String::new(),
            answer: None,
        }
    }

    pub(super) fn pick(title: String, items: Vec<PickItem>) -> Self {
        let matches = items
            .iter()
            .enumerate()
            .map(|(index, item)| StringMatch {
                candidate_id: index,
                score: 0.0,
                positions: Vec::new(),
                string: item.label.clone(),
            })
            .collect();
        Self {
            title: title.into(),
            items,
            input_mode: false,
            matches,
            selected_index: 0,
            query: String::new(),
            answer: None,
        }
    }

    fn answer(&mut self, value: Option<String>) {
        if let Some(answer) = self.answer.take() {
            answer.send(value).ok();
        }
    }
}

impl PickerDelegate for ExtensionPromptDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "extension-prompt"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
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

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        self.title.clone()
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.query = query.clone();
        if self.input_mode {
            return Task::ready(());
        }
        let background = cx.background_executor().clone();
        let candidates = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| StringMatchCandidate::new(index, &item.label))
            .collect::<Vec<_>>();
        cx.spawn_in(window, async move |this, cx| {
            let matches = if query.is_empty() {
                candidates
                    .into_iter()
                    .map(|candidate| StringMatch {
                        candidate_id: candidate.id,
                        string: candidate.string,
                        positions: Vec::new(),
                        score: 0.0,
                    })
                    .collect()
            } else {
                match_strings(
                    Arc::new(candidates),
                    &query,
                    false,
                    true,
                    100,
                    Default::default(),
                    background,
                )
                .await
            };
            this.update(cx, |this, _| {
                this.delegate.matches = matches;
                this.delegate.selected_index = 0;
            })
            .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let value = if self.input_mode {
            Some(self.query.clone())
        } else {
            self.matches
                .get(self.selected_index)
                .and_then(|string_match| self.items.get(string_match.candidate_id))
                .map(|item| item.id.clone())
        };
        if value.is_none() {
            return;
        }
        self.answer(value);
        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {
        self.answer(None);
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        if self.input_mode {
            Some("Press Enter to submit".into())
        } else {
            Some("No matches".into())
        }
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let string_match = self.matches.get(ix)?;
        let item = self.items.get(string_match.candidate_id)?;
        Some(
            ListItem::new(("extension-prompt-item", ix))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_between()
                        .child(Label::new(item.label.clone()))
                        .children(item.detail.clone().map(|detail| {
                            Label::new(detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                        })),
                ),
        )
    }
}
