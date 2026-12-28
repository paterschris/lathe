use super::*;

impl PullRequestPanel {
    /// Every selectable position, in the order the panel draws them: section by
    /// section, top to bottom. Section headers are labels and are left out, so
    /// the cursor steps over them and across section boundaries.
    fn selectable_positions(&self) -> Vec<(usize, usize)> {
        self.sections
            .iter()
            .enumerate()
            .filter(|(_, section)| !self.collapsed_sections.contains(&section.id))
            .flat_map(|(section_index, section)| {
                section
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.is_selectable())
                    .map(move |(row_index, _)| (section_index, row_index))
            })
            .collect()
    }

    /// Moves the cursor by `delta` positions. Stops at the ends rather than
    /// wrapping, matching the other list panels.
    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let positions = self.selectable_positions();
        if positions.is_empty() {
            return;
        }
        let current = self
            .selected
            .and_then(|selected| positions.iter().position(|position| *position == selected));
        let next = match current {
            Some(index) => (index as isize + delta).clamp(0, positions.len() as isize - 1) as usize,
            // With no cursor yet, entering from the top selects the first
            // position and entering from the bottom selects the last.
            None if delta > 0 => 0,
            None => positions.len() - 1,
        };
        self.select_position(positions[next], cx);
    }

    fn select_first(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.selectable_positions().first().copied() {
            self.select_position(position, cx);
        }
    }

    fn select_last(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.selectable_positions().last().copied() {
            self.select_position(position, cx);
        }
    }

    fn select_position(&mut self, position: (usize, usize), cx: &mut Context<Self>) {
        let (section_index, row_index) = position;
        self.selected = Some(position);
        if let Some(section) = self.sections.get(section_index) {
            section.scroll_handle.scroll_to_item(row_index);
        }
        cx.notify();
    }

    fn selected_summary(&self) -> Option<(usize, &PullRequestSummary)> {
        let (section_index, row_index) = self.selected?;
        let section = self.sections.get(section_index)?;
        Some((section_index, section.rows.get(row_index)?.pull_request()?))
    }

    fn confirm_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((section_index, row_index)) = self.selected else {
            return;
        };
        let row = self
            .sections
            .get(section_index)
            .and_then(|section| section.rows.get(row_index))
            .cloned();
        match row {
            Some(PanelRow::PullRequest(summary)) => {
                self.open_pull_request(section_index, summary, window, cx)
            }
            Some(PanelRow::LoadMore) => self.load_more(section_index, cx),
            _ => {}
        }
    }

    pub(super) fn open_pull_request(
        &mut self,
        section_index: usize,
        summary: PullRequestSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get(section_index) else {
            return;
        };
        let Some((provider, remote)) = section.host_context.as_ref() else {
            // Falling back to the host URL keeps the click useful even if the
            // host has been cleared mid-render.
            cx.open_url(summary.url.as_str());
            return;
        };
        let provider = provider.clone();
        let remote = ParsedGitRemote {
            owner: remote.owner.clone(),
            repo: remote.repo.clone(),
        };
        let number = summary.number;
        let repository_id = section.id;
        let row_index = section.rows.iter().position(|row| {
            row.pull_request()
                .is_some_and(|candidate| candidate.number == number)
        });
        self.opened_pr = Some((repository_id, number));
        // Opening a PR is what marks it seen, so the updated indicator clears
        // here rather than on the next refresh. A PR that changes again after
        // this point is flagged again.
        if let Some(section) = self.sections.get_mut(section_index) {
            section.updated_since_seen.remove(&number);
            section.rebuild_rows(self.sort);
        }
        if let Some(row_index) = row_index {
            self.selected = Some((section_index, row_index));
        }
        cx.notify();
        telemetry::lathe_feature_used(telemetry::LatheFeature::PullRequestReview);
        let workspace = self.workspace.clone();
        workspace
            .update(cx, |workspace, cx| {
                PullRequestView::open_or_refresh(workspace, provider, remote, number, window, cx);
            })
            .ok();
    }

    /// Clears a PR's updated indicator without opening it. A PR that changes
    /// again after this point is flagged again, exactly as if it had been
    /// opened.
    fn mark_pull_request_read(
        &mut self,
        section_index: usize,
        number: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get_mut(section_index) else {
            return;
        };
        if section.updated_since_seen.remove(&number) {
            cx.notify();
        }
    }

    pub(super) fn review_with_agent(
        &mut self,
        section_index: usize,
        summary: &PullRequestSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get(section_index) else {
            return;
        };
        let (repository_name, host_name) = match &section.host_context {
            Some((provider, remote)) => (remote.repo.as_ref().into(), provider.name().into()),
            None => (section.display_name.clone(), "the host".into()),
        };
        let pull_request = review_with_agent::PullRequestToReview {
            number: summary.number,
            title: summary.title.clone(),
            url: summary.url.to_string(),
            source_branch: summary.source_branch.clone(),
            target_branch: summary.target_branch.clone(),
            head_sha: None,
            repository_name,
            host_name,
        };
        // Reviewing it with an agent counts as reading it. By repository, not
        // section index: sections can reorder while the picker is open.
        let panel = cx.entity().downgrade();
        let repository_id = section.id;
        let number = summary.number;
        let on_started: review_with_agent::OnThreadStarted = Box::new(move |_, cx| {
            panel
                .update(cx, |panel, cx| {
                    panel.mark_read_in_repository(repository_id, number, cx);
                })
                .ok();
        });
        self.workspace
            .update(cx, |workspace, cx| {
                review_with_agent::open(workspace, pull_request, Some(on_started), window, cx);
            })
            .ok();
    }

    /// Clears a PR's updated indicator in the section for `repository_id`.
    pub(super) fn mark_read_in_repository(
        &mut self,
        repository_id: RepositoryId,
        number: u32,
        cx: &mut Context<Self>,
    ) {
        if let Some(section_index) = self
            .sections
            .iter()
            .position(|section| section.id == repository_id)
        {
            self.mark_pull_request_read(section_index, number, cx);
        }
    }

    /// Clears a PR's updated indicator in every section whose repository is
    /// `remote` on the host at `base_url`, such as after reviewing it from its
    /// pull request view.
    pub fn mark_read_for_remote(
        &mut self,
        base_url: &str,
        remote: &ParsedGitRemote,
        number: u32,
        cx: &mut Context<Self>,
    ) {
        let matching = self
            .sections
            .iter()
            .enumerate()
            .filter(|(_, section)| {
                section
                    .host_context
                    .as_ref()
                    .is_some_and(|(provider, section_remote)| {
                        section_remote.owner == remote.owner
                            && section_remote.repo == remote.repo
                            && provider.base_url().as_str() == base_url
                    })
            })
            .map(|(section_index, _)| section_index)
            .collect::<Vec<_>>();
        for section_index in matching {
            self.mark_pull_request_read(section_index, number, cx);
        }
    }

    /// Checks out the pull request's source branch in the repository the row
    /// belongs to.
    ///
    /// Runs `git switch`, which creates a local tracking branch when exactly one
    /// remote has the branch. A branch that has never been fetched fails here,
    /// and the host's error is surfaced verbatim because it names the fix.
    fn checkout_branch(
        &mut self,
        section_index: usize,
        branch: SharedString,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get(section_index) else {
            return;
        };
        let repository = section.repository.clone();
        let receiver = repository.update(cx, |repository, _| {
            repository.change_branch(branch.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| match result {
                Ok(Ok(())) => {
                    let message: SharedString = format!("Checked out {branch}").into();
                    this.workspace
                        .update(cx, |workspace, cx| {
                            let toast = notifications::status_toast::StatusToast::new(
                                message.clone(),
                                cx,
                                |this, _cx| this.dismiss_button(true),
                            );
                            workspace.toggle_status_toast(toast, cx);
                        })
                        .ok();
                }
                Ok(Err(error)) => {
                    this.surface_error(&format!("Could not check out {branch}"), &error, cx)
                }
                Err(error) => this.surface_error(
                    &format!("Could not check out {branch}"),
                    &anyhow::anyhow!(error),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn on_select_next(
        &mut self,
        _: &menu::SelectNext,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_selection(1, cx);
    }

    pub(super) fn on_select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_selection(-1, cx);
    }

    pub(super) fn on_select_first(
        &mut self,
        _: &menu::SelectFirst,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_first(cx);
    }

    pub(super) fn on_select_last(
        &mut self,
        _: &menu::SelectLast,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_last(cx);
    }

    pub(super) fn on_confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_selection(window, cx);
    }

    /// Secondary confirm (cmd-enter) opens on the host's website instead of in a
    /// Lathe tab, mirroring cmd-click on a row.
    pub(super) fn on_secondary_confirm(
        &mut self,
        _: &menu::SecondaryConfirm,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = self
            .selected_summary()
            .map(|(_, summary)| summary.url.to_string())
        {
            cx.open_url(&url);
        }
    }

    pub(super) fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh_all(cx);
    }

    pub(super) fn on_open_selected_in_browser(
        &mut self,
        _: &OpenSelectedInBrowser,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = self
            .selected_summary()
            .map(|(_, summary)| summary.url.to_string())
        {
            cx.open_url(&url);
        }
    }

    pub(super) fn on_checkout_selected_branch(
        &mut self,
        _: &CheckoutSelectedBranch,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((section_index, branch)) = self
            .selected_summary()
            .map(|(section_index, summary)| (section_index, summary.source_branch.clone()))
        {
            self.checkout_branch(section_index, branch, cx);
        }
    }
}

/// The per-row context menu. Every entry works on the row that was clicked
/// rather than the keyboard cursor, so right-clicking a row the cursor is not on
/// does what it looks like it does.
pub(super) fn row_context_menu(
    section_index: usize,
    summary: &PullRequestSummary,
    is_updated: bool,
    panel: WeakEntity<PullRequestPanel>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let url = summary.url.to_string();
    let branch = summary.source_branch.clone();
    let number = summary.number;
    let title = summary.title.clone();
    let summary = summary.clone();
    let agent_available = panel
        .upgrade()
        .and_then(|panel| panel.read(cx).workspace.upgrade())
        .is_some_and(|workspace| review_with_agent::is_available(workspace.read(cx), cx));
    ContextMenu::build(window, cx, move |menu, _window, _cx| {
        let summary = summary.clone();
        let panel_for_review = panel.clone();
        let open_url = url.clone();
        let copy_url = url.clone();
        let copy_branch = branch.clone();
        let checkout = branch.clone();
        let copy_title = format!("#{number} {title}");
        let panel_for_checkout = panel.clone();
        let panel_for_mark_read = panel;
        menu.entry("Open on Host Website", None, move |_window, cx| {
            cx.open_url(&open_url);
        })
        .when(agent_available, move |menu| {
            menu.entry("Review with Agent…", None, move |window, cx| {
                panel_for_review
                    .update(cx, |panel, cx| {
                        panel.review_with_agent(section_index, &summary, window, cx);
                    })
                    .ok();
            })
        })
        .separator()
        .entry("Copy Link", None, move |_window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
        })
        .entry("Copy Title", None, move |_window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_title.clone()));
        })
        .entry("Copy Branch Name", None, move |_window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_branch.to_string()));
        })
        .separator()
        .entry("Check Out Branch", None, move |_window, cx| {
            panel_for_checkout
                .update(cx, |panel, cx| {
                    panel.checkout_branch(section_index, checkout.clone(), cx);
                })
                .ok();
        })
        .when(is_updated, move |menu| {
            menu.separator()
                .entry("Mark as Read", None, move |_window, cx| {
                    panel_for_mark_read
                        .update(cx, |panel, cx| {
                            panel.mark_pull_request_read(section_index, number, cx);
                        })
                        .ok();
                })
        })
    })
}
