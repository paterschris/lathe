use super::*;

impl super::super::GitPanel {
    pub(in crate::git_panel) fn file_history(
        &mut self,
        _: &git::FileHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repo) = self.active_repository.as_ref() else {
            return;
        };
        let git_store = self.project.read(cx).git_store().downgrade();
        let active_repo = active_repo.downgrade();
        for entry in self.effective_status_entries() {
            FileHistoryView::open(
                entry.repo_path,
                git_store.clone(),
                active_repo.clone(),
                self.workspace.clone(),
                window,
                cx,
            );
        }
    }

    pub(in crate::git_panel) fn open_file(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let entry = self.entries.get(self.selected_entry?)?.status_entry()?;
            let active_repo = self.active_repository.as_ref()?;
            let path = active_repo
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)?;
            if entry.status.is_deleted() {
                return None;
            }

            let open_task = self
                .workspace
                .update(cx, |workspace, cx| {
                    workspace.open_path_preview(path, None, false, false, true, window, cx)
                })
                .ok()?;

            let workspace = self.workspace.clone();
            cx.spawn_in(window, async move |_, mut cx| {
                let item = open_task
                    .await
                    .notify_workspace_async_err(workspace, &mut cx)
                    .ok_or_else(|| anyhow::anyhow!("Failed to open file"))?;
                if let Some(active_editor) = item.downcast::<Editor>() {
                    if let Some(diff_task) =
                        active_editor.update(cx, |editor, _cx| editor.wait_for_diff_to_load())
                    {
                        diff_task.await;
                    }

                    cx.update(|window, cx| {
                        active_editor.update(cx, |editor, cx| {
                            editor.expand_all_diff_hunks(&ExpandAllDiffHunks, window, cx);

                            let snapshot = editor.snapshot(window, cx);
                            editor.go_to_hunk_before_or_after_position(
                                &snapshot,
                                language::Point::new(0, 0),
                                Direction::Next,
                                true,
                                window,
                                cx,
                            );
                        })
                    })
                    .log_err();
                }

                anyhow::Ok(())
            })
            .detach();

            Some(())
        });
    }

    fn split_patch(patch: &str) -> Vec<String> {
        let mut result = Vec::new();
        let mut current_patch = String::new();

        for line in patch.lines() {
            if line.starts_with("---") && !current_patch.is_empty() {
                result.push(current_patch.trim_end_matches('\n').into());
                current_patch = String::new();
            }
            current_patch.push_str(line);
            current_patch.push('\n');
        }

        if !current_patch.is_empty() {
            result.push(current_patch.trim_end_matches('\n').into());
        }

        result
    }

    fn truncate_iteratively(patch: &str, max_bytes: usize) -> String {
        let mut current_size = patch.len();
        if current_size <= max_bytes {
            return patch.to_string();
        }
        let file_patches = Self::split_patch(patch);
        let mut file_infos: Vec<TruncatedPatch> = file_patches
            .iter()
            .filter_map(|patch| TruncatedPatch::from_unified_diff(patch))
            .collect();

        if file_infos.is_empty() {
            return patch.to_string();
        }

        current_size = file_infos
            .iter()
            .map(|file| file.calculate_size())
            .sum::<usize>();
        while current_size > max_bytes {
            let file_idx = file_infos
                .iter()
                .enumerate()
                .filter(|(_, file)| file.hunks_to_keep > 1)
                .max_by_key(|(_, file)| file.hunks_to_keep)
                .map(|(idx, _)| idx);
            match file_idx {
                Some(idx) => {
                    let file = &mut file_infos[idx];
                    let size_before = file.calculate_size();
                    file.hunks_to_keep -= 1;
                    let size_after = file.calculate_size();
                    let saved = size_before.saturating_sub(size_after);
                    current_size = current_size.saturating_sub(saved);
                }
                None => {
                    break;
                }
            }
        }

        file_infos
            .iter()
            .map(|info| info.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn compress_commit_diff(diff_text: &str, max_bytes: usize) -> String {
        if diff_text.len() <= max_bytes {
            return diff_text.to_string();
        }

        let mut compressed = diff_text
            .lines()
            .map(|line| {
                if line.len() > 256 {
                    format!("{}...[truncated]\n", &line[..line.floor_char_boundary(256)])
                } else {
                    format!("{}\n", line)
                }
            })
            .collect::<Vec<_>>()
            .join("");

        if compressed.len() <= max_bytes {
            return compressed;
        }

        compressed = Self::truncate_iteratively(&compressed, max_bytes);

        compressed
    }

    pub(in crate::git_panel) fn github_commit_author(
        &self,
        cx: &App,
    ) -> Option<(SharedString, SharedString)> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let bound_id = workspace.bound_collab_account_id()?.to_string();
        let client = workspace.client().clone();

        let remote_url = self
            .active_repository
            .as_ref()?
            .read(cx)
            .default_remote_url()?;
        let provider_registry = GitHostingProviderRegistry::global(cx);
        let (provider, _) = git::parse_git_remote_url(provider_registry, &remote_url)?;
        if provider.name() != "GitHub" {
            return None;
        }

        let account = client
            .list_accounts()
            .into_iter()
            .find(|a| a.id == bound_id)?;
        let login = account.login.as_deref()?;
        // Without GitHub's id the noreply address wouldn't attribute the
        // commit, so leave the author to git config until it has been fetched.
        let github_user_id = account.github_user_id?;
        let name = SharedString::from(login.to_string());
        let email =
            SharedString::from(format!("{github_user_id}+{login}@users.noreply.github.com"));
        Some((name, email))
    }

    pub(in crate::git_panel) fn activate_explorer_tab(
        &mut self,
        _: &ActivateExplorerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_tab(GitPanelTab::Explorer, window, cx);
    }
}

pub(super) struct TruncatedPatch {
    header: String,
    hunks: Vec<String>,
    hunks_to_keep: usize,
}

impl TruncatedPatch {
    fn from_unified_diff(patch_str: &str) -> Option<Self> {
        let lines: Vec<&str> = patch_str.lines().collect();
        if lines.len() < 2 {
            return None;
        }
        let header = format!("{}\n{}\n", lines[0], lines[1]);
        let mut hunks = Vec::new();
        let mut current_hunk = String::new();
        for line in &lines[2..] {
            if line.starts_with("@@") {
                if !current_hunk.is_empty() {
                    hunks.push(current_hunk);
                }
                current_hunk = format!("{}\n", line);
            } else if !current_hunk.is_empty() {
                current_hunk.push_str(line);
                current_hunk.push('\n');
            }
        }
        if !current_hunk.is_empty() {
            hunks.push(current_hunk);
        }
        if hunks.is_empty() {
            return None;
        }
        let hunks_to_keep = hunks.len();
        Some(TruncatedPatch {
            header,
            hunks,
            hunks_to_keep,
        })
    }

    fn calculate_size(&self) -> usize {
        let mut size = self.header.len();
        for (i, hunk) in self.hunks.iter().enumerate() {
            if i < self.hunks_to_keep {
                size += hunk.len();
            }
        }
        size
    }
}

impl std::fmt::Display for TruncatedPatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.header)?;
        for (i, hunk) in self.hunks.iter().enumerate() {
            if i < self.hunks_to_keep {
                formatter.write_str(hunk)?;
            }
        }
        let skipped_hunks = self.hunks.len() - self.hunks_to_keep;
        if skipped_hunks > 0 {
            writeln!(formatter, "[...skipped {} hunks...]", skipped_hunks)?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(in crate::git_panel) struct GitHunkEntry {
    pub(in crate::git_panel) repo_path: RepoPath,
    /// Stable identifier within the hunk list so the stage handler can refetch
    /// the live `DiffHunk` (anchors stay valid across edits but the index in
    /// the list does not).
    pub(super) hunk_index: usize,
    pub(super) line_label: SharedString,
    pub(super) is_staged: bool,
}

/// Cached buffer + diff for a file whose hunks have been (or are being)
/// surfaced in the panel. Stored on `GitPanel.hunk_states` keyed by repo path.
pub(in crate::git_panel) enum HunkLoadState {
    Loading,
    Loaded {
        buffer: Entity<Buffer>,
        diff: Entity<buffer_diff::BufferDiff>,
        /// Subscription that listens for changes to the diff (e.g. the user
        /// stages, unstages, or restores a hunk from the diff view) and
        /// marks the panel as needing a hunk-row rebuild.
        _diff_subscription: Subscription,
    },
    Failed(SharedString),
}
