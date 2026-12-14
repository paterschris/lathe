//! The modal that renames a workspace group.

use super::*;

pub struct RenameWorkspaceGroupModal {
    pub(super) picker: Entity<Picker<RenameWorkspaceGroupDelegate>>,
    _subscription: Subscription,
}

impl RenameWorkspaceGroupModal {
    pub(super) fn new(
        old_name: String,
        multi_workspace: WeakEntity<MultiWorkspace>,
        _focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing_names = list_groups(&KeyValueStore::global(cx))
            .into_iter()
            .map(|g| g.name)
            .filter(|n| n != &old_name)
            .collect();
        let delegate = RenameWorkspaceGroupDelegate {
            old_name: old_name.clone(),
            multi_workspace,
            existing_names,
            query: old_name.clone(),
        };
        let picker = cx.new(|cx| {
            let p = Picker::uniform_list(delegate, window, cx);
            p.set_query(old_name.as_str(), window, cx);
            p
        });
        let _subscription = cx.subscribe(&picker, |_, _, _, cx| cx.emit(DismissEvent));
        Self {
            picker,
            _subscription,
        }
    }
}

impl ModalView for RenameWorkspaceGroupModal {}
impl EventEmitter<DismissEvent> for RenameWorkspaceGroupModal {}
impl Focusable for RenameWorkspaceGroupModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for RenameWorkspaceGroupModal {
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

pub(super) struct RenameWorkspaceGroupDelegate {
    old_name: String,
    pub(super) multi_workspace: WeakEntity<MultiWorkspace>,
    pub(super) existing_names: Vec<String>,
    pub(super) query: String,
}

impl PickerDelegate for RenameWorkspaceGroupDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "rename workspace group"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "New name for workspace group".into()
    }

    fn match_count(&self) -> usize {
        0
    }

    fn selected_index(&self) -> usize {
        0
    }

    fn set_selected_index(&mut self, _: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.query = query;
        Task::ready(())
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<gpui::SharedString> {
        let new_name = self.query.trim();
        if new_name.is_empty() {
            Some("Type a new name and press Enter".into())
        } else if new_name == self.old_name {
            Some(format!("Rename \"{}\" — press Enter to confirm", self.old_name).into())
        } else if self.existing_names.iter().any(|n| n == new_name) {
            Some(format!("\"{new_name}\" is already taken").into())
        } else {
            Some(format!("Rename \"{}\" → \"{new_name}\"", self.old_name).into())
        }
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let new_name = self.query.trim().to_string();
        if new_name.is_empty() || new_name == self.old_name {
            cx.emit(DismissEvent);
            return;
        }
        if self.existing_names.iter().any(|n| n == &new_name) {
            return;
        }
        let kvp = KeyValueStore::global(cx);
        let old_name = self.old_name.clone();
        let mw = self.multi_workspace.clone();
        cx.spawn_in(window, async move |picker, cx| {
            let ok = rename_group_async(kvp, old_name, new_name.clone())
                .await
                .log_err()
                .unwrap_or(false);
            if ok {
                mw.update(cx, |mw, _| {
                    mw.set_workspace_group_name(Some(new_name));
                })
                .log_err();
            }
            picker
                .update_in(cx, |_, _, cx| cx.emit(DismissEvent))
                .log_err();
        })
        .detach();
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        _: usize,
        _: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        None
    }
}
