use super::*;

impl LatheUiDelegate for LatheUi {
    fn set_status_text(
        &self,
        extension_id: Arc<str>,
        text: Option<String>,
        tooltip: Option<String>,
        cx: &mut AsyncApp,
    ) {
        let Some(status_texts) = self.status_texts.upgrade() else {
            return;
        };
        status_texts.update(cx, |status_texts, cx| {
            match text {
                Some(text) => {
                    status_texts.texts.insert(
                        extension_id,
                        StatusEntry::Text {
                            text: text.into(),
                            tooltip: tooltip.map(Into::into),
                        },
                    );
                }
                None => {
                    status_texts.texts.remove(&extension_id);
                }
            }
            cx.notify();
        });
    }

    fn show_notification(
        &self,
        extension_name: Arc<str>,
        level: NotificationLevel,
        message: String,
        cx: &mut AsyncApp,
    ) {
        cx.update(|cx| {
            let Some((_, workspace)) = active_workspace(cx) else {
                log::info!("{extension_name}: {message}");
                return;
            };
            let message = format!("{extension_name}: {message}");
            workspace.update(cx, |workspace, cx| match level {
                NotificationLevel::Info => {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::composite::<ExtensionNotification>(SharedString::from(
                                extension_name.to_string(),
                            )),
                            message,
                        )
                        .autohide(),
                        cx,
                    );
                }
                NotificationLevel::Warning | NotificationLevel::Error => {
                    workspace.show_notification(
                        NotificationId::composite::<ExtensionNotification>(SharedString::from(
                            extension_name.to_string(),
                        )),
                        cx,
                        |cx| cx.new(|cx| MessageNotification::new(message, cx)),
                    );
                }
            });
        });
    }

    fn prompt_input(
        &self,
        extension_name: Arc<str>,
        label: String,
        placeholder: Option<String>,
        cx: &mut AsyncApp,
    ) -> Result<oneshot::Receiver<Option<String>>> {
        let placeholder = placeholder.unwrap_or_else(|| label.clone());
        open_picker(
            ExtensionPromptDelegate::input(format!("{extension_name}: {placeholder}")),
            cx,
        )
    }

    fn update_view(
        &self,
        extension_id: Arc<str>,
        view_id: Arc<str>,
        view: LatheView,
        cx: &mut AsyncApp,
    ) {
        let Some(views) = self.views.upgrade() else {
            return;
        };
        views.update(cx, |views, cx| {
            views.set_view(extension_id, view_id, view);
            cx.notify();
        });
    }

    fn set_status_item(
        &self,
        extension_id: Arc<str>,
        item: Option<LatheStatusItem>,
        cx: &mut AsyncApp,
    ) {
        let Some(status_texts) = self.status_texts.upgrade() else {
            return;
        };
        status_texts.update(cx, |status_texts, cx| {
            match item {
                Some(item) => {
                    status_texts
                        .texts
                        .insert(extension_id, StatusEntry::Item(item));
                }
                None => {
                    status_texts.texts.remove(&extension_id);
                }
            }
            cx.notify();
        });
    }

    fn window_folders(&self, cx: &mut AsyncApp) -> Vec<String> {
        cx.update(|cx| {
            let Some((_, workspace)) = active_workspace(cx) else {
                return Vec::new();
            };
            let project = workspace.read(cx).project().read(cx);
            if !project.is_local() {
                return Vec::new();
            }
            project
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().into_owned())
                .collect()
        })
    }

    fn start_agent_thread(
        &self,
        extension_name: Arc<str>,
        title: String,
        prompt: String,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        cx.update(|cx| {
            let window = action_window(window, "start the agent thread in", cx)?;
            let action = zed_actions::agent::StartThreadWithChosenAgent {
                requested_by: extension_name.to_string().into(),
                title: title.into(),
                prompt,
            };
            window
                .update(cx, |multi_workspace, window, cx| {
                    // Checked here so the extension hears about it; the picker
                    // itself just declines to open.
                    let workspace = multi_workspace.workspace().read(cx);
                    anyhow::ensure!(
                        pr_ui::review_with_agent::is_available(workspace, cx),
                        "agents are turned off for this project"
                    );
                    window.dispatch_action(Box::new(action), cx);
                    Ok(())
                })
                .context("the window closed")?
        })
    }

    fn open_pull_request(
        &self,
        location: extension_host::wasm_host::lathe::LathePullRequestLocation,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        cx.update(|cx| {
            let window = action_window(window, "open the pull request in", cx)?;
            let target = location
                .path
                .map(|path| pr_ui::pull_request_view::RevealTarget {
                    path,
                    line: location.line,
                });
            // Called directly, not through an action, so that a folder outside
            // any repository or a host Lathe doesn't know reaches the extension
            // as an error.
            window
                .update(cx, |multi_workspace, window, cx| {
                    multi_workspace
                        .workspace()
                        .clone()
                        .update(cx, |workspace, cx| {
                            pr_ui::pull_request_view::open_pull_request_at(
                                workspace,
                                std::path::Path::new(&location.folder),
                                location.number,
                                target,
                                window,
                                cx,
                            )
                        })
                })
                .context("the window closed")?
        })
    }

    fn execute_language_server_command(
        &self,
        extension_id: Arc<str>,
        server: String,
        command: String,
        arguments: Vec<serde_json::Value>,
        cx: &mut AsyncApp,
    ) -> Task<Result<u32>> {
        cx.update(|cx| {
            crate::lathe_diagnostics::execute_command(extension_id, server, command, arguments, cx)
        })
    }

    fn list_diagnostics(
        &self,
        servers: Vec<String>,
        cx: &mut AsyncApp,
    ) -> Result<Vec<extension_host::wasm_host::lathe::LatheFileDiagnostics>> {
        cx.update(|cx| crate::lathe_diagnostics::list(&servers, cx))
    }

    fn read_file(
        &self,
        path: String,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Task<Result<extension_host::wasm_host::lathe::LatheFileContent>> {
        crate::lathe_workspace::read_file(path, window, cx)
    }

    fn find_files(
        &self,
        glob: String,
        limit: usize,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<Vec<extension_host::wasm_host::lathe::LatheFileLocation>> {
        cx.update(|cx| crate::lathe_workspace::find_files(glob, limit, window, cx))
    }

    fn search_text(
        &self,
        query: String,
        options: extension_host::wasm_host::lathe::LatheSearchOptions,
        limit: usize,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Task<Result<extension_host::wasm_host::lathe::LatheSearchResults>> {
        crate::lathe_workspace::search_text(query, options, limit, window, cx)
    }

    fn apply_edit(
        &self,
        edits: Vec<extension_host::wasm_host::lathe::LatheFileEdit>,
        save: bool,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Task<Result<()>> {
        crate::lathe_workspace::apply_edit(edits, save, window, cx)
    }

    fn file_operation(
        &self,
        operation: extension_host::wasm_host::lathe::LatheFileOperation,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Task<Result<Option<extension_host::wasm_host::lathe::LatheFileLocation>>> {
        crate::lathe_workspace::file_operation(operation, window, cx)
    }

    fn open_location(&self, location: LatheLocation, cx: &mut AsyncApp) -> Result<()> {
        cx.update(|cx| {
            let (window, workspace) =
                active_workspace(cx).context("no open window to open the file in")?;
            let abs_path =
                resolve_location_path(workspace.read(cx).project().read(cx), &location.path, cx)
                    .with_context(|| {
                        format!("no folder open in the window contains {:?}", location.path)
                    })?;
            window.update(cx, |_, window, cx| {
                let open = workspace.update(cx, |workspace, cx| {
                    workspace.open_abs_path(
                        abs_path,
                        workspace::OpenOptions {
                            visible: Some(workspace::OpenVisible::None),
                            focus: Some(true),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                });
                let Some(row) = location.row else {
                    open.detach_and_log_err(cx);
                    return;
                };
                let column = location.column.unwrap_or(0);
                window
                    .spawn(cx, async move |cx| {
                        let item = open.await?;
                        if let Some(editor) =
                            cx.update(|_, cx| item.act_as::<editor::Editor>(cx))?
                        {
                            editor.update_in(cx, |editor, window, cx| {
                                let point = editor
                                    .buffer()
                                    .read(cx)
                                    .as_singleton()
                                    .map(|buffer| {
                                        buffer.read(cx).snapshot().clip_point(
                                            language::Point::new(row, column),
                                            text::Bias::Left,
                                        )
                                    })
                                    .unwrap_or_default();
                                editor.go_to_singleton_buffer_point(point, window, cx);
                            })?;
                        }
                        anyhow::Ok(())
                    })
                    .detach_and_log_err(cx);
            })?;
            anyhow::Ok(())
        })
    }

    fn remove_view(&self, extension_id: Arc<str>, view_id: Arc<str>, cx: &mut AsyncApp) {
        let Some(views) = self.views.upgrade() else {
            return;
        };
        views.update(cx, |views, cx| {
            if views.remove(extension_id, view_id) {
                cx.notify();
            }
        });
    }

    fn spawn_task(&self, task: TaskSpec, cx: &mut AsyncApp) -> Result<()> {
        cx.update(|cx| {
            let (window, workspace) =
                active_workspace(cx).context("no open window to run the task in")?;
            let cwd = task.cwd.clone().map(std::path::PathBuf::from).or_else(|| {
                let project = workspace.read(cx).project().read(cx);
                project
                    .visible_worktrees(cx)
                    .next()
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            });
            let spawn = spawn_in_terminal(task, cwd);
            window.update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.spawn_in_terminal(spawn, window, cx).detach();
                });
            })?;
            anyhow::Ok(())
        })
    }

    fn quick_pick(
        &self,
        extension_name: Arc<str>,
        label: String,
        items: Vec<PickItem>,
        cx: &mut AsyncApp,
    ) -> Result<oneshot::Receiver<Option<String>>> {
        open_picker(
            ExtensionPromptDelegate::pick(format!("{extension_name}: {label}"), items),
            cx,
        )
    }
}

/// An absolute path for `path`: itself if absolute, otherwise the first open
/// folder that has an entry at that relative path, or failing that the first
/// open folder joined with it.
pub(super) fn resolve_location_path(
    project: &Project,
    path: &str,
    cx: &App,
) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(path);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    let path_style = project.path_style(cx);
    let relative = util::rel_path::RelPath::new(path, path_style).ok()?;
    let worktrees = project.visible_worktrees(cx).collect::<Vec<_>>();
    let containing = worktrees
        .iter()
        .find(|worktree| worktree.read(cx).entry_for_path(&relative).is_some())
        .or_else(|| worktrees.first())?;
    Some(containing.read(cx).abs_path().join(path))
}

pub(super) fn spawn_in_terminal(
    task: TaskSpec,
    cwd: Option<std::path::PathBuf>,
) -> task::SpawnInTerminal {
    let command_label = std::iter::once(task.command.as_str())
        .chain(task.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    task::SpawnInTerminal {
        // Same label, same id: a run waits for the previous one and reuses its
        // terminal instead of opening a new tab on every save.
        id: task::TaskId(format!("lathe-extension-task:{}", task.label)),
        full_label: task.label.clone(),
        label: task.label,
        command: Some(task.command),
        args: task.args,
        command_label,
        cwd,
        env: task.env.into_iter().collect(),
        use_new_terminal: false,
        allow_concurrent_runs: false,
        reveal: match task.reveal {
            TaskReveal::Always => task::RevealStrategy::Always,
            TaskReveal::NoFocus => task::RevealStrategy::NoFocus,
            TaskReveal::Never => task::RevealStrategy::Never,
        },
        show_summary: true,
        show_command: true,
        show_rerun: true,
        ..Default::default()
    }
}

/// The window a user action came from, not whichever is active now: the user
/// may have switched windows while the extension worked. The active window
/// when the action's window isn't known. `purpose` finishes "no open window
/// to …".
fn action_window(
    window: Option<gpui::AnyWindowHandle>,
    purpose: &str,
    cx: &mut App,
) -> Result<gpui::WindowHandle<MultiWorkspace>> {
    match window {
        Some(window) => window
            .downcast::<MultiWorkspace>()
            .context("the window the request came from has no workspace"),
        None => Ok(active_workspace(cx)
            .with_context(|| format!("no open window to {purpose}"))?
            .0),
    }
}
