//! Rendering repository sections and their pull request rows.

use super::*;

impl PullRequestPanel {
    pub(super) fn render_section(
        &self,
        section_index: usize,
        fills_remaining: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(section) = self.sections.get(section_index) else {
            return div().into_any_element();
        };
        let is_collapsed = self.collapsed_sections.contains(&section.id);
        let id = section.id;
        let state = section.state.clone();
        let display_name = section.display_name.clone();
        let account_login = self.section_account_login(section, cx);
        let count = section.total();
        let loading = matches!(state, LoadState::Loading);
        let list_id: SharedString = format!("pull-request-panel-rows-{}", section.id.0).into();

        let body = match state {
            LoadState::Idle | LoadState::Loading => {
                Self::render_message("Loading pull requests…", Color::Muted, None)
                    .into_any_element()
            }
            LoadState::Loaded(loaded) => {
                if loaded.is_empty() {
                    let queried = section
                        .host_context
                        .as_ref()
                        .map(|(_, remote)| format!("{}/{}", remote.owner, remote.repo));
                    let empty_message = if self.reviewing {
                        "No pull requests are waiting on your review"
                    } else {
                        match self.filter {
                            StateFilter::Open => "No open pull requests",
                            StateFilter::Closed => "No closed pull requests",
                            StateFilter::Merged => "No merged pull requests",
                            StateFilter::All => "No pull requests",
                        }
                    };
                    Self::render_message(
                        empty_message,
                        Color::Muted,
                        queried.map(|repo| format!("in {repo}").into()),
                    )
                    .into_any_element()
                } else {
                    let rows = section.rows.clone();
                    let rendered_rows: Vec<AnyElement> = rows
                        .iter()
                        .enumerate()
                        .map(|(index, row)| match row {
                            PanelRow::Header(label) => {
                                render_section_header(label.clone()).into_any_element()
                            }
                            PanelRow::PullRequest(summary) => {
                                self.render_row(section_index, index, summary.clone(), cx)
                            }
                            PanelRow::LoadMore => self.render_load_more(section_index, index, cx),
                        })
                        .collect();
                    v_flex()
                        .id(list_id)
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&section.scroll_handle)
                        .children(rendered_rows)
                        // Fills the space below the last row so a click there
                        // deselects, which uncovers the selected row's review
                        // tint. It collapses to nothing once the rows overflow.
                        .child(
                            div()
                                .id(("pull-request-panel-empty-space", section_index))
                                .w_full()
                                .flex_1()
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    if this.selected.take().is_some() {
                                        cx.notify();
                                    }
                                })),
                        )
                        .into_any_element()
                }
            }
            LoadState::NoHost {
                reason,
                connect_host,
            } => Self::render_message("No connected host", Color::Muted, Some(reason))
                .when_some(connect_host, |this, host| {
                    let display = crate::pull_request_view::host_display_name(cx, &host);
                    this.child(
                        Button::new(
                            ("pull-request-panel-connect", section_index),
                            format!("Connect {display}"),
                        )
                        .on_click(cx.listener(move |_, _, window, cx| {
                            window.dispatch_action(
                                Box::new(zed_actions::ConnectGitHost { host: host.clone() }),
                                cx,
                            );
                        })),
                    )
                })
                .into_any_element(),
            LoadState::Failed(failure) => {
                Self::render_message(failure.summary.clone(), Color::Error, Some(failure.detail))
                    .child(
                        Button::new(("pull-request-panel-retry", section_index), "Try Again")
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.refresh_section(section_index, RefreshMode::Interactive, cx)
                            })),
                    )
                    .into_any_element()
            }
            LoadState::AuthExpired { host } => {
                let host_for_action = host.to_string();
                let display = crate::pull_request_view::host_display_name(cx, &host);
                Self::render_message(
                    "Connection expired",
                    Color::Error,
                    Some(
                        format!(
                            "Your {display} sign-in is no longer valid. Reconnect to continue."
                        )
                        .into(),
                    ),
                )
                .child(
                    Button::new(("pull-request-panel-reconnect", section_index), "Reconnect")
                        .on_click(cx.listener(move |_, _, window, cx| {
                            window.dispatch_action(
                                Box::new(zed_actions::ConnectGitHost {
                                    host: host_for_action.clone(),
                                }),
                                cx,
                            );
                        })),
                )
                .into_any_element()
            }
        };

        let height = self
            .section_heights
            .get(&id)
            .copied()
            .filter(|_| !is_collapsed && !fills_remaining);

        v_flex()
            .min_h_0()
            .when(is_collapsed, |this| this.flex_none())
            .when(!is_collapsed, |this| match height {
                // Shrinkable so sections dragged taller than the panel squeeze
                // back down instead of pushing the ones below out of view.
                Some(height) => this
                    .flex_grow_0()
                    .flex_shrink_1()
                    .flex_basis(height)
                    .overflow_hidden(),
                None => this.flex_1().overflow_hidden(),
            })
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<SectionResizeDrag>, _window, cx| {
                    // Every section receives every drag; only the one whose
                    // bottom edge is being dragged reacts.
                    if event.drag(cx).0 != id {
                        return;
                    }
                    let height = (event.event.position.y - event.bounds.top()).max(px(56.));
                    this.section_heights.insert(id, height);
                    cx.notify();
                },
            ))
            .child(render_repo_label(
                id,
                display_name,
                account_login,
                count,
                loading,
                is_collapsed,
                cx,
            ))
            .when(!is_collapsed, |this| {
                this.children(self.render_background_failure(section_index, cx))
                    .child(body)
            })
            .into_any_element()
    }

    /// The login a section's requests go out as, shown only when the host has
    /// several connected accounts, since that is when the panel picks one per
    /// repository and it may differ from the account menu's.
    fn section_account_login(&self, section: &RepoSection, cx: &App) -> Option<SharedString> {
        let (provider, remote) = section.host_context.as_ref()?;
        let host = provider.base_url().host_str()?.to_string();
        if git::git_host_credentials::accounts(cx, &host).len() < 2 {
            return None;
        }
        let account = git::git_host_credentials::account_for_repository(
            cx,
            Some(self.workspace.entity_id()),
            &host,
            remote,
        )?;
        (!account.username.is_empty()).then(|| account.username.into())
    }

    /// The divider below an expanded section, which doubles as the drag target
    /// for resizing it. Double-clicking hands the section back to automatic
    /// sizing.
    pub(super) fn render_section_resize_handle(
        id: RepositoryId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = cx.theme().colors().border;
        let line_hover = cx.theme().colors().border_focused;
        div()
            .id(SharedString::from(format!(
                "pull-request-panel-section-resize-{}",
                id.0
            )))
            .group("pull-request-panel-section-resize")
            .flex_none()
            .h(px(5.))
            .w_full()
            .flex()
            .items_center()
            .cursor_row_resize()
            .child(
                div()
                    .h_px()
                    .w_full()
                    .bg(line)
                    .group_hover("pull-request-panel-section-resize", move |style| {
                        style.bg(line_hover)
                    }),
            )
            .on_drag(SectionResizeDrag(id), |_, _, _, cx| cx.new(|_| Empty))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _window, cx| {
                    if event.click_count == 2 && this.section_heights.remove(&id).is_some() {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        section_index: usize,
        ix: usize,
        summary: PullRequestSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(section) = self.sections.get(section_index) else {
            return div().into_any_element();
        };
        let title = summary.title.clone();
        let number = summary.number;
        let author = summary.author_login.clone();
        let branch = summary.source_branch.clone();
        let is_draft = summary.is_draft;
        let state_color = match summary.state {
            PullRequestState::Open if is_draft => Color::Warning,
            PullRequestState::Open => Color::Success,
            PullRequestState::Merged => Color::Accent,
            PullRequestState::Closed => Color::Error,
        };

        let is_updated = section.is_updated_since_seen(number);
        let is_open_in_tab = self.opened_pr == Some((section.id, number));
        let is_selected = self.selected == Some((section_index, ix));
        let summary_for_menu = summary.clone();
        let summary_for_click = summary;

        let row = h_flex()
            .id(("pr-row", ix))
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .items_start()
            .border_l_2()
            .border_color(if is_open_in_tab {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            // Tint rows the connected account has already reviewed (filled in
            // lazily by `start_review_enrichment`). Selection/hover override it.
            .when_some(section.my_verdict(number), |this, verdict| match verdict {
                PullRequestReviewVerdict::Approve => {
                    this.bg(Color::Success.color(cx).opacity(0.12))
                }
                PullRequestReviewVerdict::RequestChanges => {
                    this.bg(Color::Error.color(cx).opacity(0.12))
                }
                PullRequestReviewVerdict::Comment => this,
            })
            .when(is_selected, |this| {
                this.bg(cx.theme().colors().element_selected)
            })
            .hover(|this| this.bg(cx.theme().colors().element_hover))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    // Cmd/ctrl-click and middle-click open on the host's website,
                    // matching how links behave everywhere else.
                    if event.modifiers().secondary(cx) || event.is_middle_click() {
                        cx.open_url(summary_for_click.url.as_str());
                    } else {
                        this.open_pull_request(
                            section_index,
                            summary_for_click.clone(),
                            window,
                            cx,
                        );
                    }
                }),
            )
            .child(
                // The icon column doubles as the updated-since-seen gutter. The
                // dot sits directly under the icon, which puts it left of the
                // author name on the row below. The placeholder keeps the
                // column a fixed width so titles do not shift horizontally as
                // rows are flagged and cleared.
                v_flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::PullRequest)
                            .size(IconSize::Small)
                            .color(state_color),
                    )
                    .child(
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .when(is_updated, |this| this.bg(Color::Info.color(cx))),
                    ),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_0p5()
                    .child(
                        Label::new(format!("#{number} {title}"))
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new(author)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(branch)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .when(is_draft, |this| {
                                let warning = Color::Warning.color(cx);
                                this.child(
                                    h_flex()
                                        .px_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(warning.opacity(0.5))
                                        .bg(warning.opacity(0.12))
                                        .child(
                                            Label::new("Draft")
                                                .size(LabelSize::XSmall)
                                                .color(Color::Warning),
                                        ),
                                )
                            })
                            // Your own PRs are listed in review mode too, but
                            // you are not a reviewer on them, so "awaiting"
                            // would be wrong.
                            .when(self.reviewing && !section.is_authored(number), |this| {
                                let (verdict_label, verdict_color) =
                                    match section.my_verdict(number) {
                                        Some(PullRequestReviewVerdict::Approve) => {
                                            ("approved", Color::Success)
                                        }
                                        Some(PullRequestReviewVerdict::RequestChanges) => {
                                            ("changes requested", Color::Error)
                                        }
                                        Some(PullRequestReviewVerdict::Comment) => {
                                            ("commented", Color::Info)
                                        }
                                        None => ("awaiting", Color::Muted),
                                    };
                                this.child(
                                    Label::new(verdict_label)
                                        .size(LabelSize::XSmall)
                                        .color(verdict_color),
                                )
                            }),
                    ),
            )
            .when_some(
                self.render_reviewer_rollup(section_index, number, cx),
                |this, rollup| this.child(rollup),
            );

        let panel = cx.entity().downgrade();
        right_click_menu(("pr-row-menu", ix))
            .trigger(move |_, _, _| row)
            .menu(move |window, cx| {
                row_context_menu(
                    section_index,
                    &summary_for_menu,
                    is_updated,
                    panel.clone(),
                    window,
                    cx,
                )
            })
            .into_any_element()
    }
}
