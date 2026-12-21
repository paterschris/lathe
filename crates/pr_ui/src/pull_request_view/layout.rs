use super::*;

impl PullRequestView {
    /// The merge / draft / close actions, collapsed into a single menu for a
    /// viewer who did not open the pull request. Entries that are unavailable
    /// are shown disabled rather than omitted, so the menu's shape does not
    /// change depending on mergeability.
    pub(super) fn render_author_actions_menu(
        &self,
        detail: &PullRequestDetail,
        merge_enabled: bool,
        actions_enabled: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let supports_drafts = self.provider.supports_draft_pull_requests();
        let close_verb = self.provider.close_verb();
        let is_open = matches!(detail.state, PullRequestState::Open);
        let is_draft = detail.is_draft;

        PopoverMenu::new("pr-author-actions")
            .trigger(
                Button::new("pr-author-actions-trigger", "More")
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .tooltip(ui::Tooltip::text("Merge, draft and close actions")),
            )
            .menu(move |window, cx| {
                let view = view.clone();
                Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let mut menu = menu
                        .item(
                            ContextMenuEntry::new("Merge")
                                .disabled(!merge_enabled)
                                .handler({
                                    let view = view.clone();
                                    move |_window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.merge(PullRequestMergeMethod::Merge, cx);
                                        })
                                        .ok();
                                    }
                                }),
                        )
                        .item(
                            ContextMenuEntry::new("Squash & merge")
                                .disabled(!merge_enabled)
                                .handler({
                                    let view = view.clone();
                                    move |_window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.merge(PullRequestMergeMethod::Squash, cx);
                                        })
                                        .ok();
                                    }
                                }),
                        );
                    if supports_drafts && is_open {
                        let label = if is_draft {
                            "Mark ready for review"
                        } else {
                            "Convert to draft"
                        };
                        menu = menu.separator().item(
                            ContextMenuEntry::new(label)
                                .disabled(!actions_enabled)
                                .handler({
                                    let view = view.clone();
                                    move |_window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.set_draft(!is_draft, cx);
                                        })
                                        .ok();
                                    }
                                }),
                        );
                    }
                    if is_open {
                        menu = menu.separator().item(
                            ContextMenuEntry::new(close_verb)
                                .disabled(!actions_enabled)
                                .handler(move |_window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.close_pull_request(cx);
                                    })
                                    .ok();
                                }),
                        );
                    }
                    menu
                }))
            })
    }

    /// Opens the reviewer picker, which lists the people the host will accept
    /// rather than making the user recall an exact handle.
    pub(super) fn start_add_reviewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let view = cx.entity().downgrade();
        let workspace_id = self.workspace.entity_id();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    crate::reviewer_picker::ReviewerPicker::new(
                        provider,
                        remote,
                        view,
                        workspace_id,
                        window,
                        cx,
                    )
                });
            })
            .ok();
    }

    pub(super) fn start_review_with_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let pull_request = crate::review_with_agent::PullRequestToReview {
            number: detail.number,
            title: detail.title.clone(),
            url: detail.url.to_string(),
            source_branch: detail.source_branch.clone(),
            target_branch: detail.target_branch.clone(),
            head_sha: (!detail.head_sha.is_empty()).then(|| detail.head_sha.clone()),
            repository_name: self.remote.repo.as_ref().into(),
            host_name: self.provider.name().into(),
        };
        // Reviewing it with an agent counts as reading it, in the panel too:
        // a view opened from the picker didn't clear it there.
        let workspace = self.workspace.clone();
        let base_url = self.provider.base_url().to_string();
        let remote = clone_remote(&self.remote);
        let number = detail.number;
        let on_started: crate::review_with_agent::OnThreadStarted = Box::new(move |_, cx| {
            let Some(panel) = workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).panel::<crate::PullRequestPanel>(cx))
            else {
                return;
            };
            panel.update(cx, |panel, cx| {
                panel.mark_read_for_remote(&base_url, &remote, number, cx);
            });
        });
        self.workspace
            .update(cx, |workspace, cx| {
                crate::review_with_agent::open(
                    workspace,
                    pull_request,
                    Some(on_started),
                    window,
                    cx,
                );
            })
            .ok();
    }

    fn render_body(&self, window: &Window, cx: &App) -> AnyElement {
        match &self.description_md {
            Some(markdown) => MarkdownElement::new(markdown.clone(), pr_markdown_style(window, cx))
                .into_any_element(),
            None => Empty.into_any_element(),
        }
    }

    /// Lazily builds the diff editor over the multibuffer prepared in `refresh`,
    /// inserting the resolved inline comments as block decorations. Done here,
    /// rather than in `refresh`, because `Editor::for_multibuffer` needs the
    /// `Window`, which `render` has but the windowless `refresh` task does not.
    pub(super) fn ensure_diff_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff_editor.is_some() {
            return;
        }
        let Some(multibuffer) = self.diff_multibuffer.clone() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let language_registry = project.read(cx).languages().clone();

        // Build a Markdown entity for every comment up front, with the view's own
        // context, so the entities can be kept alive and observed for async parse
        // completion (see `_comment_md_subscriptions`).
        let weak_view = cx.weak_entity();
        let mut markdowns: Vec<Entity<Markdown>> = Vec::new();
        let rendered_threads: Vec<(Anchor, u64, bool, Vec<(ThreadComment, Entity<Markdown>)>)> =
            self.comment_threads
                .clone()
                .into_iter()
                .map(|thread| {
                    let comments = thread
                        .comments
                        .into_iter()
                        .map(|comment| {
                            let markdown = cx.new(|cx| {
                                Markdown::new(
                                    comment.body.clone(),
                                    Some(language_registry.clone()),
                                    None,
                                    cx,
                                )
                            });
                            markdowns.push(markdown.clone());
                            (comment, markdown)
                        })
                        .collect::<Vec<_>>();
                    (thread.anchor, thread.root_id, thread.resolved, comments)
                })
                .collect();

        let editor = cx.new(|cx| {
            let mut editor = Editor::for_multibuffer(multibuffer, Some(project), window, cx);
            editor.disable_inline_diagnostics();
            editor.set_show_bookmarks(false, cx);
            editor.set_show_breakpoints(false, cx);
            editor.set_expand_all_diff_hunks(cx);
            editor.set_show_pr_comment_gutter_button(true, cx);
            if !rendered_threads.is_empty() {
                let blocks = rendered_threads
                    .into_iter()
                    .map(|(anchor, root_id, resolved, comments)| {
                        let weak_view = weak_view.clone();
                        BlockProperties {
                            placement: BlockPlacement::Below(anchor),
                            // A concrete height (not `None`) is required: the
                            // editor only re-measures and grows blocks whose
                            // height is `Some`. A `None`-height block stays pinned
                            // at one row, so the comment markdown overflows and
                            // overlaps the rows below it.
                            height: Some(1),
                            style: BlockStyle::Flex,
                            render: Arc::new(move |block_cx| {
                                render_comment_thread(
                                    &comments, root_id, resolved, &weak_view, block_cx,
                                )
                            }),
                            priority: 0,
                        }
                    })
                    .collect::<Vec<_>>();
                editor.insert_blocks(blocks, None, cx);
            }
            editor
        });

        // Markdown parses asynchronously; when a parse finishes, re-lay-out the
        // diff editor so its comment blocks grow to fit. Notify the *editor*, not
        // the whole view: notifying the view would re-render its workspace tab on
        // every one of these (one per comment), which reads as the tab flickering.
        // The editor re-render is contained to the diff content.
        let editor_handle = editor.downgrade();
        self._comment_md_subscriptions = markdowns
            .iter()
            .map(|markdown| {
                let editor_handle = editor_handle.clone();
                cx.observe(markdown, move |_this, _markdown, cx| {
                    editor_handle.update(cx, |_editor, cx| cx.notify()).ok();
                })
            })
            .collect();
        self._comment_markdowns = markdowns;
        self._diff_editor_subscription =
            Some(cx.subscribe_in(&editor, window, Self::handle_diff_editor_event));
        self.diff_editor = Some(editor);
    }

    /// Scrolls the diff to the target `reveal` asked for, once the diff has
    /// loaded and its editor exists. When the load fails, the view already
    /// says why, and the target is kept so a reload that works (such as after
    /// reconnecting the account) still scrolls to it. A file a cleanly loaded
    /// diff doesn't show gets a toast, so the request never silently does
    /// nothing.
    pub(super) fn apply_pending_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(target) = self.pending_reveal.as_ref() else {
            return;
        };
        let file = find_reveal_file(
            self.diff_file_maps.iter().map(|file| file.path.as_str()),
            &target.path,
        )
        .and_then(|index| self.diff_file_maps.get(index));
        let shown = file
            .zip(self.diff_editor.clone())
            .and_then(|(file, editor)| {
                let multibuffer = self.diff_multibuffer.as_ref()?;
                let row = reveal_row(file.full_content, &file.line_to_row, target.line);
                let buffer = file.buffer.read(cx).snapshot();
                let row = row.min(buffer.max_point().row);
                let text_anchor = buffer.anchor_before(Point::new(row, 0));
                let anchor = multibuffer
                    .read(cx)
                    .snapshot(cx)
                    .anchor_in_buffer(text_anchor)?;
                Some((editor, anchor))
            });
        let load_failed =
            self.diff_error.is_some() || self.error.is_some() || self.auth_error_host.is_some();
        let Some((editor, anchor)) = shown else {
            if load_failed {
                return;
            }
            let message: SharedString =
                format!("{} isn't in the diff of PR #{}.", target.path, self.number).into();
            self.pending_reveal = None;
            // Deferred: this runs while the view renders.
            let workspace = self.workspace.clone();
            cx.defer(move |cx| surface_toast(&workspace, message, cx));
            return;
        };
        self.pending_reveal = None;
        editor.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| selections.select_anchor_ranges([anchor..anchor]),
            );
        });
        window.focus(&editor.focus_handle(cx), cx);
    }

    /// Lists what the diff below leaves out, so a partial diff never reads as the
    /// whole pull request: a load error (when review comments still produced an
    /// editor), files the host didn't return, and files that couldn't be shown.
    fn render_diff_notices(
        &self,
        detail: &PullRequestDetail,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        const MAX_LISTED_FILES: usize = 20;
        if self.loading {
            return None;
        }
        let mut notices: Vec<(SharedString, Color)> = Vec::new();
        if let Some(error) = self.diff_error.as_ref()
            && self.diff_editor.is_some()
        {
            notices.push((
                format!("Couldn't load this pull request's changes: {error}").into(),
                Color::Error,
            ));
        }
        let returned_files = self.diff_files.len();
        let changed_files = detail.changed_files as usize;
        if self.diff_error.is_none() && changed_files > returned_files {
            notices.push((
                format!(
                    "The host returned {returned_files} of {changed_files} changed files; the rest aren't shown."
                )
                .into(),
                Color::Warning,
            ));
        }
        if !self.skipped_diff_files.is_empty() {
            let count = self.skipped_diff_files.len();
            notices.push((
                format!(
                    "{count} changed {} not shown below:",
                    if count == 1 { "file is" } else { "files are" }
                )
                .into(),
                Color::Warning,
            ));
            for skipped in self.skipped_diff_files.iter().take(MAX_LISTED_FILES) {
                notices.push((
                    format!("    {}: {}", skipped.path, skipped.reason).into(),
                    Color::Muted,
                ));
            }
            if count > MAX_LISTED_FILES {
                notices.push((
                    format!("    and {} more", count - MAX_LISTED_FILES).into(),
                    Color::Muted,
                ));
            }
        }
        if notices.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .px_4()
                .py_2()
                .gap_0p5()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .children(
                    notices
                        .into_iter()
                        .map(|(text, color)| Label::new(text).size(LabelSize::Small).color(color)),
                )
                .into_any_element(),
        )
    }

    /// Bitbucket's PR detail endpoint omits additions/deletions/file counts, so
    /// fall back to counting them from the parsed unified diff for the header.
    pub(super) fn computed_diff_stats(&self) -> (usize, u32, u32) {
        let mut additions = 0u32;
        let mut deletions = 0u32;
        for file in &self.diff_files {
            for hunk in &file.hunks {
                for line in &hunk.lines {
                    match line {
                        ParsedDiffLine::Addition(_) => additions += 1,
                        ParsedDiffLine::Deletion(_) => deletions += 1,
                        ParsedDiffLine::Context(_) => {}
                    }
                }
            }
        }
        (self.diff_files.len(), additions, deletions)
    }
}

impl Render for PullRequestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_diff_editor(window, cx);
        self.apply_pending_reveal(window, cx);
        if self.loading && self.detail.is_none() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(format!("Loading PR #{}…", self.number)))
                .into_any_element();
        }

        if let Some(host) = self.auth_error_host.clone()
            && self.detail.is_none()
        {
            let host_for_action = host.to_string();
            let display = host_display_name(cx, &host);
            return v_flex()
                .size_full()
                .p_4()
                .gap_2()
                .child(Label::new("Connection expired").color(Color::Error))
                .child(
                    Label::new(format!(
                        "Your {display} sign-in is no longer valid. \
                         Reconnect to reload this pull request."
                    ))
                    .color(Color::Muted)
                    .size(LabelSize::Small),
                )
                .child(
                    Button::new("pull-request-view-reconnect", "Reconnect").on_click(cx.listener(
                        move |_, _, window, cx| {
                            window.dispatch_action(
                                Box::new(zed_actions::ConnectGitHost {
                                    host: host_for_action.clone(),
                                }),
                                cx,
                            );
                        },
                    )),
                )
                .into_any_element();
        }

        if let Some(error) = self.error.clone()
            && self.detail.is_none()
        {
            return v_flex()
                .size_full()
                .p_4()
                .gap_2()
                .child(
                    Label::new(format!("Failed to load PR #{}", self.number)).color(Color::Error),
                )
                .child(Label::new(error).color(Color::Muted).size(LabelSize::Small))
                .into_any_element();
        }

        let Some(detail) = self.detail.as_ref() else {
            return Empty.into_any_element();
        };

        let in_flight = self.in_flight_action;
        let description = self
            .description_md
            .is_some()
            .then(|| self.render_body(window, cx));
        let header = self.render_header(detail, in_flight, description, cx);
        let editor_bg = cx.theme().colors().editor_background;
        let diff_editor = self.diff_editor.clone();
        let empty_diff_message: SharedString = if self.loading {
            "Loading changes…".into()
        } else if let Some(error) = self.diff_error.clone() {
            format!("Couldn't load this pull request's changes: {error}").into()
        } else if !self.diff_files.is_empty() {
            format!(
                "None of the {} changed files can be shown here.",
                self.diff_files.len()
            )
            .into()
        } else {
            "No file changes to display.".into()
        };
        let diff_failed = !self.loading && self.diff_error.is_some();
        let notices = self.render_diff_notices(detail, cx);

        v_flex()
            .size_full()
            .bg(editor_bg)
            .child(header)
            .child(Divider::horizontal())
            .children(notices)
            // Inline comments render anchored inside the diff editor itself; the
            // description now lives in the header strip above the action buttons.
            .map(|this| match diff_editor {
                Some(editor) => this.child(div().flex_1().min_h_0().w_full().child(editor)),
                None => this.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(Label::new(empty_diff_message).color(if diff_failed {
                            Color::Error
                        } else {
                            Color::Muted
                        })),
                ),
            })
            .into_any_element()
    }
}
