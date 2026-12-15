//! Reporting and resolution for operations that stop on merge conflicts.
//!
//! Git operations that can't complete because of conflicts fail with a
//! [`ConflictingOperationError`] carrying the unmerged paths. This module turns
//! that into a toast naming those files, and hosts the surface the toast links
//! to: the conflicted files listed beside the merge editor for the selected
//! one, with continue/abort controls for the operation as a whole.

mod render;
mod selection;

use anyhow::Result;
use git::repository::{
    ConflictResolutionAction, ConflictStages, ConflictingOperation, ConflictingOperationError,
    RepoPath, WholeFileResolution,
};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity,
};
use notifications::status_toast::StatusToast;
use project::{
    Project, ProjectPath,
    git_store::{GitStoreEvent, Repository, RepositoryEvent},
};
use ui::{Divider, ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent, SaveOptions},
};

use crate::merge_editor_view::{ConflictSide, MergeEditorView, MergeEditorViewEvent, decode_stage};

/// Reports a failed git operation, preferring the conflict surface when the
/// failure left unmerged paths behind and falling back to the generic error
/// toast otherwise.
pub fn report_operation_error(
    workspace: &Entity<Workspace>,
    repository: Option<Entity<Repository>>,
    action: impl Into<SharedString>,
    error: anyhow::Error,
    cx: &mut App,
) {
    if let Some(repository) = repository
        && notify_conflicting_operation(workspace, repository, &error, cx)
    {
        return;
    }
    crate::git_panel::show_error_toast(workspace.clone(), action, error, cx);
}

/// Shows a toast naming the files an operation stopped on. Returns false when
/// `error` is any other failure, so callers can fall back to their own error
/// reporting.
pub fn notify_conflicting_operation(
    workspace: &Entity<Workspace>,
    repository: Entity<Repository>,
    error: &anyhow::Error,
    cx: &mut App,
) -> bool {
    let Some(conflict) = error.downcast_ref::<ConflictingOperationError>() else {
        return false;
    };

    // Name the file outright when there's only one; otherwise the count, with
    // the full list a click away in the resolution view.
    let message = match conflict.conflicted_paths.as_slice() {
        [path] => format!(
            "{} stopped: conflict in {}",
            conflict.operation,
            path.as_unix_str()
        ),
        paths => format!(
            "{} stopped: {} conflicted files",
            conflict.operation,
            paths.len()
        ),
    };

    workspace.update(cx, |workspace, cx| {
        let workspace_handle = cx.weak_entity();
        let toast = StatusToast::new(message, cx, move |this, _cx| {
            let repository = repository.clone();
            this.icon(
                Icon::new(IconName::GitMergeConflict)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .auto_dismiss(false)
            .dismiss_button(true)
            .action("Resolve", move |window, cx| {
                let Some(workspace) = workspace_handle.upgrade() else {
                    return;
                };
                open_conflict_resolution(workspace, repository.clone(), window, cx);
            })
        });
        workspace.toggle_status_toast(toast, cx);
    });
    true
}

/// Opens (or re-focuses) the conflict resolution tab for `repository`.
pub fn open_conflict_resolution(
    workspace: Entity<Workspace>,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ConflictResolutionView> {
    workspace.update(cx, |workspace, cx| {
        let repository_id = repository.read(cx).id;
        let existing = workspace
            .items_of_type::<ConflictResolutionView>(cx)
            .find(|view| view.read(cx).repository.read(cx).id == repository_id);
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            existing.update(cx, |view, cx| view.refresh(cx));
            return existing;
        }

        let project = workspace.project().clone();
        let workspace_handle = cx.weak_entity();
        let view = cx.new(|cx| {
            ConflictResolutionView::new(project, repository, workspace_handle, window, cx)
        });
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    })
}

/// A selected file whose conflict is over the whole file (one side deleted
/// it, or it's binary). Git writes no markers for these, so instead of the
/// merge editor the user picks a version to keep.
struct WholeFileConflict {
    path: RepoPath,
    stages: ConflictStages,
    resolving: bool,
    resolved: Option<WholeFileResolution>,
}

impl WholeFileConflict {
    fn description(&self) -> &'static str {
        let stages = &self.stages;
        match (
            stages.base.is_some(),
            stages.ours.is_some(),
            stages.theirs.is_some(),
        ) {
            (_, true, true) => "Both sides changed this binary file. Keep one version whole.",
            (true, false, true) => "Ours deleted this file and theirs changed it.",
            (true, true, false) => "Ours changed this file and theirs deleted it.",
            // Without a base, the one side that has the file added it, usually
            // by renaming something the other side renamed differently.
            (false, true, false) => "Only ours has this file. It was added or renamed on our side.",
            (false, false, true) => {
                "Only theirs has this file. It was added or renamed on their side."
            }
            (_, false, false) => "Both sides deleted or renamed this file.",
        }
    }

    /// Taking a side whose version doesn't exist means accepting its deletion.
    fn resolution_for(&self, side: ConflictSide) -> WholeFileResolution {
        match side {
            ConflictSide::Ours if self.stages.ours.is_some() => WholeFileResolution::KeepOurs,
            ConflictSide::Theirs if self.stages.theirs.is_some() => WholeFileResolution::KeepTheirs,
            ConflictSide::Ours | ConflictSide::Theirs => WholeFileResolution::Delete,
        }
    }
}

struct ConflictEntry {
    path: RepoPath,
    /// Still unmerged in the index. False once the file's markers are gone and
    /// it has been staged.
    unresolved: bool,
}

/// Workspace item listing every file the in-progress operation conflicted on,
/// with the merge editor for the selected file alongside.
pub struct ConflictResolutionView {
    focus_handle: FocusHandle,
    project: Entity<Project>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    entries: Vec<ConflictEntry>,
    selected_path: Option<RepoPath>,
    /// Merge editor for `selected_path`. Rebuilt whenever the selection moves
    /// to a different file.
    merge_editor: Option<(RepoPath, Entity<MergeEditorView>)>,
    _merge_editor_subscription: Option<Subscription>,
    /// Set instead of `merge_editor` when the selected file's conflict is over
    /// the whole file.
    whole_file: Option<WholeFileConflict>,
    _pending_whole_file: Option<Task<()>>,
    /// Explains a merge Lathe did itself because git skipped it, shown
    /// above the merge editor.
    merge_note: Option<SharedString>,
    /// Shown in place of the editor when there's none to show: the selected
    /// file was resolved by deleting it, or couldn't be opened.
    body_message: Option<SharedString>,
    _pending_open: Option<Task<()>>,
    operation: Option<ConflictingOperation>,
    _pending_operation_query: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ConflictResolutionView {
    fn new(
        project: Entity<Project>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscriptions = vec![
            cx.subscribe(&git_store, |this, _, event, cx| {
                if matches!(
                    event,
                    GitStoreEvent::ConflictsUpdated
                        | GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StatusesChanged, _)
                ) {
                    this.refresh(cx);
                }
            }),
            cx.observe(&repository, |this, _, cx| this.refresh_entries(cx)),
        ];

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            project,
            repository,
            workspace,
            entries: Vec::new(),
            selected_path: None,
            merge_editor: None,
            _merge_editor_subscription: None,
            whole_file: None,
            _pending_whole_file: None,
            body_message: None,
            merge_note: None,
            _pending_open: None,
            operation: None,
            _pending_operation_query: None,
            _subscriptions: subscriptions,
        };
        this.refresh_entries(cx);
        this.refresh_operation(cx);
        if let Some(path) = this
            .entries
            .iter()
            .find(|entry| entry.unresolved)
            .or_else(|| this.entries.first())
            .map(|entry| entry.path.clone())
        {
            this.select_path(path, window, cx);
        }
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_entries(cx);
        self.refresh_operation(cx);
    }

    fn refresh_entries(&mut self, cx: &mut Context<Self>) {
        let repository = self.repository.read(cx);
        let mut entries = Vec::new();
        for status_entry in repository.cached_status() {
            let is_conflict = repository
                .had_conflict_on_last_merge_head_change(&status_entry.repo_path)
                || status_entry.status.is_conflicted();
            if !is_conflict {
                continue;
            }
            entries.push(ConflictEntry {
                path: status_entry.repo_path.clone(),
                unresolved: status_entry.status.is_conflicted(),
            });
        }
        self.entries = entries;
        cx.notify();
    }

    fn refresh_operation(&mut self, cx: &mut Context<Self>) {
        let receiver = self
            .repository
            .update(cx, |repository, _| repository.operation_in_progress());
        self._pending_operation_query = Some(cx.spawn(async move |this, cx| {
            let operation = match receiver.await {
                Ok(Ok(operation)) => operation,
                Ok(Err(error)) => {
                    log::error!("failed to query in-progress git operation: {error:?}");
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |this, cx| {
                if this.operation != operation {
                    this.operation = operation;
                    cx.notify();
                }
            })
            .log_err();
        }));
    }

    /// Whether the repository has no conflicted files left and no operation
    /// stopped waiting to be continued, which is when a caller waiting on this
    /// tab (`lathe --resolve --wait`) is done.
    pub fn is_settled(&self) -> bool {
        self.unresolved_count() == 0 && self.operation.is_none()
    }

    fn unresolved_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.unresolved).count()
    }

    /// Saves and stages the file, which is what marks a conflict resolved as
    /// far as git is concerned.
    fn mark_resolved(&mut self, path: RepoPath, cx: &mut Context<Self>) {
        self.repository
            .update(cx, |repository, cx| {
                repository.stage_entries(vec![path], cx)
            })
            .detach_and_log_err(cx);
    }

    fn resolve_selected_file_with(&mut self, side: ConflictSide, cx: &mut Context<Self>) {
        if let Some(whole_file) = &self.whole_file {
            let resolution = whole_file.resolution_for(side);
            self.resolve_whole_file(resolution, cx);
            return;
        }
        let Some((_, merge_editor)) = self.merge_editor.clone() else {
            return;
        };
        merge_editor.update(cx, |merge_editor, cx| merge_editor.resolve_all(side, cx));
    }

    fn resolve_whole_file(&mut self, resolution: WholeFileResolution, cx: &mut Context<Self>) {
        let Some(whole_file) = &mut self.whole_file else {
            return;
        };
        if whole_file.resolving || whole_file.resolved.is_some() {
            return;
        }
        whole_file.resolving = true;
        let path = whole_file.path.clone();
        cx.notify();

        let receiver = self.repository.update(cx, |repository, _| {
            repository.resolve_whole_file(path.clone(), resolution)
        });
        let workspace = self.workspace.clone();
        self._pending_whole_file = Some(cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                let whole_file = this
                    .whole_file
                    .as_mut()
                    .filter(|whole_file| whole_file.path == path);
                match result {
                    Ok(Ok(())) => {
                        if let Some(whole_file) = whole_file {
                            whole_file.resolving = false;
                            whole_file.resolved = Some(resolution);
                        }
                        this.refresh(cx);
                    }
                    Ok(Err(error)) => {
                        if let Some(whole_file) = whole_file {
                            whole_file.resolving = false;
                        }
                        if let Some(workspace) = workspace.upgrade() {
                            crate::git_panel::show_error_toast(
                                workspace,
                                "Resolve conflict",
                                error,
                                cx,
                            );
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    /// Runs `--continue` or `--abort` for the in-progress operation. Continuing
    /// stages the resolved files first, since git refuses to continue while
    /// they're still unmerged in the index.
    fn run_operation_action(&mut self, action: ConflictResolutionAction, cx: &mut Context<Self>) {
        let Some(operation) = self.operation else {
            return;
        };
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let paths: Vec<RepoPath> = self
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();

        cx.spawn(async move |this, cx| {
            if action == ConflictResolutionAction::Continue && !paths.is_empty() {
                repository
                    .update(cx, |repository, cx| repository.stage_entries(paths, cx))
                    .await?;
            }

            let receiver = repository.update(cx, |repository, _| {
                repository.resolve_operation(operation, action)
            });
            match receiver.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    cx.update(|cx| {
                        if let Some(workspace) = workspace.upgrade() {
                            report_operation_error(
                                &workspace,
                                Some(repository.clone()),
                                format!("{operation}"),
                                error,
                                cx,
                            );
                        }
                    });
                }
                Err(_) => return Ok(()),
            }
            this.update(cx, |this, cx| this.refresh(cx))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

impl Focusable for ConflictResolutionView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

pub enum ConflictResolutionViewEvent {
    UpdateTab,
}

impl EventEmitter<ConflictResolutionViewEvent> for ConflictResolutionView {}

#[cfg(test)]
mod tests;
