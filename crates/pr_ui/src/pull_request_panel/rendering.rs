//! Rendering the panel's header, filters, failures and messages.

use super::*;

impl PullRequestPanel {
    pub(super) fn render_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = self.total();
        let loading = self
            .sections
            .iter()
            .any(|section| matches!(section.state, LoadState::Loading));

        h_flex()
            .h(rems(2.))
            .px_2()
            .gap_1()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .justify_between()
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::PullRequest)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new("Pull Requests").size(LabelSize::Small))
                    .child(
                        Label::new(format!("({count})"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(self.render_filter_picker(cx))
                    .child(self.render_git_integrations_menu())
                    .child(
                        IconButton::new("pr-panel-create", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action("New Pull Request", &CreatePullRequest, cx)
                            })
                            .on_click(cx.listener(|_, _, window, cx| {
                                // Dispatch through the window rather than the
                                // app: `App::dispatch_action` re-enters the
                                // active window's update from inside that same
                                // update, which fails and is then swallowed by
                                // a log_err, so the click silently does nothing.
                                window.dispatch_action(Box::new(CreatePullRequest), cx);
                            })),
                    )
                    .child(
                        IconButton::new(
                            "pr-panel-refresh",
                            if loading {
                                IconName::ArrowCircle
                            } else {
                                IconName::RotateCw
                            },
                        )
                        .icon_size(IconSize::Small)
                        .disabled(loading)
                        .tooltip(move |_window, cx| {
                            Tooltip::for_action("Refresh Pull Requests", &Refresh, cx)
                        })
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.refresh_all(cx);
                        })),
                    ),
            )
    }

    /// The same Git Integrations menu as the title bar's account menu, so
    /// connecting and switching git host accounts never depends on that menu
    /// being visible or on being signed in to collaboration.
    fn render_git_integrations_menu(&self) -> impl IntoElement {
        let workspace_id = self.workspace.entity_id();
        PopoverMenu::new("pr-panel-git-integrations")
            .trigger_with_tooltip(
                IconButton::new("pr-panel-git-integrations-trigger", IconName::UserRoundPen)
                    .icon_size(IconSize::Small),
                Tooltip::text("Git Integrations"),
            )
            .menu(move |window, cx| {
                let entries = git_integrations_menu::menu_entries(workspace_id, cx);
                Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    git_integrations_menu::append_git_integrations(
                        menu.header("Git Integrations"),
                        entries,
                    )
                }))
            })
            .anchor(gpui::Anchor::TopRight)
    }

    fn render_filter_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let current = self.filter;
        let sort = self.sort;
        let reviewing = self.reviewing;
        let weak_self = cx.entity().downgrade();
        let trigger_label: SharedString = if reviewing {
            format!("{}, my reviews", current.label()).into()
        } else {
            current.label().into()
        };
        PopoverMenu::new("pr-panel-filter")
            .trigger(
                Button::new("pr-panel-filter-trigger", trigger_label)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| {
                let weak_self = weak_self.clone();
                Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let mut menu = menu;
                    for filter in [
                        StateFilter::Open,
                        StateFilter::Closed,
                        StateFilter::Merged,
                        StateFilter::All,
                    ] {
                        let is_current = filter == current;
                        let weak_self = weak_self.clone();
                        menu = menu.toggleable_entry(
                            filter.label(),
                            is_current,
                            ui::IconPosition::End,
                            None,
                            move |_window, cx| {
                                weak_self
                                    .update(cx, |this, cx| {
                                        if this.filter != filter {
                                            this.filter = filter;
                                            this.refresh_all(cx);
                                        }
                                    })
                                    .ok();
                            },
                        );
                    }
                    // Reviewer scope is an independent toggle layered on top of the
                    // state selection above, so it sits below a separator rather
                    // than in the mutually-exclusive state group.
                    let weak_for_reviewing = weak_self.clone();
                    menu = menu.separator().toggleable_entry(
                        "My open reviews",
                        reviewing,
                        ui::IconPosition::End,
                        None,
                        move |_window, cx| {
                            weak_for_reviewing
                                .update(cx, |this, cx| {
                                    this.reviewing = !this.reviewing;
                                    this.refresh_all(cx);
                                })
                                .ok();
                        },
                    );
                    // Sort is a third independent axis; reordering is client-side
                    // over the already-loaded rows, so it never refetches.
                    menu = menu.separator().header("Sort by");
                    for order in SortOrder::ALL {
                        let weak_self = weak_self.clone();
                        menu = menu.toggleable_entry(
                            order.label(),
                            order == sort,
                            ui::IconPosition::End,
                            None,
                            move |_window, cx| {
                                weak_self
                                    .update(cx, |this, cx| {
                                        if this.sort != order {
                                            this.sort = order;
                                            this.rebuild_all_rows();
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    /// One repository's pane. Every section is a flex child with a zero basis so
    /// the available height is divided evenly between the repositories, and each
    /// one scrolls on its own.
    /// The strip shown above results that are still on screen after a
    /// background refresh failed. It reports staleness without taking the list
    /// away, and offers the same recovery action the blocking states do.
    pub(super) fn render_background_failure(
        &self,
        section_index: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let section = self.sections.get(section_index)?;
        let failure = section.background_failure.clone()?;
        let accent = Color::Warning.color(cx);

        let strip = h_flex()
            .id(("pull-request-panel-stale", section_index))
            .w_full()
            .px_2()
            .py_1()
            .gap_1p5()
            .items_center()
            .bg(accent.opacity(0.12))
            .border_b_1()
            .border_color(accent.opacity(0.4))
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::XSmall)
                    .color(Color::Warning),
            );

        let element = match failure {
            BackgroundFailure::AuthExpired { host } => {
                let display = crate::pull_request_view::host_display_name(cx, &host);
                let host_for_action = host.to_string();
                strip
                    .child(
                        Label::new(format!(
                            "{display} sign-in expired. List may be out of date."
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning)
                        .truncate(),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(
                            ("pull-request-panel-stale-reconnect", section_index),
                            "Reconnect",
                        )
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            window.dispatch_action(
                                Box::new(zed_actions::ConnectGitHost {
                                    host: host_for_action.clone(),
                                }),
                                cx,
                            );
                        })),
                    )
            }
            BackgroundFailure::Other(message) => strip
                .child(
                    Label::new(format!("Could not refresh. {}", message.summary))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning)
                        .truncate(),
                )
                .tooltip(move |_, cx| Tooltip::simple(message.detail.clone(), cx))
                .child(div().flex_1())
                .child(
                    Button::new(("pull-request-panel-stale-retry", section_index), "Retry")
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.refresh_section(section_index, RefreshMode::Interactive, cx)
                        })),
                ),
        };
        Some(element.into_any_element())
    }

    /// The trailing row that fetches the next page.
    pub(super) fn render_load_more(
        &self,
        section_index: usize,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = self.selected == Some((section_index, ix));
        let loading = self
            .sections
            .get(section_index)
            .is_some_and(|section| section.loading_more);
        h_flex()
            .id(("pr-load-more", ix))
            .h(rems(ROW_HEIGHT_REMS))
            .w_full()
            .px_2()
            .gap_2()
            .justify_center()
            .when(is_selected, |this| {
                this.bg(cx.theme().colors().element_selected)
            })
            .hover(|this| this.bg(cx.theme().colors().element_hover))
            .on_click(cx.listener(move |this, _, _window, cx| this.load_more(section_index, cx)))
            .child(
                Label::new(if loading { "Loading…" } else { "Load more" })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }

    /// A wrapped reviewer summary for a PR list row. Every verdict-colored dot
    /// is visible: approved reviewers are green, changes-requested reviewers
    /// are red, comments are blue, and pending reviews are hollow.
    /// `None` when reviewers are still loading or the host reports none.
    pub(super) fn render_reviewer_rollup(
        &self,
        section_index: usize,
        number: u32,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let reviewers = self.sections.get(section_index)?.reviewers_for(number)?;
        if reviewers.is_empty() {
            return None;
        }
        let dots = reviewers.iter().map(|reviewer| {
            let (color, filled) = match reviewer.verdict {
                Some(PullRequestReviewVerdict::Approve) => (Color::Success, true),
                Some(PullRequestReviewVerdict::RequestChanges) => (Color::Error, true),
                Some(PullRequestReviewVerdict::Comment) => (Color::Info, true),
                None => (Color::Muted, false),
            };
            let color = color.color(cx);
            let mut dot = div().size(px(8.)).rounded_full();
            dot = if filled {
                dot.bg(color)
            } else {
                dot.border_1().border_color(color)
            };
            dot
        });
        let tooltip: SharedString = reviewers
            .iter()
            .map(|reviewer| {
                let state = match reviewer.verdict {
                    Some(PullRequestReviewVerdict::Approve) => "approved",
                    Some(PullRequestReviewVerdict::RequestChanges) => "changes requested",
                    Some(PullRequestReviewVerdict::Comment) => "commented",
                    None => "pending",
                };
                let you = if reviewer.is_me { " (you)" } else { "" };
                format!("{}{you}: {state}", reviewer.login)
            })
            .collect::<Vec<_>>()
            .join("\n")
            .into();
        Some(
            h_flex()
                .id(("pr-reviewer-rollup", number as usize))
                .flex_none()
                .w(px(56.))
                .flex_wrap()
                .gap_1()
                .children(dots)
                .tooltip(Tooltip::text(tooltip))
                .into_any_element(),
        )
    }

    /// A centered message with an optional secondary line, used for every state
    /// that has no rows to show.
    pub(super) fn render_message(
        title: impl Into<SharedString>,
        title_color: Color,
        detail: Option<SharedString>,
    ) -> Div {
        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_1()
            .p_2()
            .child(
                Label::new(title.into())
                    .size(LabelSize::Small)
                    .color(title_color),
            )
            .when_some(detail, |this, detail| {
                this.child(
                    Label::new(detail)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                )
            })
    }
}

/// Names the repository a section belongs to and toggles its pull request list.
pub(super) fn render_repo_label(
    id: RepositoryId,
    name: SharedString,
    account_login: Option<SharedString>,
    count: usize,
    loading: bool,
    is_collapsed: bool,
    cx: &mut Context<PullRequestPanel>,
) -> impl IntoElement {
    h_flex()
        .id(("pull-request-repo-section", id.0))
        .h(rems(1.75))
        .px_2()
        .gap_1p5()
        .flex_none()
        .cursor_pointer()
        .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
        .bg(cx.theme().colors().elevated_surface_background)
        .border_b_1()
        .border_color(cx.theme().colors().border_variant)
        .child(
            Icon::new(if is_collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(IconSize::XSmall)
            .color(Color::Muted),
        )
        .child(
            Icon::new(IconName::GitBranch)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(Label::new(name).size(LabelSize::XSmall).truncate())
        .when_some(account_login, |this, login| {
            this.child(
                Label::new(format!("as {login}"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            )
        })
        .child(
            Label::new(if loading {
                "loading…".to_string()
            } else {
                format!("({count})")
            })
            .size(LabelSize::XSmall)
            .color(Color::Muted),
        )
        .on_click(cx.listener(move |this, _, _window, cx| {
            this.toggle_section_collapsed(id, cx);
        }))
}

/// A section header row inside a repository's pull request list.
pub(super) fn render_section_header(label: SharedString) -> impl IntoElement {
    h_flex()
        .h(rems(ROW_HEIGHT_REMS))
        .px_2()
        .items_center()
        .child(
            Label::new(label)
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
}
