//! Editing files, and keeping unsaved edits in a tab.

use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use editor::Editor;
use extension_host::wasm_host::lathe::{LatheFileEdit, validate_ranges};
use extension_host::wasm_host::lathe_workspace::text_version;
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Task};
use language::Buffer;
use project::Project;
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use super::paths::{Ambiguous, check_on_disk, resolve};

pub fn apply_edit(
    edits: Vec<LatheFileEdit>,
    save: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        // Find every file first, so a bad path changes nothing.
        let files = cx.update(|cx| {
            edits
                .iter()
                .map(|edit| resolve(&edit.path, Ambiguous::Refuse, window, cx))
                .collect::<Result<Vec<_>>>()
        })?;
        let fs = cx.update(|cx| files.first().map(|file| file.project.read(cx).fs().clone()));
        let fs = fs.context("apply-edit needs at least one file")?;
        // Two names (a symlink, other letter case) for one file would have
        // the second edit land on text the first already changed.
        let mut seen = HashSet::default();
        let mut keys = Vec::with_capacity(files.len());
        for file in &files {
            let real = check_on_disk(&fs, file, cx).await?;
            if !seen.insert(real.key.clone()) {
                bail!("{} is listed more than once", file.location.abs_path);
            }
            keys.push(real.key);
        }
        // Unsaved edits live only in their buffers, which the project keeps
        // only while something holds them: each needs a tab to go in.
        if !save {
            cx.update(|cx| {
                for file in &files {
                    if tab_target(&file.project, window, cx).is_none() {
                        bail!(
                            "no Lathe window shows the folder {} is in; pass `save` to edit it",
                            file.location.abs_path
                        );
                    }
                }
                anyhow::Ok(())
            })?;
        }

        let opening = cx.update(|cx| {
            files
                .iter()
                .map(|file| {
                    file.project.update(cx, |project, cx| {
                        project.open_buffer(file.project_path.clone(), cx)
                    })
                })
                .collect::<Vec<_>>()
        });
        let mut buffers = Vec::with_capacity(files.len());
        for (file, task) in files.iter().zip(opening) {
            let buffer = task
                .await
                .with_context(|| format!("opening {}", file.location.abs_path))?;
            buffers.push(buffer);
        }
        let distinct = buffers
            .iter()
            .map(|buffer| buffer.entity_id())
            .collect::<HashSet<_>>();
        if distinct.len() != buffers.len() {
            bail!("the same file is listed more than once");
        }
        // Opening took a while; make sure each path still names the file
        // that was checked, so a symlink changed meanwhile isn't followed.
        for (file, key) in files.iter().zip(&keys) {
            let real = check_on_disk(&fs, file, cx).await?;
            if &real.key != key {
                bail!(
                    "{} changed while it was being opened",
                    file.location.abs_path
                );
            }
        }

        // Check everything and apply it in one go, so nothing can change in
        // between and either every file changes or none does.
        cx.update(|cx| {
            // A window may have closed while the files opened.
            if !save {
                for file in &files {
                    if tab_target(&file.project, window, cx).is_none() {
                        bail!(
                            "no Lathe window shows the folder {} is in; pass `save` to edit it",
                            file.location.abs_path
                        );
                    }
                }
            }
            for ((file, edit), buffer) in files.iter().zip(&edits).zip(&buffers) {
                let buffer = buffer.read(cx);
                let name = &file.location.abs_path;
                if buffer.read_only() {
                    bail!("{name} is read-only");
                }
                // Saving would write the user's own unsaved work too, or
                // overwrite a newer version on disk without asking them.
                if save && buffer.has_conflict() {
                    bail!(
                        "{name} changed on disk since it was opened; call apply-edit without `save` to leave saving to the user"
                    );
                }
                if save && buffer.is_dirty() {
                    bail!(
                        "{name} has unsaved changes; call apply-edit without `save` to leave saving to the user"
                    );
                }
                let text = buffer.text();
                if let Some(version) = edit.version
                    && version != text_version(&text)
                {
                    bail!("{name} changed since it was read; read it again and retry");
                }
                validate_ranges(&text, edit.edits.iter().map(|(range, _)| range), true)
                    .with_context(|| format!("in {name}"))?;
            }
            for (edit, buffer) in edits.iter().zip(&buffers) {
                if edit.edits.is_empty() {
                    continue;
                }
                // Its own undo step, not grouped with typing just before or
                // after it.
                buffer.update(cx, |buffer, cx| {
                    buffer.finalize_last_transaction();
                    buffer.edit(edit.edits.iter().cloned(), None, cx);
                    buffer.finalize_last_transaction();
                });
            }
            anyhow::Ok(())
        })?;

        if save {
            let mut by_project: Vec<(Entity<Project>, collections::HashSet<Entity<Buffer>>)> =
                Vec::new();
            for (file, buffer) in files.iter().zip(&buffers) {
                match by_project
                    .iter_mut()
                    .find(|(project, _)| project == &file.project)
                {
                    Some((_, buffers)) => {
                        buffers.insert(buffer.clone());
                    }
                    None => by_project.push((
                        file.project.clone(),
                        collections::HashSet::from_iter([buffer.clone()]),
                    )),
                }
            }
            let mut saved = Ok(());
            for (project, buffers) in by_project {
                saved = cx
                    .update(|cx| {
                        project.update(cx, |project, cx| project.save_buffers(buffers, cx))
                    })
                    .await;
                if saved.is_err() {
                    break;
                }
            }
            if let Err(error) = saved {
                // The edits are made; don't leave unsaved ones out of sight.
                cx.update(|cx| {
                    for (file, buffer) in files.iter().zip(&buffers) {
                        if buffer.read(cx).is_dirty() {
                            show_in_tab(&file.project, buffer, window, cx);
                        }
                    }
                });
                return Err(error.context("the files were edited but not all of them saved"));
            }
        } else {
            cx.update(|cx| {
                for (file, buffer) in files.iter().zip(&buffers) {
                    show_in_tab(&file.project, buffer, window, cx);
                }
            });
        }
        Ok(())
    })
}

/// Every workspace in every Lathe window, `window`'s first, then the active
/// window's.
fn all_workspaces(
    window: Option<AnyWindowHandle>,
    cx: &App,
) -> Vec<(gpui::WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let mut seen = HashSet::default();
    window
        .into_iter()
        .chain(cx.active_window())
        .chain(cx.windows())
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .filter(|window| seen.insert(window.window_id()))
        .flat_map(|window| {
            let workspaces = window
                .read(cx)
                .map(|multi| multi.workspaces().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            workspaces
                .into_iter()
                .map(move |workspace| (window, workspace))
        })
        .collect()
}

/// The workspace to open a tab for one of `project`'s files in, preferring
/// `window`. It may not be the one its window is showing.
fn tab_target(
    project: &Entity<Project>,
    window: Option<AnyWindowHandle>,
    cx: &App,
) -> Option<(gpui::WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    all_workspaces(window, cx)
        .into_iter()
        .find(|(_, workspace)| workspace.read(cx).project() == project)
}

/// Makes sure an edited, unsaved buffer has a tab somewhere, opening one in
/// the background (without activating it) in a workspace showing `project`,
/// preferring `window`.
fn show_in_tab(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    window: Option<AnyWindowHandle>,
    cx: &mut App,
) {
    let has_tab = all_workspaces(window, cx).iter().any(|(_, workspace)| {
        workspace
            .read(cx)
            .items_of_type::<Editor>(cx)
            .any(|editor| editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer))
    });
    if has_tab {
        return;
    }
    let Some((window, workspace)) = tab_target(project, window, cx) else {
        log::error!("no workspace to show an extension's unsaved edit in");
        return;
    };
    let buffer = buffer.clone();
    let project = project.clone();
    window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.add_item_inner(Box::new(editor), false, false, false, None, window, cx);
                });
            });
        })
        .log_err();
}
