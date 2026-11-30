//! Lathe's VS Code style file comparison commands: compare the active file
//! with another file, with the clipboard, or with its saved copy on disk.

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

pub struct CompareFilePicker {
    picker: Entity<Picker<CompareFilePickerDelegate>>,
}

impl CompareFilePicker {
    fn new(
        target: CompareTarget,
        recent_matches: Vec<PathMatch>,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = CompareFilePickerDelegate {
            compare_file_picker: cx.entity().downgrade(),
            workspace,
            project,
            target,
            recent_matches,
            matches: Vec::new(),
            selected_index: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        Self { picker }
    }
}

impl ModalView for CompareFilePicker {}

impl EventEmitter<DismissEvent> for CompareFilePicker {}

impl Focusable for CompareFilePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for CompareFilePicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("CompareFilePicker")
            .w(rems(34.))
            .child(self.picker.clone())
    }
}

pub struct CompareFilePickerDelegate {
    compare_file_picker: WeakEntity<CompareFilePicker>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    target: CompareTarget,
    recent_matches: Vec<PathMatch>,
    matches: Vec<PathMatch>,
    selected_index: usize,
    cancel_flag: Arc<AtomicBool>,
}

fn recent_matches(workspace: &Workspace, target: &ProjectPath, cx: &App) -> Vec<PathMatch> {
    let include_root_name = workspace.visible_worktrees(cx).count() > 1;
    let project = workspace.project().read(cx);
    workspace
        .recent_navigation_history(Some(20), cx)
        .into_iter()
        .filter(|(project_path, _)| project_path != target)
        .map(|(project_path, _)| {
            let path_prefix = include_root_name
                .then(|| {
                    project
                        .worktree_for_id(project_path.worktree_id, cx)
                        .map(|worktree| worktree.read(cx).root_name().into())
                })
                .flatten()
                .unwrap_or_else(RelPath::empty_arc);
            PathMatch {
                score: 0.,
                positions: Vec::new(),
                worktree_id: project_path.worktree_id.to_usize(),
                path: project_path.path,
                path_prefix,
                distance_to_relative_ancestor: 0,
                is_dir: false,
            }
        })
        .collect()
}

impl CompareFilePickerDelegate {
    fn is_browse_row(&self, index: usize) -> bool {
        index >= self.matches.len()
    }

    fn abs_path_for_match(&self, path_match: &PathMatch, cx: &App) -> Option<PathBuf> {
        let worktree = self
            .project
            .read(cx)
            .worktree_for_id(WorktreeId::from_usize(path_match.worktree_id), cx)?;
        Some(worktree.read(cx).absolutize(&path_match.path))
    }

    fn browse_outside_project(&self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let target_path = self.target.abs_path.clone();
        let cursor = self.target.cursor;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare".into()),
        });
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                let Some(old_path) = paths
                    .await
                    .log_err()
                    .and_then(|result| result.log_err())
                    .flatten()
                    .and_then(|paths| paths.into_iter().next())
                else {
                    return;
                };
                cx.update(|window, cx| {
                    open_file_diff(old_path, &target_path, cursor, workspace, window, cx);
                })
                .log_err();
            })
            .detach();
    }
}

impl PickerDelegate for CompareFilePickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "compare file picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        format!("Compare {} with…", self.target.file_name).into()
    }

    fn match_count(&self) -> usize {
        self.matches.len() + 1
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.cancel_flag.store(true, atomic::Ordering::Relaxed);
        let query = query.trim().to_string();
        if query.is_empty() {
            self.matches = self.recent_matches.clone();
            self.selected_index = 0;
            cx.notify();
            return Task::ready(());
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel_flag.clone();
        let worktrees = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .collect::<Vec<_>>();
        let include_root_name = worktrees.len() > 1;
        let candidate_sets = worktrees
            .into_iter()
            .map(|worktree| {
                let worktree = worktree.read(cx);
                PathMatchCandidateSet {
                    snapshot: worktree.snapshot(),
                    include_ignored: worktree.root_entry().is_some_and(|entry| entry.is_ignored),
                    include_root_name,
                    candidates: project::Candidates::Files,
                }
            })
            .collect::<Vec<_>>();
        let relative_to = Some(self.target.project_path.path.clone());
        let target_project_path = self.target.project_path.clone();
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |picker, cx| {
            let matches = fuzzy::match_path_sets(
                candidate_sets.as_slice(),
                query.as_str(),
                &relative_to,
                false,
                100,
                &cancel_flag,
                executor,
            )
            .await;
            if cancel_flag.load(atomic::Ordering::Relaxed) {
                return;
            }
            picker
                .update(cx, |picker, cx| {
                    picker.delegate.matches = matches
                        .into_iter()
                        .filter(|path_match| {
                            !(WorktreeId::from_usize(path_match.worktree_id)
                                == target_project_path.worktree_id
                                && path_match.path == target_project_path.path)
                        })
                        .collect();
                    picker.delegate.selected_index = 0;
                    cx.notify();
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if self.is_browse_row(self.selected_index) {
            self.browse_outside_project(window, cx);
        } else if let Some(old_path) = self
            .matches
            .get(self.selected_index)
            .and_then(|path_match| self.abs_path_for_match(path_match, cx))
        {
            open_file_diff(
                old_path,
                &self.target.abs_path,
                self.target.cursor,
                self.workspace.clone(),
                window,
                cx,
            );
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.compare_file_picker
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        if self.is_browse_row(index) {
            return Some(
                ListItem::new(index)
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected)
                    .start_slot(Icon::new(IconName::FolderOpen).color(Color::Muted))
                    .child(Label::new("Browse for a file outside the project…")),
            );
        }

        let path_match = self.matches.get(index)?;
        let path_style = self.project.read(cx).path_style(cx);
        let full_path = if path_match.path_prefix.is_empty() {
            path_match.path.display(path_style).to_string()
        } else {
            path_match
                .path_prefix
                .join(&path_match.path)
                .display(path_style)
                .to_string()
        };
        let file_name = path_match
            .path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_else(|| full_path.clone());
        let name_start = full_path.len().saturating_sub(file_name.len());
        let (directory_positions, name_positions): (Vec<usize>, Vec<usize>) = path_match
            .positions
            .iter()
            .partition(|position| **position < name_start);
        let name_positions = name_positions
            .into_iter()
            .map(|position| position - name_start)
            .collect::<Vec<_>>();
        let directory = full_path.get(..name_start).unwrap_or_default().to_string();
        let icon = FileIcons::get_icon(Path::new(&file_name), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File))
            .color(Color::Muted);

        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(icon)
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(HighlightedLabel::new(file_name, name_positions))
                        .child(
                            HighlightedLabel::new(directory, directory_positions)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{BorrowAppContext, ClipboardItem, TestAppContext, VisualTestContext};
    use project::FakeFs;
    use serde_json::json;
    use settings::{DiffViewStyle, SettingsStore};
    use util::path;
    use workspace::{Item as _, MultiWorkspace};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.editor.diff_view_style = Some(DiffViewStyle::Unified);
                });
            });
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    async fn open_workspace_with_file<'a>(
        file_path: &str,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<Project>,
        Entity<Editor>,
        &'a mut VisualTestContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/root"),
            json!({
                "a.txt": "one\ntwo\nthree\n",
                "b.txt": "one\n2\nthree\n",
                "nested": { "c.txt": "c\n" },
            }),
        )
        .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer(file_path, cx))
            .await
            .unwrap();
        let editor = workspace.update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| {
                Editor::for_buffer(buffer, Some(workspace.project().clone()), window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });
        cx.run_until_parked();
        (workspace, project, editor, cx)
    }

    fn active_item_of<T: 'static>(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<T>
    where
        T: workspace::Item,
    {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<T>())
                .expect("the active item should be the expected type")
        })
    }

    #[gpui::test]
    async fn test_compare_active_file_with_picked_file(cx: &mut TestAppContext) {
        let (workspace, _project, _editor, cx) =
            open_workspace_with_file(path!("/root/a.txt"), cx).await;

        workspace.update_in(cx, |workspace, window, cx| {
            compare_active_file_with(workspace, &CompareActiveFileWith, window, cx);
        });
        let picker = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<CompareFilePicker>(cx)
                .expect("the compare picker should be open")
                .read(cx)
                .picker
                .clone()
        });

        picker
            .update_in(cx, |picker, window, cx| {
                picker.delegate.update_matches("txt".into(), window, cx)
            })
            .await;
        cx.run_until_parked();
        let matched_paths = picker.read_with(cx, |picker, _| {
            picker
                .delegate
                .matches
                .iter()
                .map(|path_match| path_match.path.as_unix_str().to_string())
                .collect::<Vec<_>>()
        });
        assert!(matched_paths.contains(&"b.txt".to_string()));
        assert!(matched_paths.contains(&"nested/c.txt".to_string()));
        assert!(
            !matched_paths.contains(&"a.txt".to_string()),
            "the active file shouldn't be offered as its own comparison"
        );

        picker
            .update_in(cx, |picker, window, cx| {
                picker.delegate.update_matches("b.txt".into(), window, cx)
            })
            .await;
        cx.run_until_parked();
        picker.update_in(cx, |picker, window, cx| {
            picker.delegate.selected_index = 0;
            picker.delegate.confirm(false, window, cx);
        });
        cx.run_until_parked();

        let diff_view = active_item_of::<FileDiffView>(&workspace, cx);
        diff_view.read_with(cx, |diff_view, cx| {
            assert_eq!(diff_view.tab_content_text(0, cx), "b.txt ↔ a.txt");
        });
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_modal::<CompareFilePicker>(cx).is_none());
        });
    }

    #[gpui::test]
    async fn test_compare_active_file_with_saved_follows_saves(cx: &mut TestAppContext) {
        let (workspace, project, editor, cx) =
            open_workspace_with_file(path!("/root/a.txt"), cx).await;
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("one\nTWO\nthree\n", window, cx);
        });

        workspace.update_in(cx, |workspace, window, cx| {
            compare_active_file_with_saved(workspace, &CompareActiveFileWithSaved, window, cx);
        });
        cx.run_until_parked();

        let diff_view = active_item_of::<FileDiffView>(&workspace, cx);
        diff_view.read_with(cx, |diff_view, cx| {
            assert_eq!(diff_view.tab_content_text(0, cx), "a.txt (saved) ↔ a.txt");
            assert_eq!(diff_view.old_buffer().read(cx).text(), "one\ntwo\nthree\n");
            assert_eq!(diff_view.new_buffer().read(cx).text(), "one\nTWO\nthree\n");
        });

        let buffer = diff_view.read_with(cx, |diff_view, _| diff_view.new_buffer().clone());
        project
            .update(cx, |project, cx| project.save_buffer(buffer, cx))
            .await
            .unwrap();
        cx.run_until_parked();
        diff_view.read_with(cx, |diff_view, cx| {
            assert_eq!(
                diff_view.old_buffer().read(cx).text(),
                "one\nTWO\nthree\n",
                "saving should make the current contents the new saved copy"
            );
        });
    }

    #[gpui::test]
    async fn test_compare_active_file_with_clipboard_ignores_selection(cx: &mut TestAppContext) {
        let (workspace, _project, editor, cx) =
            open_workspace_with_file(path!("/root/a.txt"), cx).await;
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([Point::new(1, 0)..Point::new(1, 3)]);
            });
        });
        cx.write_to_clipboard(ClipboardItem::new_string("one\n2\nthree\n".into()));

        workspace.update_in(cx, |workspace, window, cx| {
            compare_active_file_with_clipboard(
                workspace,
                &CompareActiveFileWithClipboard,
                window,
                cx,
            );
        });
        cx.run_until_parked();

        let diff_view = active_item_of::<TextDiffView>(&workspace, cx);
        diff_view.read_with(cx, |diff_view, cx| {
            assert_eq!(diff_view.tab_content_text(0, cx), "Clipboard ↔ a.txt");
        });
    }

    #[gpui::test]
    async fn test_compare_with_saved_requires_a_file_on_disk(cx: &mut TestAppContext) {
        let (workspace, _project, _editor, cx) =
            open_workspace_with_file(path!("/root/a.txt"), cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            let untitled = cx.new(|cx| Editor::single_line(window, cx));
            workspace.add_item_to_active_pane(Box::new(untitled), None, true, window, cx);
        });
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            compare_active_file_with_saved(workspace, &CompareActiveFileWithSaved, window, cx);
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            let active_item = workspace.active_item(cx).unwrap();
            assert!(active_item.downcast::<FileDiffView>().is_none());
            assert!(active_item.act_as::<Editor>(cx).is_some());
        });
    }
}
