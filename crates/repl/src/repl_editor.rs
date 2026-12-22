//! REPL operations on an [`Editor`].

use std::ops::Range;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use editor::{AnchorRangeExt as _, Editor, MultiBufferOffset};
use gpui::{App, Entity, Task, TaskExt as _, WeakEntity, Window, prelude::*};
use language::{BufferSnapshot, Language, LanguageName, Point, ToOffset as _};
use project::{ProjectItem as _, ProjectPath, WorktreeId};
use workspace::{Workspace, notifications::NotificationId};

use crate::kernels::PythonEnvKernelSpecification;
use crate::quarto::{
    declared_kernel, fence_language, is_executable_cell, is_in_fenced_block, is_quarto,
};
use crate::repl_store::ReplStore;
use crate::session::SessionEvent;
use crate::{
    ClearCurrentOutput, ClearOutputs, Interrupt, JupyterSettings, KernelSpecification, Restart,
    Session, Shutdown,
};

const KERNEL_INSTALL_DOCS_URL: &str = "https://zed.dev/docs/repl#language-specific-instructions";

pub fn assign_kernelspec(
    kernel_specification: KernelSpecification,
    weak_editor: WeakEntity<Editor>,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let store = ReplStore::global(cx);
    if !store.read(cx).is_enabled() {
        return Ok(());
    }

    let editor = weak_editor.upgrade().context("editor was dropped")?;
    let worktree_id =
        worktree_id_for_editor(weak_editor, cx).context("editor is not in a worktree")?;
    let language = language_for_chosen_kernel(&editor, &kernel_specification, cx)
        .context("editor has no language")?;

    store.update(cx, |store, cx| {
        store.set_active_kernelspec(
            worktree_id,
            language.name(),
            kernel_specification.clone(),
            cx,
        );
    });
    if let Some(path) = buffer_snapshot(&editor, cx).and_then(|buffer| file_path(&buffer, cx)) {
        store.update(cx, |store, _cx| {
            store.select_kernel_for_file(path, language.name(), kernel_specification.clone());
        });
    }

    let previous_session = store
        .read(cx)
        .session_for_language(editor.entity_id(), &language, cx)
        .cloned();
    if let Some(session) = previous_session {
        store.update(cx, |store, _cx| store.remove_session(session.entity_id()));
        session.update(cx, |session, cx| {
            session.clear_outputs(cx);
            session.shutdown(window, cx);
        });
    }

    start_session(&editor, language.name(), kernel_specification, window, cx);

    Ok(())
}

fn start_session(
    editor: &Entity<Editor>,
    language: LanguageName,
    kernel_specification: KernelSpecification,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Session> {
    let store = ReplStore::global(cx);
    let fs = store.read(cx).fs().clone();
    let weak_editor = editor.downgrade();
    let session = cx.new(|cx| Session::new(weak_editor, fs, kernel_specification, window, cx));

    editor.update(cx, |_editor, cx| {
        cx.notify();

        let store = store.clone();
        cx.subscribe(&session, move |_editor, session, event, cx| match event {
            SessionEvent::Shutdown => {
                store.update(cx, |store, _cx| store.remove_session(session.entity_id()));
            }
        })
        .detach();
    });

    store.update(cx, |store, _cx| {
        store.insert_session(editor.entity_id(), language, session.clone());
    });

    session
}

/// The language a kernel picked in the toolbar should run.
///
/// Usually the one at the cursor, even if the kernel calls its language something else. In
/// a document, picking an R kernel from a Python cell is meant for the R cells.
fn language_for_chosen_kernel(
    editor: &Entity<Editor>,
    kernel_specification: &KernelSpecification,
    cx: &mut App,
) -> Option<Arc<Language>> {
    let kernel_language = kernel_specification.language();
    let language_at_cursor = language_at_cursor(editor, cx);
    if let Some(language) = &language_at_cursor
        && language.matches_kernel_language(kernel_language.as_ref())
    {
        return language_at_cursor;
    }

    let snapshot = buffer_snapshot(editor, cx)?;
    if is_document(&snapshot) {
        let language_in_document = snapshot
            .injections_intersecting_range(0..snapshot.len())
            .flat_map(|(range, _)| languages_at(&snapshot, range.start))
            .find(|language| language.matches_kernel_language(kernel_language.as_ref()));
        if language_in_document.is_some() {
            return language_in_document;
        }
    }

    language_at_cursor.or_else(|| snapshot.language().cloned())
}

pub fn install_ipykernel_and_assign(
    kernel_specification: KernelSpecification,
    weak_editor: WeakEntity<Editor>,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    install_ipykernel(kernel_specification, window, cx, move |spec, window, cx| {
        assign_kernelspec(spec, weak_editor, window, cx)
    })
}

/// Installs ipykernel into the environment `kernel_specification` points at, then hands
/// the updated spec to `on_ready`.
///
/// The notebook editor has no `Editor` to assign a session to, so the step that consumes
/// the installed kernel is left to the caller.
pub fn install_ipykernel(
    kernel_specification: KernelSpecification,
    window: &mut Window,
    cx: &mut App,
    on_ready: impl FnOnce(KernelSpecification, &mut Window, &mut App) -> Result<()> + 'static,
) -> Result<()> {
    let KernelSpecification::PythonEnv(ref env_spec) = kernel_specification else {
        return on_ready(kernel_specification, window, cx);
    };

    let python_path = env_spec.path.clone();
    let env_name = env_spec.name.clone();
    let is_uv = env_spec.is_uv();
    let env_spec = env_spec.clone();

    struct IpykernelInstall;
    let notification_id = NotificationId::unique::<IpykernelInstall>();

    let workspace = Workspace::for_window(window, cx);
    if let Some(workspace) = &workspace {
        workspace.update(cx, |workspace, cx| {
            workspace.show_toast(
                workspace::Toast::new(
                    notification_id.clone(),
                    format!("Installing ipykernel in {}...", env_name),
                ),
                cx,
            );
        });
    }

    let weak_workspace = workspace.map(|w| w.downgrade());
    let window_handle = window.window_handle();

    let install_task = cx.background_spawn(async move {
        let output = if is_uv {
            util::command::new_command("uv")
                .args(&[
                    "pip",
                    "install",
                    "ipykernel",
                    "--python",
                    &python_path.to_string_lossy(),
                ])
                .env_remove("PYTHONEXECUTABLE")
                .env_remove("__PYVENV_LAUNCHER__")
                .output()
                .await
                .context("failed to run uv pip install ipykernel")?
        } else {
            util::command::new_command(python_path.to_string_lossy().as_ref())
                .args(&["-m", "pip", "install", "ipykernel"])
                .env_remove("PYTHONEXECUTABLE")
                .env_remove("__PYVENV_LAUNCHER__")
                .output()
                .await
                .context("failed to run pip install ipykernel")?
        };

        if output.status.success() {
            anyhow::Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("{}", stderr.lines().last().unwrap_or("unknown error"))
        }
    });

    cx.spawn(async move |cx| {
        let result = install_task.await;

        match result {
            Ok(()) => {
                if let Some(weak_workspace) = &weak_workspace {
                    weak_workspace
                        .update(cx, |workspace, cx| {
                            workspace.dismiss_toast(&notification_id, cx);
                            workspace.show_toast(
                                workspace::Toast::new(
                                    notification_id.clone(),
                                    format!("ipykernel installed in {}", env_name),
                                )
                                .autohide(),
                                cx,
                            );
                        })
                        .ok();
                }

                window_handle
                    .update(cx, |_, window, cx| {
                        let store = ReplStore::global(cx);
                        store.update(cx, |store, cx| {
                            store.mark_ipykernel_installed(cx, &env_spec);
                        });

                        let updated_spec =
                            KernelSpecification::PythonEnv(PythonEnvKernelSpecification {
                                has_ipykernel: true,
                                ..env_spec
                            });
                        util::ResultExt::log_err(on_ready(updated_spec, window, cx));
                    })
                    .ok();
            }
            Err(error) => {
                if let Some(weak_workspace) = &weak_workspace {
                    weak_workspace
                        .update(cx, |workspace, cx| {
                            workspace.dismiss_toast(&notification_id, cx);
                            workspace.show_toast(
                                workspace::Toast::new(
                                    notification_id.clone(),
                                    format!(
                                        "Failed to install ipykernel in {}: {}",
                                        env_name, error
                                    ),
                                ),
                                cx,
                            );
                        })
                        .ok();
                }
            }
        }
    })
    .detach();

    Ok(())
}

pub fn run(
    editor: WeakEntity<Editor>,
    move_down: bool,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let store = ReplStore::global(cx);
    if !store.read(cx).is_enabled() {
        return Ok(());
    }
    store.update(cx, |store, cx| store.ensure_kernelspecs(cx));

    let editor = editor.upgrade().context("editor was dropped")?;
    let selected_range = editor
        .update(cx, |editor, cx| {
            editor
                .selections
                .newest_adjusted(&editor.display_snapshot(cx))
        })
        .range();

    if let Some(rescan) = rescan_for_missing_kernels(&editor, selected_range.clone(), cx) {
        // The file can be edited and the cursor moved before the scan finishes.
        let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
        let selected_range =
            snapshot.anchor_before(selected_range.start)..snapshot.anchor_after(selected_range.end);
        let editor = editor.downgrade();
        window
            .spawn(cx, async move |cx| {
                rescan.await;
                cx.update(|window, cx| {
                    let Some(editor) = editor.upgrade() else {
                        return Ok(());
                    };
                    let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
                    let selected_range = selected_range.to_point(&snapshot);
                    run_range(editor, selected_range, move_down, window, cx)
                })?
            })
            .detach_and_log_err(cx);
        return Ok(());
    }

    run_range(editor, selected_range, move_down, window, cx)
}

/// Starts looking for kernels again if code in `range` has none to run on.
fn rescan_for_missing_kernels(
    editor: &Entity<Editor>,
    range: Range<Point>,
    cx: &mut App,
) -> Option<Task<()>> {
    let snapshot = buffer_snapshot(editor, cx)?;
    let worktree_id = snapshot.file()?.worktree_id(cx);

    let mut needs_kernel = false;
    let mut needs_python = false;
    for cell in unrunnable_cells(&snapshot, range.clone(), cx) {
        if let UnrunnableCell::NeedsKernel { language } = cell {
            needs_kernel = true;
            needs_python |= language == "Python";
        }
    }
    for runnable_range in runnable_ranges(&snapshot, range, cx).0 {
        let Some(language) = kernel_language_at(&snapshot, runnable_range.start, cx)
            .or_else(|| snapshot.language_at(runnable_range.start).cloned())
        else {
            continue;
        };
        let has_session = ReplStore::global(cx)
            .read(cx)
            .session_for_language(editor.entity_id(), &language, cx)
            .is_some();
        if !has_session && resolve_kernelspec(&snapshot, worktree_id, &language, cx).is_err() {
            needs_kernel = true;
            needs_python |= language.name() == "Python";
        }
    }
    if !needs_kernel {
        return None;
    }

    let python_project = needs_python
        .then(|| editor.read(cx).project().cloned())
        .flatten();
    ReplStore::global(cx).update(cx, |store, cx| {
        store.rescan_kernels(worktree_id, python_project, cx)
    })
}

fn run_range(
    editor: Entity<Editor>,
    selected_range: Range<Point>,
    move_down: bool,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let store = ReplStore::global(cx);
    let multibuffer = editor.read(cx).buffer().clone();
    let Some(buffer) = multibuffer.read(cx).as_singleton() else {
        return Ok(());
    };

    let Some(project_path) = buffer.read(cx).project_path(cx) else {
        return Ok(());
    };

    let buffer_snapshot = buffer.read(cx).snapshot();
    let unrunnable_cell = unrunnable_cells(&buffer_snapshot, selected_range.clone(), cx)
        .into_iter()
        .next();
    if let Some(cell) = unrunnable_cell {
        explain_unrunnable_cell(&editor, project_path.worktree_id, cell, cx);
    }
    let (runnable_ranges, next_cell_point) = runnable_ranges(&buffer_snapshot, selected_range, cx);

    let mut first_error = None;
    for runnable_range in runnable_ranges {
        let Some(language) = kernel_language_at(&buffer_snapshot, runnable_range.start, cx)
            .or_else(|| buffer_snapshot.language_at(runnable_range.start).cloned())
        else {
            continue;
        };

        let existing_session = store
            .read(cx)
            .session_for_language(editor.entity_id(), &language, cx)
            .cloned();
        let session = match existing_session {
            Some(session) => session,
            None => {
                let kernel_specification = match resolve_kernelspec(
                    &buffer_snapshot,
                    project_path.worktree_id,
                    &language,
                    cx,
                ) {
                    Ok(kernel_specification) => kernel_specification,
                    Err(error) => {
                        if let KernelspecError::Declared(message) = &error {
                            show_run_error(&editor, cx, |id| {
                                workspace::Toast::new(id, message.clone())
                            });
                        }
                        // Cells in other languages can still run.
                        first_error.get_or_insert(error);
                        continue;
                    }
                };
                start_session(&editor, language.name(), kernel_specification, window, cx)
            }
        };
        store.update(cx, |store, _cx| {
            store.mark_session_used(editor.entity_id(), session.entity_id());
        });

        let selected_text;
        let anchor_range;
        let next_cursor;
        {
            let snapshot = multibuffer.read(cx).read(cx);
            selected_text = snapshot
                .text_for_range(runnable_range.clone())
                .collect::<String>();
            anchor_range = snapshot.anchor_before(runnable_range.start)
                ..snapshot.anchor_after(runnable_range.end);
            next_cursor = next_cell_point.map(|point| snapshot.anchor_after(point));
        }

        // A cell whose language was changed still has output from its previous session.
        for other_session in editor_sessions(&editor.downgrade(), cx) {
            other_session.update(cx, |session, cx| {
                session.clear_outputs_overlapping(&anchor_range, cx);
            });
        }

        session.update(cx, |session, cx| {
            session.execute(
                selected_text,
                anchor_range,
                next_cursor,
                move_down,
                window,
                cx,
            );
        });
    }

    match first_error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

/// A language that cells are commonly written in and that has a Jupyter kernel.
struct CellLanguage {
    name: &'static str,
    fences: &'static [&'static str],
    /// The extension that provides the language, unless it is built in.
    extension_id: Option<&'static str>,
}

const CELL_LANGUAGES: &[CellLanguage] = &[
    CellLanguage {
        name: "Python",
        fences: &["python", "python3", "py"],
        extension_id: None,
    },
    CellLanguage {
        name: "TypeScript",
        fences: &["typescript", "ts"],
        extension_id: None,
    },
    CellLanguage {
        name: "R",
        fences: &["r"],
        extension_id: Some("r"),
    },
    CellLanguage {
        name: "Julia",
        fences: &["julia", "jl"],
        extension_id: Some("julia"),
    },
    CellLanguage {
        name: "Scala",
        fences: &["scala"],
        extension_id: Some("scala"),
    },
];

#[derive(Debug, PartialEq, Eq)]
enum UnrunnableCell {
    NeedsExtension {
        language: &'static str,
        extension_id: &'static str,
    },
    NeedsKernel {
        language: &'static str,
    },
}

/// The cells in `range` that the user could run after installing something.
fn unrunnable_cells(
    buffer: &BufferSnapshot,
    range: Range<Point>,
    cx: &mut App,
) -> Vec<UnrunnableCell> {
    if !is_document(buffer) {
        return Vec::new();
    }
    let mut cells = Vec::new();
    let is_quarto = is_quarto(buffer.language(), buffer.file());
    for content_range in injected_ranges(buffer, range) {
        let start = buffer.offset_to_point(content_range.start);
        if (is_quarto && !is_executable_cell(buffer, start.row))
            || kernel_language_at(buffer, start, cx).is_some()
        {
            continue;
        }
        let Some(fence) = fence_language(buffer, start.row) else {
            continue;
        };
        let Some(cell_language) = CELL_LANGUAGES
            .iter()
            .find(|language| language.fences.contains(&fence.as_str()))
        else {
            continue;
        };

        let language = cell_language.name;
        let is_loaded = languages_at(buffer, content_range.start)
            .iter()
            .any(|loaded| loaded.name().as_ref() == language);
        cells.push(match cell_language.extension_id {
            Some(extension_id) if !is_loaded => UnrunnableCell::NeedsExtension {
                language,
                extension_id,
            },
            _ => UnrunnableCell::NeedsKernel { language },
        });
    }
    cells
}

fn explain_unrunnable_cell(
    editor: &Entity<Editor>,
    worktree_id: WorktreeId,
    cell: UnrunnableCell,
    cx: &mut App,
) {
    match cell {
        UnrunnableCell::NeedsExtension {
            language,
            extension_id,
        } => {
            let Some(workspace) = editor.read(cx).workspace() else {
                return;
            };
            let is_offered = workspace.update(cx, |workspace, cx| {
                extensions_ui::suggest_extension(
                    workspace,
                    extension_id,
                    format!(
                        "Running {language} cells needs the '{extension_id}' extension. \
                         Do you want to install it?"
                    ),
                    cx,
                )
            });
            if !is_offered {
                show_run_error(editor, cx, |id| {
                    workspace::Toast::new(
                        id,
                        format!("Running {language} cells needs the '{extension_id}' extension."),
                    )
                    .on_click("Show Extension", move |window, cx| {
                        window.dispatch_action(
                            Box::new(zed_actions::Extensions {
                                category_filter: None,
                                id: Some(extension_id.to_string()),
                            }),
                            cx,
                        );
                    })
                });
            }
        }
        UnrunnableCell::NeedsKernel { language } => {
            let is_discovering = ReplStore::global(cx)
                .read(cx)
                .is_discovering_kernels(worktree_id);
            show_run_error(editor, cx, |id| {
                if is_discovering {
                    workspace::Toast::new(
                        id,
                        "Still looking for Jupyter kernels. Try again in a moment.",
                    )
                } else {
                    workspace::Toast::new(
                        id,
                        format!("Running {language} cells needs a Jupyter kernel for {language}."),
                    )
                    .on_click("How to Install", |_window, cx| {
                        cx.open_url(KERNEL_INSTALL_DOCS_URL)
                    })
                }
            });
        }
    }
}

fn show_run_error(
    editor: &Entity<Editor>,
    cx: &mut App,
    build_toast: impl FnOnce(NotificationId) -> workspace::Toast,
) {
    struct ReplRunError;

    let Some(workspace) = editor.read(cx).workspace() else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(build_toast(NotificationId::unique::<ReplRunError>()), cx);
    });
}

#[derive(Debug)]
enum KernelspecError {
    /// The document names a kernel that cannot be used. Running its code on another one
    /// could pick up the wrong environment, so this is reported instead.
    Declared(String),
    NotFound(LanguageName),
}

impl std::fmt::Display for KernelspecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Declared(message) => formatter.write_str(message),
            Self::NotFound(language) => {
                write!(formatter, "No kernel found for language: {language}")
            }
        }
    }
}

impl std::error::Error for KernelspecError {}

fn file_path(buffer: &BufferSnapshot, cx: &App) -> Option<ProjectPath> {
    let file = buffer.file()?;
    Some(ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    })
}

/// The kernel that a document declares for `language`, or the user's choice for that
/// document in place of it.
fn document_kernelspec(
    buffer: &BufferSnapshot,
    worktree_id: WorktreeId,
    language: &Arc<Language>,
    cx: &mut App,
) -> Result<Option<KernelSpecification>, KernelspecError> {
    if !is_quarto(buffer.language(), buffer.file()) {
        return Ok(None);
    }
    let Some(declared) = declared_kernel(buffer) else {
        return Ok(None);
    };

    let store = ReplStore::global(cx);
    if let Some(path) = file_path(buffer, cx)
        && let Some(chosen) = store
            .read(cx)
            .selected_kernel_for_file(path, language.name())
    {
        return Ok(Some(chosen.clone()));
    }

    if let Some(kernelspec) = store.read(cx).kernelspec_named(worktree_id, &declared.name) {
        return Ok(language
            .matches_kernel_language(kernelspec.language().as_ref())
            .then(|| kernelspec.clone()));
    }

    let is_declared_for_language = match &declared.language {
        Some(declared_language) => language.matches_kernel_language(declared_language),
        // A bare name doesn't say which language it is for, and that can't be looked up
        // when the kernel isn't installed. Documents lead with their main language.
        None => first_cell_language(buffer, cx).is_none_or(|first| first == language.name()),
    };
    if !is_declared_for_language {
        return Ok(None);
    }

    let name = &declared.name;
    Err(KernelspecError::Declared(
        if store.read(cx).kernelspecs_loaded() {
            format!(
                "This document uses the Jupyter kernel \"{name}\", which isn't installed. \
                 Install it, or choose another kernel from the toolbar."
            )
        } else {
            format!("Still looking for the Jupyter kernel \"{name}\". Try again in a moment.")
        },
    ))
}

/// The language of a Quarto document's first cell that runs on a kernel.
fn first_cell_language(buffer: &BufferSnapshot, cx: &mut App) -> Option<LanguageName> {
    for content_range in injected_ranges(buffer, Point::zero()..buffer.max_point()) {
        let start = buffer.offset_to_point(content_range.start);
        if !is_executable_cell(buffer, start.row) {
            continue;
        }
        if let Some(language) = kernel_language_at(buffer, start, cx) {
            return Some(language.name());
        }
        if let Some(fence) = fence_language(buffer, start.row)
            && let Some(cell_language) = CELL_LANGUAGES
                .iter()
                .find(|language| language.fences.contains(&fence.as_str()))
        {
            return Some(LanguageName::new_static(cell_language.name));
        }
    }
    None
}

fn resolve_kernelspec(
    buffer: &BufferSnapshot,
    worktree_id: WorktreeId,
    language: &Arc<Language>,
    cx: &mut App,
) -> Result<KernelSpecification, KernelspecError> {
    if let Some(kernelspec) = document_kernelspec(buffer, worktree_id, language, cx)? {
        return Ok(kernelspec);
    }

    ReplStore::global(cx)
        .read(cx)
        .active_kernelspec(worktree_id, Some(language.clone()), cx)
        .ok_or_else(|| KernelspecError::NotFound(language.name()))
}

pub enum SessionSupport {
    ActiveSession(Entity<Session>),
    Inactive(KernelSpecification),
    RequiresSetup(LanguageName),
    Unsupported,
}

pub fn worktree_id_for_editor(editor: WeakEntity<Editor>, cx: &mut App) -> Option<WorktreeId> {
    editor.upgrade().and_then(|editor| {
        editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()?
            .read(cx)
            .project_path(cx)
            .map(|path| path.worktree_id)
    })
}

pub fn session(editor: WeakEntity<Editor>, cx: &mut App) -> SessionSupport {
    if let Some(session) = current_session(&editor, cx) {
        return SessionSupport::ActiveSession(session);
    };

    let Some(snapshot) = editor
        .upgrade()
        .and_then(|editor| buffer_snapshot(&editor, cx))
    else {
        return SessionSupport::Unsupported;
    };

    let language = editor
        .upgrade()
        .and_then(|editor| language_at_cursor(&editor, cx));
    let language = if is_document(&snapshot) {
        language
    } else {
        language.or_else(|| get_language(editor.clone(), cx))
    };
    let Some(language) = language else {
        return SessionSupport::Unsupported;
    };

    let Some(worktree_id) = worktree_id_for_editor(editor, cx) else {
        return SessionSupport::Unsupported;
    };

    match resolve_kernelspec(&snapshot, worktree_id, &language, cx) {
        Ok(kernelspec) => SessionSupport::Inactive(kernelspec),
        Err(_) => {
            // For language_supported, need to check available kernels for language
            if language_supported(&language, Some(worktree_id), cx) {
                SessionSupport::RequiresSetup(language.name())
            } else {
                SessionSupport::Unsupported
            }
        }
    }
}

/// The kernel chosen for the code at the cursor by the user or the document, if any.
pub fn selected_kernelspec(
    editor: WeakEntity<Editor>,
    cx: &mut App,
) -> Option<KernelSpecification> {
    if let Some(session) = current_session(&editor, cx) {
        return Some(session.read(cx).kernel_specification.clone());
    }
    let editor_entity = editor.upgrade()?;
    let language = language_at_cursor(&editor_entity, cx)?;
    let worktree_id = worktree_id_for_editor(editor, cx)?;
    let snapshot = buffer_snapshot(&editor_entity, cx)?;
    if let Some(kernelspec) = document_kernelspec(&snapshot, worktree_id, &language, cx).ok()? {
        return Some(kernelspec);
    }
    ReplStore::global(cx)
        .read(cx)
        .selected_kernel(worktree_id, Some(&language))
        .cloned()
}

/// The session that session commands act on: the one running the code at the cursor, or the
/// most recently used one when the cursor is in prose.
///
/// There is none for a block that no session runs, so that interrupting or restarting from
/// it can't hit another language's kernel.
fn current_session(editor: &WeakEntity<Editor>, cx: &mut App) -> Option<Entity<Session>> {
    let editor = editor.upgrade()?;
    let editor_id = editor.entity_id();
    let store = ReplStore::global(cx);
    store.read(cx).latest_session(editor_id)?;

    let snapshot = buffer_snapshot(&editor, cx)?;
    let language = language_at_cursor(&editor, cx);
    let session = language.as_ref().and_then(|language| {
        store
            .read(cx)
            .session_for_language(editor_id, language, cx)
            .cloned()
    });
    if session.is_some() {
        return session;
    }

    if is_document(&snapshot) {
        let row = cursor_position(&editor, cx).row;
        if language.is_some() || is_in_fenced_block(&snapshot, row) {
            return None;
        }
    }
    store.read(cx).latest_session(editor_id).cloned()
}

fn cursor_position(editor: &Entity<Editor>, cx: &mut App) -> Point {
    editor.update(cx, |editor, cx| {
        editor
            .selections
            .newest::<Point>(&editor.display_snapshot(cx))
            .head()
    })
}

fn editor_sessions(editor: &WeakEntity<Editor>, cx: &mut App) -> Vec<Entity<Session>> {
    ReplStore::global(cx)
        .read(cx)
        .editor_sessions(editor.entity_id())
        .cloned()
        .collect()
}

pub fn clear_outputs(editor: WeakEntity<Editor>, cx: &mut App) {
    for session in editor_sessions(&editor, cx) {
        session.update(cx, |session, cx| {
            session.clear_outputs(cx);
            cx.notify();
        });
    }
}

pub fn clear_current_output(editor: WeakEntity<Editor>, cx: &mut App) {
    let Some(editor_entity) = editor.upgrade() else {
        return;
    };

    let position = editor_entity.read(cx).selections.newest_anchor().head();

    for session in editor_sessions(&editor, cx) {
        session.update(cx, |session, cx| {
            session.clear_output_at_position(position, cx);
        });
    }
}

pub fn interrupt(editor: WeakEntity<Editor>, cx: &mut App) {
    let Some(session) = current_session(&editor, cx) else {
        return;
    };

    session.update(cx, |session, cx| {
        session.interrupt(cx);
        cx.notify();
    });
}

pub fn shutdown(editor: WeakEntity<Editor>, window: &mut Window, cx: &mut App) {
    let Some(session) = current_session(&editor, cx) else {
        return;
    };

    session.update(cx, |session, cx| {
        session.shutdown(window, cx);
    });
}

pub fn restart(editor: WeakEntity<Editor>, window: &mut Window, cx: &mut App) {
    let Some(session) = current_session(&editor, cx) else {
        return;
    };

    session.update(cx, |session, cx| {
        session.restart(window, cx);
    });
}

pub fn setup_editor_session_actions(editor: &mut Editor, editor_handle: WeakEntity<Editor>) {
    editor
        .register_action({
            let editor_handle = editor_handle.clone();
            move |_: &ClearOutputs, _, cx| {
                if !JupyterSettings::enabled(cx) {
                    return;
                }

                crate::clear_outputs(editor_handle.clone(), cx);
            }
        })
        .detach();

    editor
        .register_action({
            let editor_handle = editor_handle.clone();
            move |_: &ClearCurrentOutput, _, cx| {
                if !JupyterSettings::enabled(cx) {
                    return;
                }

                crate::clear_current_output(editor_handle.clone(), cx);
            }
        })
        .detach();

    editor
        .register_action({
            let editor_handle = editor_handle.clone();
            move |_: &Interrupt, _, cx| {
                if !JupyterSettings::enabled(cx) {
                    return;
                }

                crate::interrupt(editor_handle.clone(), cx);
            }
        })
        .detach();

    editor
        .register_action({
            let editor_handle = editor_handle.clone();
            move |_: &Shutdown, window, cx| {
                if !JupyterSettings::enabled(cx) {
                    return;
                }

                crate::shutdown(editor_handle.clone(), window, cx);
            }
        })
        .detach();

    editor
        .register_action({
            let editor_handle = editor_handle;
            move |_: &Restart, window, cx| {
                if !JupyterSettings::enabled(cx) {
                    return;
                }

                crate::restart(editor_handle.clone(), window, cx);
            }
        })
        .detach();
}

fn cell_range(buffer: &BufferSnapshot, start_row: u32, end_row: u32) -> Range<Point> {
    let mut snippet_end_row = end_row;
    while buffer.is_line_blank(snippet_end_row) && snippet_end_row > start_row {
        snippet_end_row -= 1;
    }
    Point::new(start_row, 0)..Point::new(snippet_end_row, buffer.line_len(snippet_end_row))
}

// Returns the ranges of the snippets in the buffer and the next point for moving the cursor to
fn jupytext_cells(
    buffer: &BufferSnapshot,
    range: Range<Point>,
) -> (Vec<Range<Point>>, Option<Point>) {
    let mut current_row = range.start.row;

    let Some(language) = buffer.language() else {
        return (Vec::new(), None);
    };

    let default_scope = language.default_scope();
    let comment_prefixes = default_scope.line_comment_prefixes();
    if comment_prefixes.is_empty() {
        return (Vec::new(), None);
    }

    let jupytext_prefixes = comment_prefixes
        .iter()
        .map(|comment_prefix| format!("{comment_prefix}%%"))
        .collect::<Vec<_>>();

    let mut snippet_start_row = None;
    loop {
        if jupytext_prefixes
            .iter()
            .any(|prefix| buffer.contains_str_at(Point::new(current_row, 0), prefix))
        {
            snippet_start_row = Some(current_row);
            break;
        } else if current_row > 0 {
            current_row -= 1;
        } else {
            break;
        }
    }

    let mut snippets = Vec::new();
    if let Some(mut snippet_start_row) = snippet_start_row {
        for current_row in range.start.row + 1..=buffer.max_point().row {
            if jupytext_prefixes
                .iter()
                .any(|prefix| buffer.contains_str_at(Point::new(current_row, 0), prefix))
            {
                snippets.push(cell_range(buffer, snippet_start_row, current_row - 1));

                if current_row <= range.end.row {
                    snippet_start_row = current_row;
                } else {
                    // Return our snippets as well as the next point for moving the cursor to
                    return (snippets, Some(Point::new(current_row, 0)));
                }
            }
        }

        // Go to the end of the buffer (no more jupytext cells found)
        snippets.push(cell_range(
            buffer,
            snippet_start_row,
            buffer.max_point().row,
        ));
    }

    (snippets, None)
}

fn runnable_ranges(
    buffer: &BufferSnapshot,
    range: Range<Point>,
    cx: &mut App,
) -> (Vec<Range<Point>>, Option<Point>) {
    if is_document(buffer) {
        return (markdown_code_blocks(buffer, range, cx), None);
    }

    let (jupytext_snippets, next_cursor) = jupytext_cells(buffer, range.clone());
    if !jupytext_snippets.is_empty() {
        return (jupytext_snippets, next_cursor);
    }

    let snippet_range = cell_range(buffer, range.start.row, range.end.row);

    // Check if the snippet range is entirely blank, if so, skip forward to find code
    let is_blank =
        (snippet_range.start.row..=snippet_range.end.row).all(|row| buffer.is_line_blank(row));

    if is_blank {
        // Search forward for the next non-blank line
        let max_row = buffer.max_point().row;
        let mut next_row = snippet_range.end.row + 1;
        while next_row <= max_row && buffer.is_line_blank(next_row) {
            next_row += 1;
        }

        if next_row <= max_row {
            // Found a non-blank line, find the extent of this cell
            let next_snippet_range = cell_range(buffer, next_row, next_row);
            let start_language = buffer.language_at(next_snippet_range.start);
            let end_language = buffer.language_at(next_snippet_range.end);

            if start_language
                .zip(end_language)
                .is_some_and(|(start, end)| start == end)
            {
                return (vec![next_snippet_range], None);
            }
        }

        return (Vec::new(), None);
    }

    let start_language = buffer.language_at(snippet_range.start);
    let end_language = buffer.language_at(snippet_range.end);

    if start_language
        .zip(end_language)
        .is_some_and(|(start, end)| start == end)
    {
        (vec![snippet_range], None)
    } else {
        (Vec::new(), None)
    }
}

/// The ranges of embedded content that `range` touches, in order.
fn injected_ranges(buffer: &BufferSnapshot, range: Range<Point>) -> Vec<Range<usize>> {
    let mut content_ranges = buffer
        .injections_intersecting_range(range.clone())
        .map(|(content_range, _)| content_range)
        .filter(|content_range| {
            // Tree-sitter treats an empty range at the start of the buffer as unbounded,
            // which would run every block in the file. The fences count as part of their
            // block.
            let start = buffer.offset_to_point(content_range.start);
            let end = buffer.offset_to_point(content_range.end);
            range.end.row >= start.row.saturating_sub(1) && range.start.row <= end.row
        })
        .collect::<Vec<_>>();
    content_ranges.sort_by_key(|range| (range.start, std::cmp::Reverse(range.end)));
    content_ranges
}

// We allow markdown code blocks to end in a trailing newline in order to render the output
// below the final code fence. This is different than our behavior for selections and Jupytext cells.
fn markdown_code_blocks(
    buffer: &BufferSnapshot,
    range: Range<Point>,
    cx: &mut App,
) -> Vec<Range<Point>> {
    let is_quarto = is_quarto(buffer.language(), buffer.file());
    let mut code_blocks: Vec<Range<usize>> = Vec::new();
    for content_range in injected_ranges(buffer, range) {
        let start = buffer.offset_to_point(content_range.start);
        if kernel_language_at(buffer, start, cx).is_none()
            || (is_quarto && !is_executable_cell(buffer, start.row))
        {
            continue;
        }
        // Quarto grammars come from extensions, whose injection queries can match the same
        // block more than once or match it line by line. Each block must only run once.
        match code_blocks.last_mut() {
            Some(previous) if content_range.start <= previous.end => {
                previous.end = previous.end.max(content_range.end);
            }
            _ => code_blocks.push(content_range),
        }
    }

    code_blocks
        .into_iter()
        .map(|block| buffer.offset_to_point(block.start)..buffer.offset_to_point(block.end))
        .collect()
}

/// Whether this is a prose document whose code lives in fenced blocks.
fn is_document(buffer: &BufferSnapshot) -> bool {
    buffer
        .language()
        .is_some_and(|language| language.name() == "Markdown" || language.name() == "Quarto")
}

/// The language whose kernel runs the code at `position`.
///
/// This is the outermost supported language, because code can itself contain other
/// languages: a cell may start with a comment or hold a SQL string.
fn kernel_language_at(
    buffer: &BufferSnapshot,
    position: Point,
    cx: &mut App,
) -> Option<Arc<Language>> {
    let worktree_id = buffer.file().map(|file| file.worktree_id(cx));
    let document_language = is_document(buffer)
        .then(|| buffer.language().map(|language| language.name()))
        .flatten();
    languages_at(buffer, position.to_offset(buffer))
        .into_iter()
        .find(|language| {
            Some(language.name()) != document_language
                && language_supported(language, worktree_id, cx)
        })
}

/// Every language active at `offset`, outermost first.
fn languages_at(buffer: &BufferSnapshot, offset: usize) -> Vec<Arc<Language>> {
    let mut languages = buffer
        .syntax_layers_for_range(offset..offset, false)
        .filter(|layer| {
            layer.included_sub_ranges.is_none_or(|ranges| {
                ranges.iter().any(|range| {
                    range.start.to_offset(buffer) <= offset && offset < range.end.to_offset(buffer)
                })
            })
        })
        .map(|layer| layer.language.clone())
        .collect::<Vec<_>>();
    if languages.is_empty() {
        languages.extend(buffer.language().cloned());
    }
    languages
}

fn language_at_cursor(editor: &Entity<Editor>, cx: &mut App) -> Option<Arc<Language>> {
    let snapshot = buffer_snapshot(editor, cx)?;
    let head = cursor_position(editor, cx);
    if is_document(&snapshot) {
        let block = markdown_code_blocks(&snapshot, head..head, cx)
            .into_iter()
            .next()?;
        kernel_language_at(&snapshot, block.start, cx)
    } else {
        kernel_language_at(&snapshot, head, cx)
    }
}

fn buffer_snapshot(editor: &Entity<Editor>, cx: &App) -> Option<BufferSnapshot> {
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    Some(buffer.read(cx).snapshot())
}

fn language_supported(
    language: &Arc<Language>,
    worktree_id: Option<WorktreeId>,
    cx: &mut App,
) -> bool {
    let store = ReplStore::global(cx);
    let store = store.read(cx);

    store
        .pure_jupyter_kernel_specifications()
        .any(|spec| language.matches_kernel_language(spec.language().as_ref()))
        || worktree_id.is_some_and(|worktree_id| {
            store
                .active_kernelspec(worktree_id, Some(language.clone()), cx)
                .is_some()
        })
}

fn get_language(editor: WeakEntity<Editor>, cx: &mut App) -> Option<Arc<Language>> {
    editor
        .update(cx, |editor, cx| {
            let display_snapshot = editor.display_snapshot(cx);
            let selection = editor
                .selections
                .newest::<MultiBufferOffset>(&display_snapshot);
            display_snapshot
                .buffer_snapshot()
                .language_at(selection.head())
                .cloned()
        })
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::App;
    use indoc::indoc;
    use language::{Buffer, Language, LanguageConfig, LanguageRegistry};

    #[gpui::test]
    fn test_snippet_ranges(cx: &mut App) {
        // Create a test language
        let test_language = Arc::new(Language::new(
            LanguageConfig {
                name: "TestLang".into(),
                line_comments: vec!["# ".into()],
                ..Default::default()
            },
            None,
        ));

        let buffer = cx.new(|cx| {
            Buffer::local(
                indoc! { r#"
                    print(1 + 1)
                    print(2 + 2)

                    print(4 + 4)


                "# },
                cx,
            )
            .with_language(test_language, cx)
        });
        let snapshot = buffer.read(cx).snapshot();

        // Single-point selection
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(0, 4)..Point::new(0, 4), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(snippets, vec!["print(1 + 1)"]);

        // Multi-line selection
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(0, 5)..Point::new(2, 0), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(
            snippets,
            vec![indoc! { r#"
                print(1 + 1)
                print(2 + 2)"# }]
        );

        // Trimming multiple trailing blank lines
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(0, 5)..Point::new(5, 0), cx);

        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(
            snippets,
            vec![indoc! { r#"
                print(1 + 1)
                print(2 + 2)

                print(4 + 4)"# }]
        );
    }

    #[gpui::test]
    fn test_jupytext_snippet_ranges(cx: &mut App) {
        // Create a test language
        let test_language = Arc::new(Language::new(
            LanguageConfig {
                name: "TestLang".into(),
                line_comments: vec!["# ".into()],
                ..Default::default()
            },
            None,
        ));

        let buffer = cx.new(|cx| {
            Buffer::local(
                indoc! { r#"
                    # Hello!
                    # %% [markdown]
                    # This is some arithmetic
                    print(1 + 1)
                    print(2 + 2)

                    # %%
                    print(3 + 3)
                    print(4 + 4)

                    print(5 + 5)



                "# },
                cx,
            )
            .with_language(test_language, cx)
        });
        let snapshot = buffer.read(cx).snapshot();

        // Jupytext snippet surrounding an empty selection
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(2, 5)..Point::new(2, 5), cx);

        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(
            snippets,
            vec![indoc! { r#"
                # %% [markdown]
                # This is some arithmetic
                print(1 + 1)
                print(2 + 2)"# }]
        );

        // Jupytext snippets intersecting a non-empty selection
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(2, 5)..Point::new(6, 2), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(
            snippets,
            vec![
                indoc! { r#"
                    # %% [markdown]
                    # This is some arithmetic
                    print(1 + 1)
                    print(2 + 2)"#
                },
                indoc! { r#"
                    # %%
                    print(3 + 3)
                    print(4 + 4)

                    print(5 + 5)"#
                }
            ]
        );
    }

    #[gpui::test]
    fn test_markdown_code_blocks(cx: &mut App) {
        use crate::kernels::LocalKernelSpecification;
        use jupyter_protocol::JupyterKernelspec;

        // Initialize settings
        settings::init(cx);
        editor::init(cx);

        // Initialize the ReplStore with a fake filesystem
        let fs = project::RealFs::new(None, cx.background_executor().clone());
        ReplStore::init(fs, cx);

        // Add mock kernel specifications for TypeScript and Python
        let store = ReplStore::global(cx);
        store.update(cx, |store, cx| {
            let typescript_spec = KernelSpecification::Jupyter(LocalKernelSpecification {
                name: "typescript".into(),
                kernelspec: JupyterKernelspec {
                    argv: vec![],
                    display_name: "TypeScript".into(),
                    language: "typescript".into(),
                    interrupt_mode: None,
                    metadata: None,
                    env: None,
                },
                path: std::path::PathBuf::new(),
            });

            let python_spec = KernelSpecification::Jupyter(LocalKernelSpecification {
                name: "python".into(),
                kernelspec: JupyterKernelspec {
                    argv: vec![],
                    display_name: "Python".into(),
                    language: "python".into(),
                    interrupt_mode: None,
                    metadata: None,
                    env: None,
                },
                path: std::path::PathBuf::new(),
            });

            store.set_kernel_specs_for_testing(vec![typescript_spec, python_spec], cx);
        });

        let markdown = languages::language("markdown", tree_sitter_md::LANGUAGE.into());
        let typescript = languages::language(
            "typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        );
        let python = languages::language("python", tree_sitter_python::LANGUAGE.into());
        let language_registry = Arc::new(LanguageRegistry::new(cx.background_executor().clone()));
        language_registry.add(markdown.clone());
        language_registry.add(typescript);
        language_registry.add(python);

        // Two code blocks intersecting with selection
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(
                indoc! { r#"
                    Hey this is Markdown!

                    ```typescript
                    let foo = 999;
                    console.log(foo + 1999);
                    ```

                    ```typescript
                    console.log("foo")
                    ```
                    "#
                },
                cx,
            );
            buffer.set_language_registry(language_registry.clone());
            buffer.set_language(Some(markdown.clone()), cx);
            buffer
        });
        let snapshot = buffer.read(cx).snapshot();

        let (snippets, _) = runnable_ranges(&snapshot, Point::new(3, 5)..Point::new(8, 5), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();

        assert_eq!(
            snippets,
            vec![
                indoc! { r#"
                    let foo = 999;
                    console.log(foo + 1999);
                    "#
                },
                "console.log(\"foo\")\n"
            ]
        );

        // Three code blocks intersecting with selection
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(
                indoc! { r#"
                    Hey this is Markdown!

                    ```typescript
                    let foo = 999;
                    console.log(foo + 1999);
                    ```

                    ```ts
                    console.log("foo")
                    ```

                    ```typescript
                    console.log("another code block")
                    ```
                "# },
                cx,
            );
            buffer.set_language_registry(language_registry.clone());
            buffer.set_language(Some(markdown.clone()), cx);
            buffer
        });
        let snapshot = buffer.read(cx).snapshot();

        let (snippets, _) = runnable_ranges(&snapshot, Point::new(3, 5)..Point::new(12, 5), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();

        assert_eq!(
            snippets,
            vec![
                indoc! { r#"
                    let foo = 999;
                    console.log(foo + 1999);
                    "#
                },
                "console.log(\"foo\")\n",
                "console.log(\"another code block\")\n",
            ]
        );

        // Python code block
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(
                indoc! { r#"
                    Hey this is Markdown!

                    ```python
                    print("hello there")
                    print("hello there")
                    print("hello there")
                    ```
                "# },
                cx,
            );
            buffer.set_language_registry(language_registry.clone());
            buffer.set_language(Some(markdown.clone()), cx);
            buffer
        });
        let snapshot = buffer.read(cx).snapshot();

        let (snippets, _) = runnable_ranges(&snapshot, Point::new(4, 5)..Point::new(5, 5), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();

        assert_eq!(
            snippets,
            vec![indoc! { r#"
                print("hello there")
                print("hello there")
                print("hello there")
                "#
            },]
        );
    }

    #[gpui::test]
    fn test_quarto_code_cells(cx: &mut App) {
        use crate::kernels::LocalKernelSpecification;
        use jupyter_protocol::JupyterKernelspec;

        settings::init(cx);
        editor::init(cx);
        let fs = project::RealFs::new(None, cx.background_executor().clone());
        ReplStore::init(fs, cx);
        ReplStore::global(cx).update(cx, |store, cx| {
            let python_spec = KernelSpecification::Jupyter(LocalKernelSpecification {
                name: "python".into(),
                kernelspec: JupyterKernelspec {
                    argv: vec![],
                    display_name: "Python".into(),
                    language: "python".into(),
                    interrupt_mode: None,
                    metadata: None,
                    env: None,
                },
                path: std::path::PathBuf::new(),
            });
            store.set_kernel_specs_for_testing(vec![python_spec], cx);
        });

        let markdown = languages::language("markdown", tree_sitter_md::LANGUAGE.into());
        let python = languages::language("python", tree_sitter_python::LANGUAGE.into());
        // Both patterns match a `{python}` cell, as in the published Quarto extension.
        let quarto = Arc::new(
            Language::new(
                LanguageConfig {
                    name: "Quarto".into(),
                    matcher: language::LanguageMatcher {
                        path_suffixes: vec!["qmd".into()],
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                Some(tree_sitter_md::LANGUAGE.into()),
            )
            .with_injection_query(
                r#"
                (fenced_code_block
                  (info_string (language) @injection.language)
                  (code_fence_content) @injection.content)

                ((fenced_code_block
                  (info_string) @_lang
                  (code_fence_content) @injection.content)
                  (#match? @_lang "^\\{python\\}")
                  (#set! injection.language "python"))
                "#,
            )
            .unwrap(),
        );

        let language_registry = Arc::new(LanguageRegistry::new(cx.background_executor().clone()));
        language_registry.add(python);
        language_registry.add(markdown.clone());
        let qmd_path = std::path::Path::new("report.qmd");
        assert_eq!(
            language_registry.language_for_file_path(qmd_path),
            Some(markdown.id())
        );
        language_registry.add(quarto.clone());
        assert_eq!(
            language_registry.language_for_file_path(qmd_path),
            Some(quarto.id())
        );

        for language in [markdown, quarto] {
            let buffer = cx.new(|cx| {
                let mut buffer = Buffer::local(
                    indoc! { r#"
                        ---
                        title: Report
                        ---

                        Some prose.

                        ```{python}
                        #| label: setup
                        x = 1

                        print(x)
                        ```

                        More prose.

                        ```{python}
                        print(x + 1)
                        ```
                        "#
                    },
                    cx,
                );
                buffer.set_language_registry(language_registry.clone());
                buffer.set_language(Some(language.clone()), cx);
                buffer
            });
            let snapshot = buffer.read(cx).snapshot();
            let mut snippets_in = |range: Range<Point>| {
                runnable_ranges(&snapshot, range, cx)
                    .0
                    .into_iter()
                    .map(|range| snapshot.text_for_range(range).collect::<String>())
                    .collect::<Vec<_>>()
            };

            let first_cell = "#| label: setup\nx = 1\n\nprint(x)\n";
            let second_cell = "print(x + 1)\n";
            assert_eq!(
                snippets_in(Point::new(8, 0)..Point::new(8, 0)),
                vec![first_cell],
                "cursor in a cell, language {}",
                language.name()
            );
            assert_eq!(
                snippets_in(Point::new(8, 0)..Point::new(16, 0)),
                vec![first_cell, second_cell],
                "selection across cells, language {}",
                language.name()
            );
            assert!(snippets_in(Point::new(4, 0)..Point::new(4, 0)).is_empty());
        }
    }

    #[gpui::test]
    fn test_skip_blank_lines_to_next_cell(cx: &mut App) {
        let test_language = Arc::new(Language::new(
            LanguageConfig {
                name: "TestLang".into(),
                line_comments: vec!["# ".into()],
                ..Default::default()
            },
            None,
        ));

        let buffer = cx.new(|cx| {
            Buffer::local(
                indoc! { r#"
                    print(1 + 1)

                    print(2 + 2)
                "# },
                cx,
            )
            .with_language(test_language.clone(), cx)
        });
        let snapshot = buffer.read(cx).snapshot();

        // Selection on blank line should skip to next non-blank cell
        let (snippets, _) = runnable_ranges(&snapshot, Point::new(1, 0)..Point::new(1, 0), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(snippets, vec!["print(2 + 2)"]);

        // Multiple blank lines should also skip forward
        let buffer = cx.new(|cx| {
            Buffer::local(
                indoc! { r#"
                    print(1 + 1)



                    print(2 + 2)
                "# },
                cx,
            )
            .with_language(test_language.clone(), cx)
        });
        let snapshot = buffer.read(cx).snapshot();

        let (snippets, _) = runnable_ranges(&snapshot, Point::new(2, 0)..Point::new(2, 0), cx);
        let snippets = snippets
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(snippets, vec!["print(2 + 2)"]);

        // Blank lines at end of file should return nothing
        let buffer = cx.new(|cx| {
            Buffer::local(
                indoc! { r#"
                    print(1 + 1)

                "# },
                cx,
            )
            .with_language(test_language, cx)
        });
        let snapshot = buffer.read(cx).snapshot();

        let (snippets, _) = runnable_ranges(&snapshot, Point::new(1, 0)..Point::new(1, 0), cx);
        assert!(snippets.is_empty());
    }

    fn kernelspec(name: &str, language: &str) -> KernelSpecification {
        KernelSpecification::Jupyter(crate::kernels::LocalKernelSpecification {
            name: name.into(),
            kernelspec: jupyter_protocol::JupyterKernelspec {
                argv: vec![
                    "/nonexistent/interpreter".into(),
                    "{connection_file}".into(),
                ],
                display_name: name.into(),
                language: language.into(),
                interrupt_mode: None,
                metadata: None,
                env: None,
            },
            path: std::path::PathBuf::from(format!("/kernels/{name}")),
        })
    }

    fn python_like_language(name: &'static str) -> Arc<Language> {
        Arc::new(
            Language::new(
                LanguageConfig {
                    name: name.into(),
                    line_comments: vec!["# ".into()],
                    ..Default::default()
                },
                Some(tree_sitter_python::LANGUAGE.into()),
            )
            .with_injection_query(
                r#"((comment) @injection.content (#set! injection.language "comment"))"#,
            )
            .unwrap(),
        )
    }

    async fn open_document<'a>(
        path: &str,
        text: &str,
        kernels: Vec<KernelSpecification>,
        cx: &'a mut gpui::TestAppContext,
    ) -> (Entity<Editor>, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| {
            settings::init(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = project::FakeFs::new(cx.executor());
        fs.insert_tree("/project", serde_json::json!({ path: text }))
            .await;
        let project = project::Project::test(fs.clone(), ["/project".as_ref()], cx).await;
        project.read_with(cx, |project, _| {
            let languages = project.languages();
            languages.add(languages::language(
                "markdown",
                tree_sitter_md::LANGUAGE.into(),
            ));
            languages.add(python_like_language("Python"));
            languages.add(python_like_language("R"));
            // Installed as an extension by many people, and matches a cell's first line when
            // it holds a `#| label` option.
            languages.add(Arc::new(Language::new(
                LanguageConfig {
                    name: "Comment".into(),
                    ..Default::default()
                },
                Some(tree_sitter_python::LANGUAGE.into()),
            )));
        });
        cx.update(|cx| {
            ReplStore::init(fs, cx);
            ReplStore::global(cx).update(cx, |store, cx| {
                store.disable_discovery();
                store.set_kernel_specs_for_testing(kernels, cx);
            });
        });

        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let worktree_id = project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                let path = util::rel_path::rel_path(path);
                workspace.open_path((worktree_id, path), None, true, window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        cx.run_until_parked();
        (editor, cx)
    }

    fn select(editor: &Entity<Editor>, range: Range<Point>, cx: &mut gpui::VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([range]);
            });
        });
    }

    fn run_at(
        editor: &Entity<Editor>,
        range: Range<Point>,
        cx: &mut gpui::VisualTestContext,
    ) -> Result<()> {
        select(editor, range, cx);
        cx.update(|window, cx| run(editor.downgrade(), false, window, cx))
    }

    fn sessions(
        editor: &Entity<Editor>,
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<(gpui::EntityId, String)> {
        cx.update(|_, cx| {
            editor_sessions(&editor.downgrade(), cx)
                .into_iter()
                .map(|session| {
                    let name = session.read(cx).kernel_specification.name().to_string();
                    (session.entity_id(), name)
                })
                .collect()
        })
    }

    fn session_names(editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        sessions(editor, cx)
            .into_iter()
            .map(|(_, name)| name)
            .collect()
    }

    fn toolbar(editor: &Entity<Editor>, row: u32, cx: &mut gpui::VisualTestContext) -> String {
        select(editor, Point::new(row, 0)..Point::new(row, 0), cx);
        cx.update(|_, cx| match session(editor.downgrade(), cx) {
            SessionSupport::ActiveSession(session) => {
                format!("active {}", session.read(cx).kernel_specification.name())
            }
            SessionSupport::Inactive(kernelspec) => format!("inactive {}", kernelspec.name()),
            SessionSupport::RequiresSetup(language) => format!("setup {language}"),
            SessionSupport::Unsupported => "unsupported".into(),
        })
    }

    const MIXED_DOCUMENT: &str = indoc! { r#"
        prose

        ```{python}
        #| label: setup
        x = 1
        ```

        ```{r}
        #| label: plot
        y = 2
        ```

        ```python
        shown = True
        ```
    "# };

    #[gpui::test]
    async fn test_each_language_gets_its_own_session(cx: &mut gpui::TestAppContext) {
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("report.qmd", MIXED_DOCUMENT, kernels, cx).await;

        assert_eq!(toolbar(&editor, 4, cx), "inactive py");
        assert_eq!(toolbar(&editor, 9, cx), "inactive ir");

        run_at(&editor, Point::new(4, 0)..Point::new(4, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["py"]);
        assert_eq!(toolbar(&editor, 9, cx), "inactive ir");

        run_at(&editor, Point::new(9, 0)..Point::new(9, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["py", "ir"]);
        assert_eq!(toolbar(&editor, 4, cx), "active py");
        assert_eq!(toolbar(&editor, 9, cx), "active ir");
        assert_eq!(toolbar(&editor, 0, cx), "active ir");

        // Rerunning reuses the session, and prose follows the most recent run.
        let before = sessions(&editor, cx);
        run_at(&editor, Point::new(4, 0)..Point::new(4, 0), cx).unwrap();
        let mut after = sessions(&editor, cx);
        after.reverse();
        assert_eq!(before, after);
        assert_eq!(toolbar(&editor, 0, cx), "active py");

        // Shutting down from an R cell leaves Python alone.
        select(&editor, Point::new(9, 0)..Point::new(9, 0), cx);
        cx.update(|window, cx| shutdown(editor.downgrade(), window, cx));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(session_names(&editor, cx), ["py"]);
    }

    #[gpui::test]
    async fn test_selection_runs_executable_cells_only(cx: &mut gpui::TestAppContext) {
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("report.qmd", MIXED_DOCUMENT, kernels, cx).await;

        for row in [0, 13] {
            run_at(&editor, Point::new(row, 0)..Point::new(row, 0), cx).unwrap();
            assert!(session_names(&editor, cx).is_empty(), "row {row}");
        }

        let snapshot = cx
            .update(|_, cx| buffer_snapshot(&editor, cx))
            .expect("document should be a single buffer");
        let ranges = cx
            .update(|_, cx| runnable_ranges(&snapshot, Point::zero()..snapshot.max_point(), cx).0);
        let cells = ranges
            .into_iter()
            .map(|range| snapshot.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(
            cells,
            ["#| label: setup\nx = 1\n", "#| label: plot\ny = 2\n"]
        );

        run_at(&editor, Point::zero()..snapshot.max_point(), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["py", "ir"]);
    }

    #[gpui::test]
    async fn test_markdown_still_runs_plain_blocks(cx: &mut gpui::TestAppContext) {
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("notes.md", MIXED_DOCUMENT, kernels, cx).await;
        run_at(&editor, Point::zero()..Point::zero(), cx).unwrap();
        assert!(session_names(&editor, cx).is_empty());
        run_at(&editor, Point::new(13, 0)..Point::new(13, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["py"]);
    }

    #[gpui::test]
    async fn test_choosing_a_kernel_only_affects_its_language(cx: &mut gpui::TestAppContext) {
        let kernels = vec![
            kernelspec("py", "python"),
            kernelspec("ir", "R"),
            kernelspec("other-ir", "R"),
        ];
        let other_r = kernels[2].clone();
        let (editor, cx) = open_document("report.qmd", MIXED_DOCUMENT, kernels, cx).await;
        run_at(&editor, Point::new(4, 0)..Point::new(4, 0), cx).unwrap();
        run_at(&editor, Point::new(9, 0)..Point::new(9, 0), cx).unwrap();

        // Picked while the cursor is in a Python cell.
        select(&editor, Point::new(4, 0)..Point::new(4, 0), cx);
        cx.update(|window, cx| {
            assign_kernelspec(other_r.clone(), editor.downgrade(), window, cx).unwrap();
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();

        assert_eq!(session_names(&editor, cx), ["py", "other-ir"]);
        assert_eq!(toolbar(&editor, 4, cx), "active py");
        assert_eq!(toolbar(&editor, 9, cx), "active other-ir");
        cx.update(|_, cx| {
            let editor = editor.downgrade();
            assert_eq!(selected_kernelspec(editor, cx), Some(other_r));
        });
    }

    #[gpui::test]
    async fn test_document_declares_its_kernel(cx: &mut gpui::TestAppContext) {
        let text = format!("---\njupyter: analysis\n---\n{MIXED_DOCUMENT}");
        let kernels = vec![
            kernelspec("py", "python"),
            kernelspec("analysis", "python"),
            kernelspec("ir", "R"),
        ];
        let (editor, cx) = open_document("report.qmd", &text, kernels, cx).await;
        assert_eq!(toolbar(&editor, 7, cx), "inactive analysis");
        assert_eq!(toolbar(&editor, 12, cx), "inactive ir");
        run_at(&editor, Point::new(7, 0)..Point::new(7, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["analysis"]);
    }

    #[gpui::test]
    async fn test_missing_declared_kernel_is_reported(cx: &mut gpui::TestAppContext) {
        let text = format!("---\njupyter: analysis\n---\n{MIXED_DOCUMENT}");
        let kernels = vec![kernelspec("py", "python")];
        let (editor, cx) = open_document("report.qmd", &text, kernels, cx).await;
        assert_eq!(toolbar(&editor, 7, cx), "setup Python");
        let error = run_at(&editor, Point::new(7, 0)..Point::new(7, 0), cx).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("\"analysis\", which isn't installed")
        );
        assert!(session_names(&editor, cx).is_empty());
    }

    fn unrunnable_at(
        editor: &Entity<Editor>,
        rows: Range<u32>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<UnrunnableCell> {
        cx.update(|_, cx| {
            let snapshot = buffer_snapshot(editor, cx).unwrap();
            let range = Point::new(rows.start, 0)..Point::new(rows.end, 0);
            unrunnable_cells(&snapshot, range, cx).into_iter().next()
        })
    }

    #[gpui::test]
    async fn test_cells_that_need_something_installed(cx: &mut gpui::TestAppContext) {
        let text = indoc! { r#"
            prose

            ```{r}
            y = 2
            ```

            ```{julia}
            z = 3
            ```

            ```{python}
            x = 1
            ```

            ```{mermaid}
            graph
            ```

            ```julia
            shown = 1
            ```
        "# };
        // R's language is loaded but has no kernel, and Julia's language is missing.
        let kernels = vec![kernelspec("py", "python")];
        let (editor, cx) = open_document("report.qmd", text, kernels, cx).await;
        let needs_julia = UnrunnableCell::NeedsExtension {
            language: "Julia",
            extension_id: "julia",
        };

        assert_eq!(
            unrunnable_at(&editor, 3..3, cx),
            Some(UnrunnableCell::NeedsKernel { language: "R" })
        );
        assert_eq!(unrunnable_at(&editor, 7..7, cx), Some(needs_julia));
        for (row, reason) in [
            (0, "prose"),
            (11, "runnable"),
            (15, "not a kernel language"),
            (19, "only displayed"),
        ] {
            assert_eq!(unrunnable_at(&editor, row..row, cx), None, "{reason}");
        }

        let notifications = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let workspace = editor.read(cx).workspace().unwrap();
                workspace.read(cx).notification_ids().len()
            })
        };
        run_at(&editor, Point::new(11, 0)..Point::new(11, 0), cx).unwrap();
        assert_eq!(notifications(cx), 0);
        run_at(&editor, Point::new(7, 0)..Point::new(7, 0), cx).unwrap();
        assert_eq!(notifications(cx), 1);

        // One cell that can't run doesn't stop the others.
        assert_eq!(session_names(&editor, cx), ["py"]);
        run_at(&editor, Point::new(7, 0)..Point::new(11, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["py"]);
    }

    fn settle(cx: &mut gpui::VisualTestContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_commands_ignore_cells_no_session_runs(cx: &mut gpui::TestAppContext) {
        let text = format!("{MIXED_DOCUMENT}\n```{{mermaid}}\ngraph\n```\n");
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("report.qmd", &text, kernels, cx).await;
        run_at(&editor, Point::new(4, 0)..Point::new(4, 0), cx).unwrap();
        assert_eq!(toolbar(&editor, 9, cx), "inactive ir");
        run_at(&editor, Point::new(9, 0)..Point::new(9, 0), cx).unwrap();
        let before = sessions(&editor, cx);

        // A display-only Python block and a diagram.
        for row in [13, 17] {
            assert_eq!(toolbar(&editor, row, cx), "unsupported", "row {row}");
            cx.update(|window, cx| {
                interrupt(editor.downgrade(), cx);
                restart(editor.downgrade(), window, cx);
                shutdown(editor.downgrade(), window, cx);
            });
            settle(cx);
            assert_eq!(sessions(&editor, cx), before, "row {row}");
        }
        assert_eq!(toolbar(&editor, 0, cx), "active ir");
    }

    #[gpui::test]
    async fn test_sessions_keep_their_own_outputs(cx: &mut gpui::TestAppContext) {
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("report.qmd", MIXED_DOCUMENT, kernels, cx).await;
        run_at(&editor, Point::new(4, 0)..Point::new(9, 0), cx).unwrap();
        let outputs = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                editor_sessions(&editor.downgrade(), cx)
                    .into_iter()
                    .map(|session| {
                        let session = session.read(cx);
                        let name = session.kernel_specification.name().to_string();
                        (name, session.output_count())
                    })
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(outputs(cx), [("py".into(), 1), ("ir".into(), 1)]);

        select(&editor, Point::new(9, 0)..Point::new(9, 0), cx);
        cx.update(|window, cx| restart(editor.downgrade(), window, cx));
        settle(cx);
        assert_eq!(outputs(cx), [("py".into(), 1), ("ir".into(), 0)]);

        cx.update(|_, cx| clear_outputs(editor.downgrade(), cx));
        assert_eq!(outputs(cx), [("py".into(), 0), ("ir".into(), 0)]);
    }

    #[gpui::test]
    async fn test_missing_declared_kernel_only_blocks_its_language(cx: &mut gpui::TestAppContext) {
        let text = format!("---\njupyter: analysis\n---\n{MIXED_DOCUMENT}");
        let kernels = vec![kernelspec("py", "python"), kernelspec("ir", "R")];
        let (editor, cx) = open_document("report.qmd", &text, kernels, cx).await;
        assert_eq!(toolbar(&editor, 12, cx), "inactive ir");

        // Python is reported, and the R cell after it still runs.
        let error = run_at(&editor, Point::new(7, 0)..Point::new(12, 0), cx).unwrap_err();
        assert!(error.to_string().contains("\"analysis\""));
        assert_eq!(session_names(&editor, cx), ["ir"]);
    }

    #[gpui::test]
    async fn test_chosen_kernel_overrides_the_declared_one(cx: &mut gpui::TestAppContext) {
        let text = format!("---\njupyter: analysis\n---\n{MIXED_DOCUMENT}");
        let kernels = vec![kernelspec("py", "python"), kernelspec("analysis", "python")];
        let chosen = kernels[0].clone();
        let (editor, cx) = open_document("report.qmd", &text, kernels, cx).await;
        assert_eq!(toolbar(&editor, 7, cx), "inactive analysis");

        // Choosing a kernel in some other file leaves this one's declaration in charge.
        let worktree_id = cx
            .update(|_, cx| worktree_id_for_editor(editor.downgrade(), cx))
            .unwrap();
        cx.update(|_, cx| {
            ReplStore::global(cx).update(cx, |store, cx| {
                store.set_active_kernelspec(worktree_id, "Python".into(), chosen.clone(), cx);
            });
        });
        assert_eq!(toolbar(&editor, 7, cx), "inactive analysis");

        cx.update(|window, cx| {
            assign_kernelspec(chosen, editor.downgrade(), window, cx).unwrap();
        });
        assert_eq!(toolbar(&editor, 7, cx), "active py");
        cx.update(|window, cx| shutdown(editor.downgrade(), window, cx));
        settle(cx);
        assert_eq!(toolbar(&editor, 7, cx), "inactive py");

        // A new editor for the same file.
        let reopened = cx.update(|window, cx| {
            let buffer = editor.read(cx).buffer().read(cx).as_singleton().unwrap();
            let project = editor.read(cx).project().cloned();
            cx.new(|cx| Editor::for_buffer(buffer, project, window, cx))
        });
        assert_eq!(toolbar(&reopened, 7, cx), "inactive py");
    }

    fn notification_count(editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext) -> usize {
        cx.update(|_, cx| {
            let workspace = editor.read(cx).workspace().unwrap();
            workspace.read(cx).notification_ids().len()
        })
    }

    fn install_before_next_scan(
        kernels: Vec<KernelSpecification>,
        cx: &mut gpui::VisualTestContext,
    ) {
        cx.update(|_, cx| {
            ReplStore::global(cx).update(cx, |store, _| {
                store.set_kernelspecs_for_next_rescan(kernels);
            });
        });
    }

    #[gpui::test]
    async fn test_finds_kernels_installed_while_open(cx: &mut gpui::TestAppContext) {
        let python = kernelspec("py", "python");
        let kernels = vec![python.clone()];
        let (editor, cx) = open_document("report.qmd", MIXED_DOCUMENT, kernels, cx).await;

        // Still nothing for R: the scan happens, then the user is told.
        install_before_next_scan(vec![python.clone()], cx);
        run_at(&editor, Point::new(9, 0)..Point::new(9, 0), cx).unwrap();
        assert_eq!(notification_count(&editor, cx), 0);
        cx.run_until_parked();
        assert_eq!(notification_count(&editor, cx), 1);
        assert!(session_names(&editor, cx).is_empty());

        // The cell that was run is the one that runs, wherever the cursor goes meanwhile.
        install_before_next_scan(vec![python, kernelspec("ir", "R")], cx);
        run_at(&editor, Point::new(9, 0)..Point::new(9, 0), cx).unwrap();
        select(&editor, Point::new(4, 0)..Point::new(4, 0), cx);
        cx.run_until_parked();
        assert_eq!(session_names(&editor, cx), ["ir"]);

        // Code that has a kernel doesn't wait for a scan.
        install_before_next_scan(Vec::new(), cx);
        run_at(&editor, Point::new(4, 0)..Point::new(4, 0), cx).unwrap();
        assert_eq!(session_names(&editor, cx), ["ir", "py"]);
    }

    #[gpui::test]
    async fn test_finds_a_declared_kernel_installed_while_open(cx: &mut gpui::TestAppContext) {
        let text = format!("---\njupyter: analysis\n---\n{MIXED_DOCUMENT}");
        let python = kernelspec("py", "python");
        let (editor, cx) = open_document("report.qmd", &text, vec![python.clone()], cx).await;
        install_before_next_scan(vec![python, kernelspec("analysis", "python")], cx);
        run_at(&editor, Point::new(7, 0)..Point::new(7, 0), cx).unwrap();
        cx.run_until_parked();
        assert_eq!(session_names(&editor, cx), ["analysis"]);
        assert_eq!(notification_count(&editor, cx), 0);
    }
}
