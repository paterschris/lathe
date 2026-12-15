use super::*;

/// One rendered row in the Explorer's flat row list. Headers are interleaved
/// with their section's entries, indexed back into `explorer_entries`.
pub(in crate::git_panel) enum ExplorerRow {
    Header {
        section: ExplorerSection,
        count: usize,
        collapsed: bool,
    },
    Folder {
        section: ExplorerSection,
        path: SharedString,
        name: SharedString,
        depth: usize,
        collapsed: bool,
        count: usize,
    },
    Entry {
        entry_ix: usize,
        depth: usize,
    },
}

/// One of the four section headers in the Explorer tab. Section order is
/// fixed at Local → Remote → Worktrees → Stashes; this enum identifies which
/// row was clicked so callers can pick the right action (checkout / activate
/// worktree / apply stash).
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub(crate) enum ExplorerSection {
    Local,
    Remote,
    Worktrees,
    Stashes,
}

impl ExplorerSection {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Local => "LOCAL",
            Self::Remote => "REMOTE",
            Self::Worktrees => "WORKTREES",
            Self::Stashes => "STASHES",
        }
    }
}

/// Sourced rows for the Explorer tab. Each row is whatever the section list
/// renders one of: a branch entry (local or remote), a linked-worktree entry,
/// or a stash entry. Held in a single `Vec` keyed by index so keyboard
/// navigation and selection can stay flat.
#[derive(Debug, Clone)]
pub(crate) enum ExplorerEntry {
    LocalBranch(Branch),
    RemoteBranch(Branch),
    Worktree(::git::repository::Worktree),
    Stash(::git::stash::StashEntry),
}

/// Payload for the explorer-row drag-and-drop. Carries the source branch name
/// from the row being dragged. Dropping it onto another branch row triggers a
/// rebase of source onto target.
#[derive(Clone)]
pub(crate) struct DraggedExplorerBranch {
    pub name: SharedString,
}

pub(crate) struct DraggedBranchView {
    pub name: SharedString,
}

impl Render for DraggedBranchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .debug_selector(|| "git-explorer-drag-preview".into())
            .bg(cx.theme().colors().background)
            .border_1()
            .border_color(cx.theme().colors().border)
            .rounded_md()
            .px_2()
            .py_0p5()
            .gap_1()
            .child(
                Icon::new(IconName::GitBranch)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(self.name.clone()).size(LabelSize::Small))
    }
}

impl ExplorerEntry {
    fn section(&self) -> ExplorerSection {
        match self {
            Self::LocalBranch(_) => ExplorerSection::Local,
            Self::RemoteBranch(_) => ExplorerSection::Remote,
            Self::Worktree(_) => ExplorerSection::Worktrees,
            Self::Stash(_) => ExplorerSection::Stashes,
        }
    }

    /// User-visible label used both for rendering and for filter matching.
    pub(super) fn label(&self) -> SharedString {
        match self {
            Self::LocalBranch(branch) | Self::RemoteBranch(branch) => {
                SharedString::from(branch.name().to_string())
            }
            Self::Worktree(worktree) => worktree
                .ref_name
                .clone()
                .unwrap_or_else(|| SharedString::from(worktree.sha.to_string())),
            Self::Stash(stash) => SharedString::from(stash.message.clone()),
        }
    }

    /// Commit the row points at. Used by the auto-scroll-to-commit
    /// integration with the graph view. `None` for entries that don't have a
    /// single resolvable commit (e.g. a worktree whose head couldn't be
    /// parsed as an oid).
    pub(super) fn target_commit(&self) -> Option<::git::Oid> {
        match self {
            Self::LocalBranch(branch) | Self::RemoteBranch(branch) => branch
                .most_recent_commit
                .as_ref()
                .and_then(|commit| ::std::str::FromStr::from_str(commit.sha.as_ref()).ok()),
            Self::Worktree(worktree) => ::std::str::FromStr::from_str(worktree.sha.as_ref()).ok(),
            Self::Stash(stash) => Some(stash.oid),
        }
    }
}

#[derive(Default)]
pub(super) struct ExplorerFolderNode {
    name: SharedString,
    full_path: SharedString,
    children: BTreeMap<SharedString, ExplorerFolderNode>,
    entry_ix: Option<usize>,
    /// Number of entries at or below this node, maintained while building.
    leaf_count: usize,
}

pub(super) fn build_explorer_folder_tree(
    explorer_entries: &[ExplorerEntry],
    indices: &[usize],
) -> ExplorerFolderNode {
    let mut root = ExplorerFolderNode::default();
    for &ix in indices {
        let Some(entry) = explorer_entries.get(ix) else {
            continue;
        };
        let label = entry.label();
        let parts: Vec<&str> = label.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut node = &mut root;
        let mut full_path = String::new();
        let last = parts.len() - 1;
        for (i, part) in parts.iter().enumerate() {
            if !full_path.is_empty() {
                full_path.push('/');
            }
            full_path.push_str(part);
            let segment = SharedString::from(part.to_string());
            let path = SharedString::from(full_path.clone());
            node = node
                .children
                .entry(segment.clone())
                .or_insert_with(|| ExplorerFolderNode {
                    name: segment,
                    full_path: path,
                    children: BTreeMap::new(),
                    entry_ix: None,
                    leaf_count: 0,
                });
            node.leaf_count += 1;
            if i == last {
                node.entry_ix = Some(ix);
            }
        }
    }
    root
}

pub(super) fn flatten_folder_tree(
    node: &ExplorerFolderNode,
    section: ExplorerSection,
    depth: usize,
    rows: &mut Vec<ExplorerRow>,
    collapsed_folders: &HashSet<(ExplorerSection, SharedString)>,
) {
    // GitKraken-style ordering: folders (alphabetical) first at each level,
    // then leaf entries (alphabetical) at the same level.
    let mut child_folders = Vec::new();
    let mut child_leaves = Vec::new();
    for child in node.children.values() {
        if child.children.is_empty() && child.entry_ix.is_some() {
            child_leaves.push(child);
        } else {
            child_folders.push(child);
        }
    }
    for folder in child_folders {
        let key = (section, folder.full_path.clone());
        let is_collapsed = collapsed_folders.contains(&key);
        rows.push(ExplorerRow::Folder {
            section,
            path: folder.full_path.clone(),
            name: folder.name.clone(),
            depth,
            collapsed: is_collapsed,
            count: folder.leaf_count,
        });
        if !is_collapsed {
            flatten_folder_tree(folder, section, depth + 1, rows, collapsed_folders);
        }
        // A "folder" that also has its own entry (e.g. a branch named exactly
        // the same as a parent of another branch) gets a leaf row right after
        // its folder subtree at the same depth.
        if let Some(ix) = folder.entry_ix {
            rows.push(ExplorerRow::Entry {
                entry_ix: ix,
                depth,
            });
        }
    }
    for leaf in child_leaves {
        if let Some(ix) = leaf.entry_ix {
            rows.push(ExplorerRow::Entry {
                entry_ix: ix,
                depth,
            });
        }
    }
}

impl super::super::GitPanel {
    /// Rebuild `explorer_entries` from the repository snapshot. Branches come
    /// from the snapshot's cached branch list rather than a fresh `git
    /// for-each-ref`, since this runs on every status change and the snapshot
    /// scan already lists branches; `BranchListChanged` triggers a refresh when
    /// that list moves.
    pub(in crate::git_panel) fn refresh_explorer_data(&mut self, cx: &mut Context<Self>) {
        self.explorer_rows.take();
        let Some(repo) = self.active_repository.clone() else {
            self.explorer_entries.clear();
            return;
        };
        self.populate_cached_explorer_entries(cx);
        let branches = repo.read(cx).branch_list.to_vec();
        self.merge_branches_into_explorer(branches);
        cx.notify();
    }

    /// Toggle the collapsed state for one folder path within a section.
    pub(super) fn toggle_explorer_folder(
        &mut self,
        section: ExplorerSection,
        path: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.explorer_rows.take();
        let key = (section, path);
        if self.explorer_collapsed_folders.contains(&key) {
            self.explorer_collapsed_folders.remove(&key);
        } else {
            self.explorer_collapsed_folders.insert(key);
        }
        cx.notify();
    }

    /// Replace the worktree and stash rows in `explorer_entries` with those on
    /// the cached repository snapshot, leaving branch rows in place.
    pub(super) fn populate_cached_explorer_entries(&mut self, cx: &App) {
        self.explorer_entries.retain(|entry| {
            matches!(
                entry,
                ExplorerEntry::LocalBranch(_) | ExplorerEntry::RemoteBranch(_)
            )
        });
        if let Some(repo) = self.active_repository.as_ref() {
            let repo_read = repo.read(cx);
            for worktree in repo_read.linked_worktrees().iter() {
                self.explorer_entries
                    .push(ExplorerEntry::Worktree(worktree.clone()));
            }
            for stash in repo_read.stash_entries.entries.iter() {
                self.explorer_entries
                    .push(ExplorerEntry::Stash(stash.clone()));
            }
        }
    }

    /// Merge a freshly-fetched `Vec<Branch>` into `explorer_entries`,
    /// splitting on `refs/heads/` vs `refs/remotes/`. Replaces any previous
    /// branch entries while leaving worktrees/stashes alone.
    pub(super) fn merge_branches_into_explorer(&mut self, branches: Vec<Branch>) {
        self.explorer_entries.retain(|entry| {
            !matches!(
                entry,
                ExplorerEntry::LocalBranch(_) | ExplorerEntry::RemoteBranch(_)
            )
        });
        let (locals, remotes): (Vec<_>, Vec<_>) = branches
            .into_iter()
            .partition(|branch| branch.ref_name.as_ref().starts_with("refs/heads/"));
        // Section order matches what the UI shows top-to-bottom.
        let locals = locals.into_iter().map(ExplorerEntry::LocalBranch);
        let remotes = remotes.into_iter().map(ExplorerEntry::RemoteBranch);
        // Prepend so the relative ordering in the panel is Local, Remote,
        // Worktrees, Stashes (cached worktrees/stashes were appended first
        // by `populate_cached_explorer_entries`).
        let mut combined: Vec<ExplorerEntry> = locals.collect();
        combined.extend(remotes);
        combined.extend(std::mem::take(&mut self.explorer_entries));
        self.explorer_entries = combined;
    }

    /// The remote ref a local branch corresponds to, according to the local
    /// refs: its tracked upstream when one exists, otherwise a same-named
    /// branch under any remote in the Remote section (a plain
    /// `git push origin <branch>` doesn't configure tracking, so upstream
    /// alone would miss those). Returns `(remote_name, remote_branch_name)`,
    /// preferring "origin" when several remotes match. `None` means the
    /// branch is local-only; callers use this both for the "on remote" row
    /// indicator and to decide whether deleting on the remote is offered,
    /// so the two always agree.
    pub(super) fn explorer_remote_counterpart(
        &self,
        branch: &Branch,
    ) -> Option<(SharedString, SharedString)> {
        if branch.is_remote() {
            return None;
        }
        if let Some(upstream) = branch.upstream.as_ref() {
            if matches!(upstream.tracking, UpstreamTracking::Tracked(_)) {
                if let (Some(remote), Some(remote_branch)) =
                    (upstream.remote_name(), upstream.branch_name())
                {
                    return Some((remote.to_string().into(), remote_branch.to_string().into()));
                }
            }
        }
        let local_name = branch.name();
        let mut fallback: Option<(SharedString, SharedString)> = None;
        for entry in &self.explorer_entries {
            let ExplorerEntry::RemoteBranch(remote_branch) = entry else {
                continue;
            };
            let Some(remote) = remote_branch.remote_name() else {
                continue;
            };
            let name = remote_branch
                .name()
                .strip_prefix(remote)
                .and_then(|rest| rest.strip_prefix('/'));
            let Some(name) = name else {
                continue;
            };
            if name != local_name {
                continue;
            }
            if remote == "origin" {
                return Some((remote.to_string().into(), name.to_string().into()));
            }
            if fallback.is_none() {
                fallback = Some((remote.to_string().into(), name.to_string().into()));
            }
        }
        fallback
    }

    pub(super) fn explorer_filter_text(&self, cx: &App) -> String {
        self.explorer_filter.read(cx).text(cx).to_lowercase()
    }

    pub(super) fn explorer_visible_entries(
        &self,
        filter: &str,
    ) -> Vec<(ExplorerSection, Vec<usize>)> {
        let needle = filter.trim();
        let sections = [
            ExplorerSection::Local,
            ExplorerSection::Remote,
            ExplorerSection::Worktrees,
            ExplorerSection::Stashes,
        ];
        sections
            .into_iter()
            .map(|section| {
                let indices = self
                    .explorer_entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.section() == section)
                    .filter(|(_, entry)| {
                        needle.is_empty() || entry.label().to_lowercase().contains(needle)
                    })
                    .map(|(ix, _)| ix)
                    .collect();
                (section, indices)
            })
            .collect()
    }

    pub(super) fn explorer_rows(&self, filter: &str) -> Arc<Vec<ExplorerRow>> {
        if let Some((cached_filter, rows)) = self.explorer_rows.borrow().as_ref()
            && cached_filter == filter
        {
            return rows.clone();
        }
        let sections = self.explorer_visible_entries(filter);
        let filter_active = !filter.trim().is_empty();

        // Build a flat list of rows: alternating section-header rows and
        // entry rows. We track each row's kind in a parallel vector so the
        // uniform_list closure can dispatch.
        let mut rows: Vec<ExplorerRow> = Vec::new();
        for (section, indices) in &sections {
            let is_collapsed = self.explorer_collapsed_sections.contains(section);
            rows.push(ExplorerRow::Header {
                section: *section,
                count: indices.len(),
                collapsed: is_collapsed,
            });
            if is_collapsed {
                continue;
            }
            let tree_eligible = matches!(section, ExplorerSection::Local | ExplorerSection::Remote)
                && !filter_active;
            if tree_eligible {
                let tree = build_explorer_folder_tree(&self.explorer_entries, indices);
                flatten_folder_tree(
                    &tree,
                    *section,
                    0,
                    &mut rows,
                    &self.explorer_collapsed_folders,
                );
            } else {
                for ix in indices {
                    rows.push(ExplorerRow::Entry {
                        entry_ix: *ix,
                        depth: 0,
                    });
                }
            }
        }
        let rows = Arc::new(rows);
        *self.explorer_rows.borrow_mut() = Some((filter.to_string(), rows.clone()));
        rows
    }

    pub(in crate::git_panel) fn render_explorer_tab(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let filter = self.explorer_filter_text(cx);
        let entries = self.explorer_rows(&filter);

        let total_count = self.explorer_entries.len();
        let viewing_label = if total_count == 0 {
            "Loading…".to_string()
        } else {
            format!("Viewing {}", total_count)
        };

        let entries_for_list = entries.clone();

        v_flex()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .child(
                h_flex().px_3().py_1().justify_between().child(
                    Label::new(viewing_label)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(
                h_flex().px_3().pb_1().child(
                    div()
                        .w_full()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .child(self.explorer_filter.clone()),
                ),
            )
            .child(
                uniform_list(
                    "git-explorer-list",
                    entries.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let mut elements = Vec::with_capacity(range.end - range.start);
                        for ix in range {
                            let row = &entries_for_list[ix];
                            elements.push(this.render_explorer_row(
                                ix,
                                row,
                                &this.explorer_entries,
                                cx,
                            ));
                        }
                        elements
                    }),
                )
                .track_scroll(&self.explorer_scroll_handle)
                .flex_grow(1.0)
                .size_full(),
            )
    }
}
