use super::*;

impl super::super::GitPanel {
    /// Handle a single click on an Explorer row. Purely navigational: it
    /// selects the row and dispatches `OpenAtCommit` so the Git Graph view
    /// opens (or activates, if already open) on the target commit. Double-
    /// click invokes `checkout_explorer_entry` instead for the destructive
    /// switch action.
    pub(super) fn activate_explorer_entry(
        &mut self,
        entry_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.explorer_entries.get(entry_ix).cloned() else {
            return;
        };
        let Some(oid) = entry.target_commit() else {
            return;
        };
        // Keep the existing emit so any other subscribers (e.g. an already
        // open graph view) react instantly without re-dispatching the
        // open-graph action.
        cx.emit(Event::ScrollGraphToCommit(oid));
        // And dispatch the action that opens the Git Graph item if it's
        // not already in the workspace; the action's handler also activates
        // the existing graph and selects the commit.
        window.dispatch_action(
            Box::new(OpenAtCommit {
                sha: oid.to_string(),
            }),
            cx,
        );
    }

    /// Double-click on an Explorer row: switch to the underlying branch
    /// (local or remote). Worktree/stash double-click is a no-op for now —
    /// those still require the right-click menu.
    pub(super) fn checkout_explorer_entry(
        &mut self,
        entry_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.explorer_entries.get(entry_ix).cloned() else {
            return;
        };
        let branch_name = match entry {
            ExplorerEntry::LocalBranch(b) | ExplorerEntry::RemoteBranch(b) => b.name().to_string(),
            ExplorerEntry::Worktree(_) | ExplorerEntry::Stash(_) => return,
        };
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            repo.update(cx, |repo, _| repo.change_branch(branch_name))
                .await??;
            anyhow::Ok(())
        })
        .detach_and_prompt_err("Failed to change branch", window, cx, |_, _, _| None);
    }

    /// Drag-and-drop handler: rebase `source` branch onto `target`. Performs
    /// `git switch <source>` (so the source branch is checked out) and then
    /// `git rebase <target>`. Both steps run on the foreground; errors surface
    /// via the standard git-panel error toast.
    /// Drag-and-drop handler: confirm before rebasing `source` onto `target`.
    /// Instead of rewriting history immediately, this opens a modal that
    /// previews the commits to be replayed and offers a plain or interactive
    /// rebase.
    pub(super) fn rebase_branch_onto(
        &mut self,
        source: String,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let source_is_current = repo
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name() == source)
            .unwrap_or(false);
        let git_store = self.project.read(cx).git_store().clone();
        let workspace_weak = self.workspace.clone();

        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |_window, cx| {
                crate::rebase_confirm_modal::RebaseConfirmModal::new(
                    source.clone(),
                    source_is_current,
                    target.clone(),
                    target.clone(),
                    git_store,
                    repo,
                    workspace_weak,
                    cx,
                )
            });
        });
    }

    /// Deletes a branch from the Explorer, escalating to a force delete when
    /// git refuses an unmerged branch and the user confirms.
    pub(super) fn delete_branch(
        &mut self,
        is_remote: bool,
        branch_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let outcome = delete_branch_prompting_for_force(repo, is_remote, branch_name, cx).await;
            match outcome {
                DeleteBranchOutcome::Deleted => {
                    this.update(cx, |this, cx| this.refresh_explorer_data(cx))
                        .ok();
                }
                DeleteBranchOutcome::Abandoned => {}
                DeleteBranchOutcome::Failed { action, error } => {
                    this.update(cx, |this, cx| this.show_error_toast(action, error, cx))
                        .ok();
                }
            }
        })
        .detach();
    }

    /// Push an empty source refspec (`:<remote_branch>`) to delete the
    /// branch on the upstream remote, then delete the local branch on
    /// success. Errors at either stage surface as the standard git error
    /// toast; on success the Explorer branch list is refreshed so the
    /// removed entries disappear without a manual reopen.
    pub(super) fn delete_branch_remote(
        &mut self,
        branch_name: SharedString,
        remote_name: SharedString,
        remote_branch_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_push_and_pull(cx) {
            self.show_error_toast(
                "delete remote branch",
                anyhow::anyhow!("deleting remote branches is not yet supported on remote projects"),
                cx,
            );
            return;
        }
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let askpass = self.askpass_delegate(format!("git push {remote_name} --delete"), window, cx);
        let push_label: SharedString = format!("delete {branch_name} on {remote_name}").into();

        cx.spawn_in(window, async move |this, cx| {
            let push = repo.update(cx, |repo, cx| {
                repo.push(
                    SharedString::default(),
                    remote_branch_name,
                    remote_name,
                    None,
                    askpass,
                    cx,
                )
            });
            match push.await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| this.show_error_toast(push_label, err, cx))?;
                    return anyhow::Ok(());
                }
                Err(_) => return anyhow::Ok(()),
            }

            match delete_branch_prompting_for_force(repo, false, branch_name, cx).await {
                DeleteBranchOutcome::Deleted => {
                    this.update(cx, |this, cx| this.refresh_explorer_data(cx))?;
                }
                DeleteBranchOutcome::Abandoned => {}
                DeleteBranchOutcome::Failed { action, error } => {
                    this.update(cx, |this, cx| this.show_error_toast(action, error, cx))?;
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn deploy_explorer_context_menu(
        &mut self,
        position: Point<Pixels>,
        entry_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.explorer_entries.get(entry_ix).cloned() else {
            return;
        };
        if let ExplorerEntry::Stash(stash) = &entry {
            self.deploy_stash_context_menu(position, stash.clone(), window, cx);
            return;
        }
        let (branch, is_remote) = match &entry {
            ExplorerEntry::LocalBranch(b) => (b.clone(), false),
            ExplorerEntry::RemoteBranch(b) => (b.clone(), true),
            ExplorerEntry::Worktree(_) | ExplorerEntry::Stash(_) => return,
        };
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let branch_name: SharedString = branch.name().to_string().into();
        let is_head = branch.is_head;
        let current_branch_name = repo.read(cx).branch.as_ref().map(|b| b.name().to_string());
        let workspace = self.workspace.clone();
        let panel = cx.entity().downgrade();
        // Local branches that exist on a remote (tracked upstream, or a
        // same-named branch under a remote) get the "delete on the remote
        // too" entry; local-only branches don't, because there is no remote
        // ref to push a delete to. Same source of truth as the on-remote row
        // indicator, so the menu and the icon always agree.
        let upstream_for_remote_delete: Option<(SharedString, SharedString)> =
            self.explorer_remote_counterpart(&branch);

        let context_menu = ContextMenu::build(window, cx, |menu, _window, _cx| {
            let mut menu = menu
                .context(self.focus_handle.clone())
                .header(branch_name.clone());

            if !is_head {
                let name = branch_name.clone();
                let repo = repo.clone();
                let workspace = workspace.clone();
                let panel = panel.clone();
                menu = menu.entry("Checkout", None, move |_, cx| {
                    let receiver = repo.update(cx, |repo, _| repo.change_branch(name.to_string()));
                    run_branch_op(cx, workspace.clone(), panel.clone(), receiver, "checkout");
                });
            }

            if let Some(commit) = branch.most_recent_commit.clone() {
                let sha: SharedString = commit.sha.to_string().into();
                let short_sha: SharedString = sha.chars().take(7).collect::<String>().into();
                let repo = repo.clone();
                let workspace = workspace.clone();
                menu = menu.entry("Branch from here…", None, move |window, cx| {
                    let sha = sha.clone();
                    let short_sha = short_sha.clone();
                    let repo = repo.clone();
                    let workspace_weak = workspace.clone();
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.toggle_modal(window, cx, |window, cx| {
                                BranchFromCommitModal::new(
                                    sha,
                                    short_sha,
                                    repo,
                                    workspace_weak,
                                    window,
                                    cx,
                                )
                            });
                        })
                        .ok();
                });
            }

            menu = menu.separator();

            {
                let name = branch_name.clone();
                menu = menu.entry("Copy branch name", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.to_string()));
                });
            }

            if is_head && !is_remote {
                let name = branch_name.clone();
                let repo = repo.clone();
                let workspace = workspace.clone();
                menu = menu.entry("Rename…", None, move |window, cx| {
                    let name = name.to_string();
                    let repo = repo.clone();
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.toggle_modal(window, cx, |window, cx| {
                                crate::RenameBranchModal::new(name, repo, window, cx)
                            });
                        })
                        .ok();
                });
            }

            let can_merge_or_rebase = !is_head && current_branch_name.is_some();
            if can_merge_or_rebase {
                let current = current_branch_name.clone().unwrap_or_default();

                let name = branch_name.clone();
                let repo_merge = repo.clone();
                let current_label = current.clone();
                let workspace_m = workspace.clone();
                let panel_m = panel.clone();
                menu = menu.entry(format!("Merge into {current_label}"), None, move |_, cx| {
                    let receiver = repo_merge.update(cx, |repo, _| {
                        repo.merge(name.to_string(), MergeOptions::default())
                    });
                    run_branch_op(cx, workspace_m.clone(), panel_m.clone(), receiver, "merge");
                });

                let name = branch_name.clone();
                let repo_rebase = repo.clone();
                let workspace_r = workspace.clone();
                let panel_r = panel.clone();
                menu = menu.entry(format!("Rebase {current} onto this"), None, move |_, cx| {
                    let receiver = repo_rebase.update(cx, |repo, _| {
                        repo.rebase(name.to_string(), RebaseOptions::default())
                    });
                    run_branch_op(cx, workspace_r.clone(), panel_r.clone(), receiver, "rebase");
                });
            }

            if !is_head {
                menu = menu.separator();
                let local_label = if upstream_for_remote_delete.is_some() {
                    "Delete locally"
                } else {
                    "Delete"
                };
                let name = branch_name.clone();
                let panel_d = panel.clone();
                menu = menu.entry(local_label, None, move |window, cx| {
                    let name = name.clone();
                    panel_d
                        .update(cx, |panel, cx| {
                            panel.delete_branch(is_remote, name, window, cx);
                        })
                        .ok();
                });

                if let Some((remote_name, remote_branch_name)) = upstream_for_remote_delete {
                    let name = branch_name.clone();
                    let panel_dr = panel.clone();
                    menu = menu.entry(
                        format!("Delete on {remote_name} and locally"),
                        None,
                        move |window, cx| {
                            let name = name.clone();
                            let remote_name = remote_name.clone();
                            let remote_branch_name = remote_branch_name.clone();
                            panel_dr
                                .update(cx, |panel, cx| {
                                    panel.delete_branch_remote(
                                        name,
                                        remote_name,
                                        remote_branch_name,
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        },
                    );
                }
            }

            menu
        });
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    pub(super) fn deploy_stash_context_menu(
        &mut self,
        position: Point<Pixels>,
        stash: ::git::stash::StashEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        let panel = cx.entity().downgrade();
        let header: SharedString = stash.message.clone().into();
        let index = stash.index;

        let context_menu = ContextMenu::build(window, cx, |menu, _window, _cx| {
            let mut menu = menu
                .context(self.focus_handle.clone())
                .header(header.clone());

            {
                let repo = repo.clone();
                let workspace = workspace.clone();
                menu = menu.entry("Apply Stash", None, move |_, cx| {
                    run_stash_op(cx, workspace.clone(), repo.clone(), StashOp::Apply, index);
                });
            }

            {
                let repo = repo.clone();
                let workspace = workspace.clone();
                menu = menu.entry("Pop Stash", None, move |_, cx| {
                    run_stash_op(cx, workspace.clone(), repo.clone(), StashOp::Pop, index);
                });
            }

            menu = menu.separator();

            {
                let message = stash.message.clone();
                menu = menu.entry("Copy stash message", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(message.clone()));
                });
            }

            menu = menu.separator();

            {
                let repo = repo.clone();
                let workspace = workspace.clone();
                let panel = panel.clone();
                menu = menu.entry("Delete Stash", None, move |_, cx| {
                    let receiver = repo.update(cx, |repo, cx| repo.stash_drop(Some(index), cx));
                    run_branch_op(cx, workspace.clone(), panel.clone(), receiver, "stash drop");
                });
            }

            menu
        });
        self.set_context_menu(context_menu, position, None, window, cx);
    }
}
