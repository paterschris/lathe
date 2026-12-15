use super::*;

impl PullRequestView {
    pub(super) fn submit_review(
        &mut self,
        verdict: PullRequestReviewVerdict,
        cx: &mut Context<Self>,
    ) {
        if self.in_flight_action {
            return;
        }
        let label: SharedString = match verdict {
            PullRequestReviewVerdict::Approve => "Approved pull request".into(),
            PullRequestReviewVerdict::RequestChanges => "Requested changes on pull request".into(),
            PullRequestReviewVerdict::Comment => "Posted review comment".into(),
        };
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.in_flight_action = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = provider
                .submit_review(&remote, number, verdict, None, auth, http_client)
                .await;
            this.update(cx, |this, cx| {
                this.in_flight_action = false;
                match result {
                    Ok(()) => surface_toast(&workspace, label, cx),
                    Err(error) => {
                        surface_toast(&workspace, action_error_message("Review", &error, cx), cx);
                    }
                }
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        });
        self._action_task = Some(task);
    }

    /// Retract the viewer's own approval / requested-changes. Called when they
    /// click a review button they've already submitted, making those buttons act
    /// as toggles rather than re-submitting the same verdict.
    pub(super) fn retract_review(
        &mut self,
        verdict: PullRequestReviewVerdict,
        cx: &mut Context<Self>,
    ) {
        if self.in_flight_action {
            return;
        }
        let label: SharedString = match verdict {
            PullRequestReviewVerdict::Approve => "Removed approval".into(),
            PullRequestReviewVerdict::RequestChanges => "Removed requested changes".into(),
            PullRequestReviewVerdict::Comment => "Removed review".into(),
        };
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.in_flight_action = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = provider
                .remove_review(&remote, number, verdict, auth, http_client)
                .await;
            this.update(cx, |this, cx| {
                this.in_flight_action = false;
                match result {
                    Ok(()) => surface_toast(&workspace, label, cx),
                    Err(error) => {
                        surface_toast(&workspace, action_error_message("Review", &error, cx), cx);
                    }
                }
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        });
        self._action_task = Some(task);
    }

    /// Closes the pull request without merging. The host's own verb is used in
    /// the toast, since Bitbucket calls this declining.
    pub(super) fn close_pull_request(&mut self, cx: &mut Context<Self>) {
        let verb = self.provider.close_verb();
        self.run_state_action(
            format!("{verb}d pull request").into(),
            "Close",
            move |provider, remote, number, auth, http_client| {
                Box::pin(async move {
                    provider
                        .close_pull_request(&remote, number, auth, http_client)
                        .await
                })
            },
            cx,
        );
    }

    pub(super) fn reopen_pull_request(&mut self, cx: &mut Context<Self>) {
        self.run_state_action(
            "Reopened pull request".into(),
            "Reopen",
            move |provider, remote, number, auth, http_client| {
                Box::pin(async move {
                    provider
                        .reopen_pull_request(&remote, number, auth, http_client)
                        .await
                })
            },
            cx,
        );
    }

    pub(super) fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        let label: SharedString = if draft {
            "Converted to draft".into()
        } else {
            "Marked ready for review".into()
        };
        self.run_state_action(
            label,
            "Draft update",
            move |provider, remote, number, auth, http_client| {
                Box::pin(async move {
                    provider
                        .set_pull_request_draft(&remote, number, draft, auth, http_client)
                        .await
                })
            },
            cx,
        );
    }

    pub fn request_reviewers(&mut self, reviewers: Vec<SharedString>, cx: &mut Context<Self>) {
        if reviewers.is_empty() {
            return;
        }
        self.run_state_action(
            "Requested review".into(),
            "Request review",
            move |provider, remote, number, auth, http_client| {
                Box::pin(async move {
                    provider
                        .request_reviewers(&remote, number, reviewers, auth, http_client)
                        .await
                })
            },
            cx,
        );
    }

    /// Shared plumbing for the actions that change a pull request's state:
    /// resolve auth, call the host, toast the outcome, then reload so the header
    /// reflects what actually happened rather than what was requested.
    fn run_state_action<F>(
        &mut self,
        success: SharedString,
        action_label: &'static str,
        call: F,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(
                Arc<dyn GitHostingProvider + Send + Sync>,
                ParsedGitRemote,
                u32,
                Option<GitHostAuth>,
                Arc<dyn HttpClient>,
            )
                -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
            + Send
            + 'static,
    {
        if self.in_flight_action {
            return;
        }
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.in_flight_action = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = call(provider, remote, number, auth, http_client).await;
            this.update(cx, |this, cx| {
                this.in_flight_action = false;
                match result {
                    Ok(()) => {
                        surface_toast(&workspace, success.clone(), cx);
                        this.refresh(cx);
                    }
                    Err(error) => surface_toast(
                        &workspace,
                        action_error_message(action_label, &error, cx),
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        });
        self._action_task = Some(task);
    }

    pub(super) fn merge(&mut self, method: PullRequestMergeMethod, cx: &mut Context<Self>) {
        if self.in_flight_action {
            return;
        }
        let method_label = match method {
            PullRequestMergeMethod::Merge => "merge commit",
            PullRequestMergeMethod::Squash => "squash",
            PullRequestMergeMethod::Rebase => "rebase",
        };
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.in_flight_action = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = provider
                .merge_pull_request(&remote, number, method, auth, http_client)
                .await;
            this.update(cx, |this, cx| {
                this.in_flight_action = false;
                match result {
                    Ok(()) => surface_toast(
                        &workspace,
                        format!("Merged PR #{number} via {method_label}").into(),
                        cx,
                    ),
                    Err(error) => {
                        surface_toast(&workspace, action_error_message("Merge", &error, cx), cx)
                    }
                }
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        });
        self._action_task = Some(task);
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        self.loading = true;
        self.error = None;
        self.auth_error_host = None;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let detail_fut =
                provider.get_pull_request(&remote, number, auth.clone(), http_client.clone());
            let comments_fut = provider.get_pull_request_comments(
                &remote,
                number,
                auth.clone(),
                http_client.clone(),
            );
            let diff_fut =
                provider.get_pull_request_diff(&remote, number, auth.clone(), http_client.clone());
            let (detail, comments, diff) =
                futures::future::join3(detail_fut, comments_fut, diff_fut).await;
            let (files, mut diff_error) = match diff {
                Ok(text) => (parse_unified_diff(&text), None),
                Err(error) => {
                    log::warn!("loading PR #{number} diff failed: {error:?}");
                    (Vec::new(), Some(SharedString::from(format!("{error:#}"))))
                }
            };
            let comments = match comments {
                Ok(comments) => comments,
                Err(error) => {
                    // Comments failing is non-fatal; the header still renders.
                    log::warn!("loading PR #{number} comments failed: {error:?}");
                    Vec::new()
                }
            };
            // Read the project here, inside the async task, rather than in the
            // synchronous body of `refresh`: `refresh` is called from `new`
            // while the workspace is still being updated (the item is opened
            // inside `workspace.update`), and reading the workspace during that
            // update panics with a reentrant borrow.
            let project = this
                .update(cx, |this, cx| {
                    this.workspace
                        .upgrade()
                        .map(|workspace| workspace.read(cx).project().clone())
                })
                .ok()
                .flatten();
            // Everything needed to fetch full file content on demand, so review
            // comments on unchanged lines can be anchored to their exact line.
            let mut build_context = DiffBuildContext {
                provider: provider.clone(),
                remote: clone_remote(&remote),
                head_sha: detail
                    .as_ref()
                    .ok()
                    .map(|detail| detail.head_sha.to_string()),
                base_sha: detail
                    .as_ref()
                    .ok()
                    .map(|detail| detail.base_sha.to_string()),
                unpatched_base: None,
                auth,
                http_client,
            };
            build_context.unpatched_base = unpatched_base_revision(&files, &build_context).await;
            // Build a read-only multibuffer of per-file diffs so the editor can
            // render them with the gutter, syntax highlighting, and red/green
            // styling the git panel uses for staged changes. Files that carry
            // review comments are built from full content (windowed to the
            // relevant rows) so the comments anchor to their exact line.
            let mut built = BuiltDiff {
                multibuffer: None,
                file_maps: Vec::new(),
                skipped: Vec::new(),
            };
            if let Some(project) = project
                && (!files.is_empty() || !comments.is_empty())
            {
                match build_diff_multibuffer(&files, &comments, &build_context, project, cx).await {
                    Ok(result) => built = result,
                    Err(error) => {
                        log::warn!("building PR #{number} diff failed: {error:?}");
                        diff_error.get_or_insert_with(|| format!("{error:#}").into());
                    }
                }
            }
            let BuiltDiff {
                multibuffer,
                file_maps,
                skipped,
            } = built;
            this.update(cx, |this, cx| {
                let language_registry = this
                    .workspace
                    .upgrade()
                    .map(|workspace| workspace.read(cx).project().read(cx).languages().clone());
                match detail {
                    Ok(detail) => {
                        this.description_md = if detail.body.is_empty() {
                            None
                        } else {
                            let body = detail.body.clone();
                            Some(cx.new(|cx| Markdown::new(body, language_registry, None, cx)))
                        };
                        this.detail = Some(detail);
                    }
                    Err(e) => match e.downcast_ref::<git::PullRequestAuthError>() {
                        Some(auth_error) => this.auth_error_host = Some(auth_error.host.clone()),
                        None => this.error = Some(format!("{e}").into()),
                    },
                }
                this.comment_threads =
                    resolve_comment_threads(&comments, &file_maps, multibuffer.as_ref(), cx);
                this.diff_file_maps = file_maps;
                this.diff_files = files;
                this.diff_error = diff_error;
                this.skipped_diff_files = skipped;
                this.diff_multibuffer = multibuffer;
                this.diff_editor = None;
                // The diff editor is rebuilt by `ensure_diff_editor`, so drop any
                // open new-comment composer and its subscription to the old editor.
                this._diff_editor_subscription = None;
                this.new_comment = None;
                this.new_comment_editor = None;
                this.new_comment_in_flight = false;
                this._new_comment_task = None;
                this.loading = false;
                cx.notify();
            })
            .ok();
        });
        self._load_task = Some(task);
    }
}
