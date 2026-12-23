use super::*;

/// The picker draws its own background at its own width, so it gets the
/// modal's width too, or it sits off-center inside the modal.
const MODAL_WIDTH: Rems = Rems(40.);

pub struct OpenWorkspaceGroupModal {
    pub(super) picker: Entity<Picker<OpenWorkspaceGroupDelegate>>,
    _subscription: Subscription,
}

impl OpenWorkspaceGroupModal {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        _focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kvp = KeyValueStore::global(cx);
        let groups = list_groups(&kvp);
        let bindings = load_bindings(&kvp);
        let account_labels: BTreeMap<String, String> = Client::global(cx)
            .list_accounts()
            .into_iter()
            .map(|CollabAccount { id, label, .. }| (id, label))
            .collect();
        let delegate = OpenWorkspaceGroupDelegate {
            workspace,
            all_groups: groups,
            bindings,
            account_labels,
            matches: Vec::new(),
            selected_index: 0,
        };
        let picker =
            cx.new(|cx| Picker::uniform_list(delegate, window, cx).initial_width(MODAL_WIDTH));
        let _subscription = cx.subscribe(&picker, |_, _, _, cx| cx.emit(DismissEvent));
        Self {
            picker,
            _subscription,
        }
    }
}

impl ModalView for OpenWorkspaceGroupModal {}
impl EventEmitter<DismissEvent> for OpenWorkspaceGroupModal {}
impl Focusable for OpenWorkspaceGroupModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for OpenWorkspaceGroupModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w(MODAL_WIDTH)
            .child(self.picker.clone())
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.picker.update(cx, |this, cx| {
                    this.cancel(&Default::default(), window, cx);
                })
            }))
    }
}

pub(super) struct OpenWorkspaceGroupDelegate {
    pub(super) workspace: WeakEntity<Workspace>,
    all_groups: Vec<NamedWorkspaceGroup>,
    bindings: BTreeMap<String, String>,
    account_labels: BTreeMap<String, String>,
    pub(super) matches: Vec<StringMatch>,
    pub(super) selected_index: usize,
}

impl OpenWorkspaceGroupDelegate {
    fn group_at(&self, ix: usize) -> Option<&NamedWorkspaceGroup> {
        let candidate_id = self.matches.get(ix)?.candidate_id;
        self.all_groups.get(candidate_id)
    }
}

impl PickerDelegate for OpenWorkspaceGroupDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "open workspace group"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Open a saved workspace group…".into()
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<gpui::SharedString> {
        if self.all_groups.is_empty() {
            Some("No saved workspace groups yet. Use \"Save Workspace Group\" first.".into())
        } else {
            Some("No matches".into())
        }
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
        cx.spawn_in(window, async move |picker, cx| {
            let candidates = picker.read_with(cx, |picker, _| {
                picker
                    .delegate
                    .all_groups
                    .iter()
                    .enumerate()
                    .map(|(ix, g)| StringMatchCandidate::new(ix, &g.name))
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
                    picker.delegate.selected_index = cmp::min(
                        picker.delegate.selected_index,
                        picker.delegate.matches.len().saturating_sub(1),
                    );
                })
                .log_err();
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(group) = self.group_at(self.selected_index).cloned() else {
            return;
        };
        if secondary {
            let name = group.name;
            let confirm = window.prompt(
                PromptLevel::Critical,
                &format!("Delete workspace group \"{name}\"?"),
                None,
                &["Delete", "Cancel"],
                cx,
            );
            let kvp = KeyValueStore::global(cx);
            cx.spawn_in(window, async move |picker, cx| {
                let Ok(choice) = confirm.await else { return };
                if choice != 0 {
                    return;
                }
                delete_group_async(kvp.clone(), name.clone())
                    .await
                    .log_err();
                picker
                    .update_in(cx, |picker, window, cx| {
                        picker.delegate.all_groups.retain(|g| g.name != name);
                        picker.update_matches(String::new(), window, cx);
                    })
                    .log_err();
            })
            .detach();
            return;
        }

        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let key: ProjectGroupKey = group.key.into();
        let paths: Vec<std::path::PathBuf> = key.path_list().paths().to_vec();
        let group_name = group.name;
        let kvp = KeyValueStore::global(cx);
        let binding = binding_for(&kvp, &group_name);
        let client = Client::global(cx);
        let active_account_id = client.active_account_id();

        let task = workspace.update(cx, |workspace, cx| {
            workspace.open_workspace_for_paths(OpenMode::NewWindow, paths, window, cx)
        });
        cx.spawn_in(window, async move |_picker, cx| {
            let Ok(opened_workspace) = task.await else {
                return;
            };
            cx.update(|_, cx| {
                if let Some(mw) = opened_workspace
                    .read(cx)
                    .multi_workspace()
                    .and_then(|w| w.upgrade())
                {
                    mw.update(cx, |mw, _| {
                        mw.set_workspace_group_name(Some(group_name));
                    });
                }
            })
            .log_err();

            if let Some(account_id) = binding {
                if active_account_id.as_deref() != Some(account_id.as_str()) {
                    client.switch_account(account_id, cx).await.log_err();
                }
            }
        })
        .detach();
        cx.emit(DismissEvent);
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
        let group = self.all_groups.get(hit.candidate_id)?;
        let key: ProjectGroupKey = group.key.clone().into();
        let paths = key.path_list();
        let subtitle = paths
            .paths()
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" · ");

        let account_label = self.bindings.get(&group.name).map(|id| {
            self.account_labels
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.clone())
        });

        Some(
            ListItem::new(("open-wg", ix))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    v_flex()
                        .child(HighlightedLabel::new(
                            hit.string.clone(),
                            hit.positions.clone(),
                        ))
                        .child(
                            Label::new(subtitle)
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        ),
                )
                .when_some(account_label, |this, label| {
                    this.end_slot(
                        Label::new(format!("@{label}"))
                            .color(Color::Accent)
                            .size(LabelSize::Small),
                    )
                }),
        )
    }
}
