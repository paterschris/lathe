//! Cherry-picks, reverts, merges and rebases, and resolving the conflicts they leave.

use super::*;

impl crate::git_store::Repository {
    pub fn cherry_pick(
        &mut self,
        commits: Vec<String>,
        no_commit: bool,
    ) -> oneshot::Receiver<Result<()>> {
        let label = format!("git cherry-pick {}", commits.join(" "));
        self.send_job(
            "cherry_pick",
            Some(label.into()),
            move |repo, _cx| async move {
                match repo {
                    RepositoryState::Local(LocalRepositoryState {
                        backend,
                        environment,
                        ..
                    }) => backend.cherry_pick(commits, no_commit, environment).await,
                    RepositoryState::Remote(_) => {
                        bail!("cherry-pick is not yet supported on remote projects")
                    }
                }
            },
        )
    }

    pub fn revert(
        &mut self,
        commits: Vec<String>,
        no_commit: bool,
        mainline: Option<u32>,
    ) -> oneshot::Receiver<Result<()>> {
        let label = format!("git revert {}", commits.join(" "));
        self.send_job("revert", Some(label.into()), move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState {
                    backend,
                    environment,
                    ..
                }) => {
                    backend
                        .revert(commits, no_commit, mainline, environment)
                        .await
                }
                RepositoryState::Remote(_) => {
                    bail!("revert is not yet supported on remote projects")
                }
            }
        })
    }

    pub fn merge(
        &mut self,
        commit: String,
        options: MergeOptions,
    ) -> oneshot::Receiver<Result<()>> {
        let label = format!("git merge {commit}");
        self.send_job("merge", Some(label.into()), move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState {
                    backend,
                    environment,
                    ..
                }) => backend.merge(commit, options, environment).await,
                RepositoryState::Remote(_) => {
                    bail!("merge is not yet supported on remote projects")
                }
            }
        })
    }

    pub fn commits_in_range(
        &mut self,
        range: String,
    ) -> oneshot::Receiver<Result<Vec<CommitSummary>>> {
        let label: SharedString = format!("git log {range}").into();
        self.send_job(
            "commits_in_range",
            Some(label),
            move |repo, _cx| async move {
                match repo {
                    RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                        backend.commits_in_range(range).await
                    }
                    RepositoryState::Remote(_) => {
                        bail!("listing commits in a range is not yet supported on remote projects")
                    }
                }
            },
        )
    }

    pub fn rebase(
        &mut self,
        upstream: String,
        options: RebaseOptions,
    ) -> oneshot::Receiver<Result<()>> {
        let label = format!("git rebase {upstream}");
        self.send_job("rebase", Some(label.into()), move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState {
                    backend,
                    environment,
                    ..
                }) => backend.rebase(upstream, options, environment).await,
                RepositoryState::Remote(_) => {
                    bail!("rebase is not yet supported on remote projects")
                }
            }
        })
    }

    pub fn rebase_interactive(
        &mut self,
        upstream: String,
        todo: Vec<RebaseTodoEntry>,
    ) -> oneshot::Receiver<Result<()>> {
        let label: SharedString = format!("git rebase -i {upstream}").into();
        self.send_job(
            "rebase_interactive",
            Some(label),
            move |repo, _cx| async move {
                match repo {
                    RepositoryState::Local(LocalRepositoryState {
                        backend,
                        environment,
                        ..
                    }) => {
                        backend
                            .rebase_interactive(upstream, todo, environment)
                            .await
                    }
                    RepositoryState::Remote(_) => {
                        bail!("interactive rebase is not yet supported on remote projects")
                    }
                }
            },
        )
    }

    pub fn rebase_action(
        &mut self,
        action: RebaseInProgressAction,
    ) -> oneshot::Receiver<Result<()>> {
        let label: SharedString = match action {
            RebaseInProgressAction::Continue => "git rebase --continue".into(),
            RebaseInProgressAction::Skip => "git rebase --skip".into(),
            RebaseInProgressAction::Abort => "git rebase --abort".into(),
        };
        self.send_job("rebase_action", Some(label), move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState {
                    backend,
                    environment,
                    ..
                }) => backend.rebase_action(action, environment).await,
                RepositoryState::Remote(_) => {
                    bail!("rebase actions are not yet supported on remote projects")
                }
            }
        })
    }

    /// The merge/rebase/cherry-pick/revert this repository is part-way through,
    /// if any.
    pub fn operation_in_progress(
        &mut self,
    ) -> oneshot::Receiver<Result<Option<ConflictingOperation>>> {
        self.send_job("operation_in_progress", None, move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                    backend.operation_in_progress().await
                }
                RepositoryState::Remote(_) => Ok(None),
            }
        })
    }

    /// The index's base/ours/theirs versions of an unmerged path.
    pub fn load_conflict_stages(
        &mut self,
        path: RepoPath,
    ) -> oneshot::Receiver<Result<ConflictStages>> {
        self.send_job("load_conflict_stages", None, move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                    backend.load_conflict_stages(path).await
                }
                // Not yet proxied to remote hosts. No stages tells the merge
                // editor to fall back to the conflict markers.
                RepositoryState::Remote(_) => Ok(ConflictStages::default()),
            }
        })
    }

    /// Branch names for the ours and theirs sides of the operation in
    /// progress, for labeling the merge editor's panes.
    pub fn conflict_side_names(&mut self) -> oneshot::Receiver<Result<ConflictSideNames>> {
        self.send_job("conflict_side_names", None, move |repo, _cx| async move {
            match repo {
                RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                    backend.conflict_side_names().await
                }
                // Not yet proxied to remote hosts; the panes fall back to the
                // names in the conflict markers.
                RepositoryState::Remote(_) => Ok(ConflictSideNames::default()),
            }
        })
    }

    /// Settles a conflict over a whole file by keeping one side's version or
    /// deleting the file, and marks it resolved.
    pub fn resolve_whole_file(
        &mut self,
        path: RepoPath,
        resolution: WholeFileResolution,
    ) -> oneshot::Receiver<Result<()>> {
        let label: SharedString = match resolution {
            WholeFileResolution::KeepOurs => "git checkout --ours".into(),
            WholeFileResolution::KeepTheirs => "git checkout --theirs".into(),
            WholeFileResolution::Delete => "git rm".into(),
        };
        self.send_job(
            "resolve_whole_file",
            Some(label),
            move |repo, _cx| async move {
                match repo {
                    RepositoryState::Local(LocalRepositoryState {
                        backend,
                        environment,
                        ..
                    }) => {
                        backend
                            .resolve_whole_file(path, resolution, environment)
                            .await
                    }
                    RepositoryState::Remote(_) => {
                        bail!("resolving conflicts is not yet supported on remote projects")
                    }
                }
            },
        )
    }

    pub fn resolve_operation(
        &mut self,
        operation: ConflictingOperation,
        action: ConflictResolutionAction,
    ) -> oneshot::Receiver<Result<()>> {
        let label: SharedString = match operation.subcommand() {
            Some(subcommand) => format!("git {subcommand} {}", action.flag()).into(),
            None => format!("git {operation}").into(),
        };
        self.send_job(
            "resolve_operation",
            Some(label),
            move |repo, _cx| async move {
                match repo {
                    RepositoryState::Local(LocalRepositoryState {
                        backend,
                        environment,
                        ..
                    }) => {
                        backend
                            .resolve_operation(operation, action, environment)
                            .await
                    }
                    RepositoryState::Remote(_) => {
                        bail!("resolving conflicts is not yet supported on remote projects")
                    }
                }
            },
        )
    }
}
