//! The modal that saves the current workspace as a group.

use super::*;

pub struct SaveWorkspaceGroupModal {
    pub(super) picker: Entity<Picker<SaveWorkspaceGroupDelegate>>,
    _subscription: Subscription,
}

impl SaveWorkspaceGroupModal {
    pub(super) fn new(
        keys: Vec<SerializedProjectGroup>,
        preset_name: Option<String>,
        multi_workspace: WeakEntity<MultiWorkspace>,
        _focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing_names = list_groups(&KeyValueStore::global(cx))
            .into_iter()
            .map(|g| g.name)
            .collect();
        let delegate = SaveWorkspaceGroupDelegate {
            keys,
            multi_workspace,
            existing_names,
            matches: Vec::new(),
            selected_index: 0,
            query: preset_name.clone().unwrap_or_default(),
        };
        let picker = cx.new(|cx| {
            let p = Picker::uniform_list(delegate, window, cx);
            if let Some(name) = preset_name.as_ref() {
                p.set_query(name.as_str(), window, cx);
            }
            p
        });
        let _subscription = cx.subscribe(&picker, |_, _, _, cx| cx.emit(DismissEvent));
        Self {
            picker,
            _subscription,
        }
    }
}

impl ModalView for SaveWorkspaceGroupModal {}
impl EventEmitter<DismissEvent> for SaveWorkspaceGroupModal {}
impl Focusable for SaveWorkspaceGroupModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for SaveWorkspaceGroupModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w(rems(34.))
            .child(self.picker.clone())
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.picker.update(cx, |this, cx| {
                    this.cancel(&Default::default(), window, cx);
                })
            }))
    }
}

pub(super) struct SaveWorkspaceGroupDelegate {
    keys: Vec<SerializedProjectGroup>,
    pub(super) multi_workspace: WeakEntity<MultiWorkspace>,
    pub(super) existing_names: Vec<String>,
    pub(super) matches: Vec<StringMatch>,
    pub(super) selected_index: usize,
    pub(super) query: String,
}

impl PickerDelegate for SaveWorkspaceGroupDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "save workspace group"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Name this group and press Enter".into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.query = query.clone();
        cx.spawn_in(window, async move |picker, cx| {
            let candidates = picker.read_with(cx, |picker, _| {
                picker
                    .delegate
                    .existing_names
                    .iter()
                    .enumerate()
                    .map(|(ix, name)| StringMatchCandidate::new(ix, name))
                    .collect::<Vec<_>>()
            });
            let Some(candidates) = candidates.log_err() else {
                return;
            };
            let matches: Vec<StringMatch> = if query.is_empty() {
                candidates
                    .into_iter()
                    .enumerate()
                    .map(|(ix, candidate)| StringMatch {
                        candidate_id: ix,
                        string: candidate.string,
                        positions: Vec::new(),
                        score: 0.0,
                    })
                    .collect()
            } else {
                fuzzy_nucleo::match_strings(
                    &candidates,
                    &query,
                    fuzzy_nucleo::StringMatchOptions {
                        max_results: fuzzy_nucleo::MaxResults::limit::<200>(),
                        ..Default::default()
                    },
                )
            };
            picker
                .update(cx, |picker, _| {
                    picker.delegate.matches = matches;
                    picker.delegate.selected_index = 0;
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let name = self.query.trim().to_string();
        if name.is_empty() {
            return;
        }
        let keys = self.keys.clone();
        let exists = self.existing_names.iter().any(|n| n == &name);
        let kvp = KeyValueStore::global(cx);
        let mw = self.multi_workspace.clone();
        let do_save = move |name: String,
                            key: SerializedProjectGroup,
                            kvp: KeyValueStore,
                            mw: WeakEntity<MultiWorkspace>,
                            cx: &mut gpui::AsyncApp| {
            let tag_name = name.clone();
            let save = cx.background_spawn(async move {
                save_group_async(kvp, name, key).await.log_err();
            });
            let mw_update = mw.update(cx, |mw, _cx| {
                mw.set_workspace_group_name(Some(tag_name));
            });
            (save, mw_update.ok())
        };
        if exists {
            let confirm = window.prompt(
                PromptLevel::Warning,
                &format!("Overwrite workspace group \"{name}\"?"),
                Some("This replaces the saved projects for that name."),
                &["Overwrite", "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |picker, cx| {
                let Ok(choice) = confirm.await else { return };
                if choice != 0 {
                    return;
                }
                if let Some(key) = keys.into_iter().next() {
                    let (save_task, _) = do_save(name, key, kvp, mw, cx);
                    save_task.await;
                }
                picker
                    .update_in(cx, |_, _, cx| cx.emit(DismissEvent))
                    .log_err();
            })
            .detach();
        } else {
            cx.spawn_in(window, async move |picker, cx| {
                if let Some(key) = keys.into_iter().next() {
                    let (save_task, _) = do_save(name, key, kvp, mw, cx);
                    save_task.await;
                }
                picker
                    .update_in(cx, |_, _, cx| cx.emit(DismissEvent))
                    .log_err();
            })
            .detach();
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let hit = self.matches.get(ix)?;
        let is_exact = hit.string == self.query.trim();
        Some(
            ListItem::new(("save-wg", ix))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(HighlightedLabel::new(
                    hit.string.clone(),
                    hit.positions.clone(),
                ))
                .end_slot(
                    Label::new(if is_exact {
                        "will overwrite"
                    } else {
                        "existing"
                    })
                    .color(if is_exact {
                        Color::Warning
                    } else {
                        Color::Muted
                    })
                    .size(LabelSize::Small),
                ),
        )
    }
}
