//! Lathe's VS Code style file comparison commands: compare the active file
//! with another file, with the clipboard, or with its saved copy on disk.

mod file_picker;

pub use file_picker::CompareFilePicker;
use file_picker::recent_matches;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{self, AtomicBool},
    },
};

use anyhow::{Result, anyhow};
use editor::Editor;
use file_icons::FileIcons;
use fuzzy::PathMatch;
use git_ui_core::file_diff_view::{FileDiffView, build_buffer_diff};
use gpui::{
    App, AppContext as _, ClipboardEntry, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, PathPromptOptions, Render, Task, WeakEntity, Window, actions,
};
use language::{Buffer, BufferEvent, Point};
use picker::{Picker, PickerDelegate};
use project::{PathMatchCandidateSet, Project, ProjectPath, WorktreeId};
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    ModalView, Toast, Workspace,
    notifications::{NotificationId, NotifyTaskExt},
};

use crate::text_diff_view::TextDiffView;

actions!(
    file,
    [
        /// Picks another file and opens a diff of it against the active file.
        CompareActiveFileWith,
        /// Opens a diff of the clipboard text against the whole active file.
        CompareActiveFileWithClipboard,
        /// Opens a diff of the active file's saved copy on disk against its
        /// current contents, including unsaved edits.
        CompareActiveFileWithSaved,
    ]
);

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(compare_active_file_with);
    workspace.register_action(compare_active_file_with_clipboard);
    workspace.register_action(compare_active_file_with_saved);
}

struct CompareTarget {
    abs_path: PathBuf,
    project_path: ProjectPath,
    file_name: SharedString,
    cursor: Point,
}

fn active_editor_buffer(
    workspace: &Workspace,
    cx: &App,
) -> Option<(Entity<Editor>, Entity<Buffer>)> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    Some((editor, buffer))
}

fn compare_target(workspace: &Workspace, cx: &mut App) -> Result<(CompareTarget, Entity<Buffer>)> {
    let (editor, buffer) =
        active_editor_buffer(workspace, cx).ok_or_else(|| anyhow!("Open a file to compare it."))?;
    let file = buffer
        .read(cx)
        .file()
        .cloned()
        .ok_or_else(|| anyhow!("Save the file first to compare it."))?;
    let local_file = file
        .as_local()
        .ok_or_else(|| anyhow!("Comparing files isn't supported in remote projects yet."))?;
    let abs_path = local_file.abs_path(cx);
    let cursor = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head()
    });
    let file_name = abs_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into();
    let project_path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    };
    Ok((
        CompareTarget {
            abs_path,
            project_path,
            file_name,
            cursor,
        },
        buffer,
    ))
}

fn show_compare_error(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<CompareActiveFileWith>(), message).autohide(),
        cx,
    );
}

fn compare_active_file_with(
    workspace: &mut Workspace,
    _: &CompareActiveFileWith,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let target = match compare_target(workspace, cx) {
        Ok((target, _)) => target,
        Err(error) => {
            show_compare_error(workspace, error.to_string(), cx);
            return;
        }
    };
    let weak_workspace = cx.weak_entity();
    let project = workspace.project().clone();
    // The picker computes its first matches while it's being built, which
    // happens inside this workspace update, so read the history up front.
    let recent_matches = recent_matches(workspace, &target.project_path, cx);
    workspace.toggle_modal(window, cx, |window, cx| {
        CompareFilePicker::new(target, recent_matches, weak_workspace, project, window, cx)
    });
}

fn compare_active_file_with_clipboard(
    workspace: &mut Workspace,
    _: &CompareActiveFileWithClipboard,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((editor, _)) = active_editor_buffer(workspace, cx) else {
        show_compare_error(workspace, "Open a file to compare it.".into(), cx);
        return;
    };
    let clipboard_text = cx.read_from_clipboard().and_then(|item| {
        item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::String(text) => Some(text.text().to_string()),
            _ => None,
        })
    });
    let Some(clipboard_text) = clipboard_text else {
        show_compare_error(workspace, "The clipboard doesn't contain text.".into(), cx);
        return;
    };
    if let Some(task) =
        TextDiffView::open_whole_buffer(clipboard_text, editor, workspace, window, cx)
    {
        task.detach_and_notify_err(cx.weak_entity(), window, cx);
    }
}

fn compare_active_file_with_saved(
    workspace: &mut Workspace,
    _: &CompareActiveFileWithSaved,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (target, buffer) = match compare_target(workspace, cx) {
        Ok(result) => result,
        Err(error) => {
            show_compare_error(workspace, error.to_string(), cx);
            return;
        }
    };
    let Some(load_saved_text) = buffer
        .read(cx)
        .file()
        .and_then(|file| file.as_local())
        .map(|file| file.load(cx))
    else {
        return;
    };
    let project = workspace.project().clone();
    let weak_workspace = cx.weak_entity();
    cx.spawn_in(window, async move |workspace, cx| {
        let saved_text = load_saved_text.await?;
        let saved_buffer = cx.new(|cx| {
            let mut saved_buffer = Buffer::local(saved_text, cx);
            if let Some(language_registry) = buffer.read(cx).language_registry() {
                saved_buffer.set_language_registry(language_registry);
            }
            saved_buffer.set_language(buffer.read(cx).language().cloned(), cx);
            saved_buffer
        });
        let diff = build_buffer_diff(&saved_buffer, &buffer, cx).await?;
        workspace.update_in(cx, |workspace, window, cx| {
            let workspace_entity = cx.entity();
            let diff_view = cx.new(|cx| {
                let mut diff_view = FileDiffView::new(
                    saved_buffer,
                    buffer.clone(),
                    diff,
                    project,
                    workspace_entity,
                    window,
                    cx,
                );
                diff_view.set_old_label(format!("{} (saved)", target.file_name), cx);
                // Saving makes the current contents the new saved copy, so the
                // left side follows the file instead of freezing at open time.
                cx.subscribe(
                    &buffer,
                    |diff_view: &mut FileDiffView, buffer, event, cx| {
                        if matches!(event, BufferEvent::Saved | BufferEvent::Reloaded) {
                            let text = buffer.read(cx).text();
                            diff_view.old_buffer().update(cx, |saved_buffer, cx| {
                                saved_buffer.set_text(text, cx);
                            });
                        }
                    },
                )
                .detach();
                diff_view
            });
            workspace.active_pane().update(cx, |pane, cx| {
                pane.add_item(Box::new(diff_view), true, true, None, window, cx);
            });
        })
    })
    .detach_and_notify_err(weak_workspace, window, cx);
}

fn open_file_diff(
    old_path: PathBuf,
    target_path: &Path,
    cursor: Point,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    if old_path == target_path {
        workspace
            .update(cx, |workspace, cx| {
                show_compare_error(
                    workspace,
                    "That's the file you're comparing from.".into(),
                    cx,
                );
            })
            .log_err();
        return;
    }
    FileDiffView::open(
        old_path,
        target_path.to_path_buf(),
        Some(cursor),
        workspace.clone(),
        window,
        cx,
    )
    .detach_and_notify_err(workspace, window, cx);
}

#[cfg(test)]
mod tests;
