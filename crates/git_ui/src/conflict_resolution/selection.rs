use super::*;

impl ConflictResolutionView {
    pub(super) fn select_path(
        &mut self,
        path: RepoPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_path.as_ref() == Some(&path) {
            return;
        }
        self.selected_path = Some(path.clone());
        self.merge_editor = None;
        self._merge_editor_subscription = None;
        self.whole_file = None;
        self.body_message = None;
        self.merge_note = None;
        cx.notify();

        let Some(project_path) = self
            .repository
            .read(cx)
            .repo_path_to_project_path(&path, cx)
        else {
            self.body_message =
                Some(format!("{} is outside the project", path.as_unix_str()).into());
            return;
        };
        self._pending_open = Some(cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = Self::load_selection(&this, path.clone(), project_path, cx).await {
                log::error!("failed to open the merge editor: {error:?}");
                this.update(cx, |this, cx| {
                    if this.selected_path.as_ref() == Some(&path) {
                        this.body_message =
                            Some(format!("Couldn't open {}: {error:#}", path.as_unix_str()).into());
                        cx.notify();
                    }
                })
                .log_err();
            }
        }));
    }

    /// Loads the selected file's index versions, then shows either the
    /// whole-file choice or the merge editor, depending on the conflict.
    pub(super) async fn load_selection(
        this: &WeakEntity<Self>,
        path: RepoPath,
        project_path: ProjectPath,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let (project, repository) = this.read_with(cx, |this, _| {
            (this.project.clone(), this.repository.clone())
        })?;
        let receiver = repository.update(cx, |repository, _| {
            repository.load_conflict_stages(path.clone())
        });
        // Without the index versions the merge editor still works from the
        // markers, so a failure here isn't fatal. Pass along that the load was
        // tried so the merge editor doesn't repeat it.
        let stages = match receiver.await {
            Ok(Ok(stages)) => stages,
            Ok(Err(error)) => {
                log::warn!("failed to load conflict stages: {error:#}");
                ConflictStages::default()
            }
            Err(_) => ConflictStages::default(),
        };
        if stages.is_whole_file() {
            return this.update(cx, |this, cx| {
                if this.selected_path.as_ref() != Some(&path) {
                    return;
                }
                this.whole_file = Some(WholeFileConflict {
                    path,
                    stages,
                    resolving: false,
                    resolved: None,
                });
                cx.notify();
            });
        }

        // A resolved file that was deleted is gone from the worktree. Opening
        // it would create an empty buffer that saving would write back. Ask
        // the filesystem rather than the worktree, which doesn't track files
        // in unscanned (e.g. gitignored) directories.
        let local_file = project.read_with(cx, |project, cx| {
            project
                .is_local()
                .then(|| project.absolute_path(&project_path, cx))
                .flatten()
                .map(|abs_path| (project.fs().clone(), abs_path))
        });
        let exists = match local_file {
            Some((fs, abs_path)) => fs.is_file(&abs_path).await,
            None => true,
        };
        if !exists {
            return this.update(cx, |this, cx| {
                if this.selected_path.as_ref() == Some(&path) {
                    this.body_message =
                        Some(format!("{} has been deleted", path.as_unix_str()).into());
                    cx.notify();
                }
            });
        }

        let buffer = project
            .update(cx, |project, cx| project.open_buffer(project_path, cx))
            .await?;
        let git_store = project.read_with(cx, |project, _| project.git_store().clone());
        let conflict_set = git_store
            .update(cx, |git_store, cx| {
                git_store.open_conflict_set(buffer.clone(), cx)
            })
            .await;

        // Git can also skip the line merge for text, e.g. for a -merge or
        // merge=binary rule in .gitattributes. It then leaves ours in place
        // with no markers. Merge the versions line by line here instead, the
        // way git would have without the rule, so the file can be resolved
        // like any other. Only when it's still exactly ours: without markers
        // but with other content, it was resolved by hand already. The merge
        // only changes the buffer; the file on disk stays as git left it
        // until the user saves.
        let no_markers = conflict_set.read_with(cx, |conflict_set, _| {
            conflict_set.snapshot.conflicts.is_empty()
        });
        let merged = buffer.read_with(cx, |buffer, _| {
            let (Some(ours), Some(theirs)) = (&stages.ours, &stages.theirs) else {
                return None;
            };
            if !no_markers || stages.binary {
                return None;
            }
            let encoding = buffer.encoding();
            let ours = decode_stage(ours, encoding);
            if ours != buffer.text() {
                return None;
            }
            let theirs = decode_stage(theirs, encoding);
            let base = stages
                .base
                .as_ref()
                .map(|base| decode_stage(base, encoding))
                .unwrap_or_default();
            let merged = match diffy::MergeOptions::new()
                .set_conflict_style(diffy::ConflictStyle::Merge)
                .merge(&base, &ours, &theirs)
            {
                Ok(clean) => clean,
                Err(with_conflicts) => with_conflicts,
            };
            Some(merged)
        });
        let merged_here = merged.is_some();
        let conflict_set = match merged {
            Some(merged) => {
                buffer.update(cx, |buffer, cx| {
                    let len = buffer.len();
                    buffer.edit([(0..len, merged)], None, cx);
                });
                git_store
                    .update(cx, |git_store, cx| {
                        git_store.open_conflict_set(buffer.clone(), cx)
                    })
                    .await
            }
            None => conflict_set,
        };

        this.update_in(cx, |this, window, cx| {
            // A later selection may have superseded this load.
            if this.selected_path.as_ref() != Some(&path) {
                return;
            }
            let workspace = this.workspace.clone();
            let project = this.project.clone();
            let merge_editor = cx.new(|cx| {
                MergeEditorView::new(
                    buffer,
                    conflict_set,
                    project,
                    workspace,
                    Some(stages),
                    window,
                    cx,
                )
            });
            this._merge_editor_subscription =
                Some(cx.subscribe(&merge_editor, |_, _, event, cx| match event {
                    MergeEditorViewEvent::UpdateTab => {
                        cx.emit(ConflictResolutionViewEvent::UpdateTab);
                        cx.notify();
                    }
                    // Only merge-tool mode closes itself, and it is never
                    // embedded here.
                    MergeEditorViewEvent::Close => {}
                }));
            this.merge_editor = Some((path, merge_editor));
            this.merge_note = merged_here.then(|| {
                "Git didn't merge this file line by line, usually because of a -merge or \
                 merge=binary rule in .gitattributes. Lathe merged it here; the file on disk \
                 doesn't change until you save."
                    .into()
            });
            cx.notify();
        })?;
        Ok(())
    }
}
