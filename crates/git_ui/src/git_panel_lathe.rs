//! Lathe-owned extensions to the git panel.
//!
//! This is a child module of [`super`] (`git_panel`), declared there via
//! `#[path = "git_panel_lathe.rs"] mod lathe;`. Being a child module, it can
//! reach `GitPanel`'s private fields and methods, so Lathe feature code can move
//! out of the upstream-owned `git_panel.rs` file without loosening any
//! visibility or changing behavior. The upstream file keeps only the narrow call
//! sites (`lathe::...` for free items) and the `impl super::GitPanel` methods
//! below, which upstream code invokes as ordinary methods on `GitPanel`.
//!
//! See `EDOC/lathe-extraction-plan.md` (WP1) for the migration of the remaining
//! git-panel customizations (history tab, repos strip, inline hunks) into this
//! module.

#[path = "git_panel_lathe/commit_diff.rs"]
mod commit_diff;
#[path = "git_panel_lathe/explorer.rs"]
mod explorer;
#[path = "git_panel_lathe/explorer_actions.rs"]
mod explorer_actions;
#[path = "git_panel_lathe/explorer_render.rs"]
mod explorer_render;
#[path = "git_panel_lathe/hunks.rs"]
mod hunks;
#[path = "git_panel_lathe/repos_strip.rs"]
mod repos_strip;

pub(super) use commit_diff::*;
pub(super) use explorer::*;
use explorer_render::*;

use super::*;
use futures::channel::oneshot;

/// Open the raw output of a git command in a read-only editor in the center
/// group. Used by the error toast's "View Log" action and the push-result
/// toast. ANSI control codes are stripped via [`GitOutputHandler`] so the log
/// reads as plain text.
pub(super) fn open_output(
    operation: impl Into<SharedString>,
    workspace: &mut Workspace,
    output: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let operation = operation.into();

    let mut handler = GitOutputHandler::default();
    let mut processor = ansi::Processor::<ansi::StdSyncHandler>::default();
    processor.advance(&mut handler, output.as_bytes());
    let plain_text = handler.output;

    let buffer = cx.new(|cx| Buffer::local(plain_text.as_str(), cx));
    buffer.update(cx, |buffer, cx| {
        buffer.set_capability(language::Capability::ReadOnly, cx);
    });
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_buffer(buffer, None, window, cx);
        editor.buffer().update(cx, |buffer, cx| {
            buffer.set_title(format!("Output from git {operation}"), cx);
        });
        editor.set_read_only(true);
        editor
    });

    workspace.add_item_to_center(Box::new(editor), window, cx);
}

pub(super) fn show_discard_undo_toast(
    workspace: WeakEntity<Workspace>,
    active_repository: &Entity<Repository>,
    stash_message: String,
    discarded_count: usize,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    let workspace_for_toast = workspace.clone();
    let repo_id = active_repository.read_with(cx, |repository, _| repository.id);
    let git_store = workspace.update(cx, |workspace, cx| {
        workspace.project().read(cx).git_store().clone()
    })?;
    let label: SharedString = format!("Discarded {discarded_count} file(s)").into();
    let toast_label = label.clone();
    cx.update(|_, cx| {
        let undo_id = git_store.update(cx, |store, cx| {
            store.record_undo(
                repo_id,
                label,
                project::git_store::undo_log::UndoAction::PopStashByMessage {
                    message: stash_message,
                },
                cx,
            )
        });
        workspace_for_toast
            .update(cx, |workspace, cx| {
                let store = git_store.clone();
                let toast = StatusToast::new(toast_label, cx, move |this, _cx| {
                    let store = store.clone();
                    this.icon(
                        ui::Icon::new(ui::IconName::Undo)
                            .size(ui::IconSize::Small)
                            .color(ui::Color::Muted),
                    )
                    .action("Undo discard", move |_window, cx| {
                        store
                            .update(cx, |store, cx| store.undo(undo_id, cx))
                            .detach();
                    })
                    .dismiss_button(true)
                });
                workspace.toggle_status_toast(toast, cx);
            })
            .ok();
    })?;
    Ok(())
}

pub(super) struct DiscardSafetyNet {
    pub stash_message: String,
    pub discarded_count: usize,
}

pub(super) async fn create_discard_safety_net(
    active_repository: &Entity<Repository>,
    entries: &[GitStatusEntry],
    cx: &mut AsyncWindowContext,
) -> Option<DiscardSafetyNet> {
    // Safety net: stash the about-to-be-discarded changes (including
    // untracked) so they're recoverable via `git stash list`. Only
    // stash when there is at least one path to operate on; an empty
    // stash would still succeed and clutter the stash list.
    let stash_paths: Vec<_> = entries
        .iter()
        .map(|entry| entry.repo_path.clone())
        .collect();
    let discarded_count = stash_paths.len();
    if discarded_count == 0 {
        return None;
    }

    // Tag the stash with a deterministic message so the Undo toast
    // can locate it later by message, not by index — the index
    // shifts if the user pushes additional stash entries on top.
    let stash_message = format!(
        "lathe-discard/{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0)
    );
    let stash_task = active_repository.update(cx, |repo, cx| {
        repo.stash_entries_with_message(stash_paths.clone(), stash_message.clone(), cx)
    });
    match stash_task.await {
        Ok(()) => Some(DiscardSafetyNet {
            stash_message,
            discarded_count,
        }),
        Err(error) => {
            // Stashing failed (no tracked content here, or running
            // against a remote/collab repo where message-tagged
            // stashes aren't supported). Log but continue: the user
            // explicitly asked to discard. Undo will be skipped.
            log::warn!(
                "lathe-discard stash failed for {} path(s): {error:?}",
                stash_paths.len()
            );
            None
        }
    }
}

/// ANSI handler that accumulates a git command's output as plain text, honoring
/// carriage returns (so progress lines that redraw in place collapse to their
/// final state) and tabs.
#[derive(Default)]
struct GitOutputHandler {
    output: String,
    line_start: usize,
}

impl ansi::Handler for GitOutputHandler {
    fn input(&mut self, c: char) {
        self.output.push(c);
    }

    fn linefeed(&mut self) {
        self.output.push('\n');
        self.line_start = self.output.len();
    }

    fn carriage_return(&mut self) {
        self.output.truncate(self.line_start);
    }

    fn put_tab(&mut self, count: u16) {
        self.output
            .extend(std::iter::repeat_n('\t', count as usize));
    }
}

#[derive(Clone, Copy)]
pub(super) enum StashOp {
    Pop,
    Apply,
}

impl StashOp {
    fn label(self) -> &'static str {
        match self {
            StashOp::Pop => "stash pop",
            StashOp::Apply => "stash apply",
        }
    }
}

/// Run a stash pop/apply against `repo`, surfacing any failure as an error toast.
pub(super) fn run_stash_op(
    cx: &mut App,
    workspace: WeakEntity<Workspace>,
    repo: Entity<Repository>,
    op: StashOp,
    index: usize,
) {
    let label = op.label();
    cx.spawn(async move |cx| {
        let task = repo.update(cx, |repo, cx| match op {
            StashOp::Pop => repo.stash_pop(Some(index), cx),
            StashOp::Apply => repo.stash_apply(Some(index), cx),
        });
        if let Err(err) = task.await {
            let Some(workspace) = workspace.upgrade() else {
                log::error!("git {label} failed: {err:?}");
                return;
            };
            cx.update(|cx| show_error_toast(workspace, label, err, cx));
        }
    })
    .detach();
}

/// Await the result of a branch operation kicked off elsewhere, refresh the
/// explorer on success, and surface any failure as an error toast.
pub(super) fn run_branch_op(
    cx: &mut App,
    workspace: WeakEntity<Workspace>,
    panel: WeakEntity<GitPanel>,
    receiver: oneshot::Receiver<anyhow::Result<()>>,
    action: impl Into<SharedString>,
) {
    let action = action.into();
    cx.spawn(async move |cx| {
        let result = receiver.await;
        let err = match result {
            Ok(Ok(())) => {
                panel
                    .update(cx, |panel, cx| panel.refresh_explorer_data(cx))
                    .ok();
                return;
            }
            Ok(Err(e)) => e,
            Err(_) => anyhow::anyhow!("operation cancelled"),
        };
        let Ok(workspace) = workspace.upgrade().ok_or(()) else {
            log::error!("git {action} failed: {err:?}");
            return;
        };
        let _ = cx.update(|cx| show_error_toast(workspace, action, err, cx));
    })
    .detach();
}

/// What happened to a branch delete that may have escalated to a force delete.
enum DeleteBranchOutcome {
    Deleted,
    /// The user declined the force delete, so the branch is still there and
    /// there is nothing to report.
    Abandoned,
    Failed {
        /// The git invocation to name in the error toast, so a failed force
        /// delete doesn't report itself as a plain delete.
        action: SharedString,
        error: anyhow::Error,
    },
}

/// Deletes a branch with `git branch -d`, offering `-D` when git refuses
/// because the branch is not fully merged.
///
/// The safe flag is deliberately what every caller tries first: git's refusal
/// is the only warning that the branch has unmerged work, so it is worth
/// provoking and then turning into an explicit choice. This mirrors the branch
/// picker, which recovers from the same refusal the same way.
async fn delete_branch_prompting_for_force(
    repo: Entity<Repository>,
    is_remote: bool,
    branch_name: SharedString,
    cx: &mut AsyncWindowContext,
) -> DeleteBranchOutcome {
    let name = branch_name.to_string();
    let receiver = repo.update(cx, |repo, _| repo.delete_branch(is_remote, name, false));
    let error = match receiver.await {
        Ok(Ok(())) => return DeleteBranchOutcome::Deleted,
        Ok(Err(error)) => error,
        Err(_) => anyhow::anyhow!("operation cancelled"),
    };

    let Some(prompt) =
        branch_picker::force_delete_prompt_for_branch_delete_error(&error, &branch_name)
    else {
        return DeleteBranchOutcome::Failed {
            action: "delete branch".into(),
            error,
        };
    };
    log::warn!("failed to delete branch {branch_name}, offering a force delete: {error}");

    let answer = cx.prompt(
        PromptLevel::Warning,
        &prompt,
        None,
        &["Force Delete", "Cancel"],
    );
    if answer.await != Ok(0) {
        return DeleteBranchOutcome::Abandoned;
    }

    let name = branch_name.to_string();
    let receiver = repo.update(cx, |repo, _| repo.delete_branch(is_remote, name, true));
    match receiver.await {
        Ok(Ok(())) => DeleteBranchOutcome::Deleted,
        Ok(Err(error)) => DeleteBranchOutcome::Failed {
            action: "force delete branch".into(),
            error,
        },
        Err(_) => DeleteBranchOutcome::Failed {
            action: "force delete branch".into(),
            error: anyhow::anyhow!("operation cancelled"),
        },
    }
}

impl super::GitPanel {
    pub(super) fn stash_selected(
        &mut self,
        _: &StashFile,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        let Some(status_entry) = self
            .get_selected_entry()
            .and_then(|entry| entry.status_entry())
            .cloned()
        else {
            return;
        };

        let path = status_entry.repo_path;
        let message = format!("lathe-stash-file {}", path.as_unix_str());

        cx.spawn(async move |this, cx| {
            let stash_task = active_repository.update(cx, |repo, cx| {
                repo.stash_entries_with_message(vec![path], message, cx)
            });
            let result = stash_task.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.show_error_toast("stash file", error, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_git_output_handler_strips_ansi_codes() {
        use alacritty_terminal::vte::ansi;

        let cases = [
            ("no escape codes here\n", "no escape codes here\n"),
            ("\x1b[31mhello\x1b[0m", "hello"),
            ("\x1b[1;32mfoo\x1b[0m bar", "foo bar"),
            ("progress 10%\rprogress 100%\n", "progress 100%\n"),
        ];

        for (input, expected) in cases {
            let mut handler = GitOutputHandler::default();
            let mut processor = ansi::Processor::<ansi::StdSyncHandler>::default();
            processor.advance(&mut handler, input.as_bytes());
            assert_eq!(handler.output, expected);
        }
    }
}
