use super::*;

impl PullRequestView {
    pub(super) fn render_header(
        &self,
        detail: &PullRequestDetail,
        in_flight: bool,
        description: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Draft is called out separately below rather than replacing the state
        // word: a pull request is *both* open and draft, and collapsing the two
        // hid the more important half behind the palette's faintest colour.
        let state_label = match detail.state {
            PullRequestState::Open => "open",
            PullRequestState::Merged => "merged",
            PullRequestState::Closed => "closed",
        };
        let state_color = match detail.state {
            PullRequestState::Open => Color::Success,
            PullRequestState::Merged => Color::Accent,
            PullRequestState::Closed => Color::Error,
        };
        let mergeable_label = match detail.is_mergeable {
            Some(true) => Some(("Mergeable", Color::Success)),
            Some(false) => Some(("Conflicts", Color::Error)),
            None => None,
        };
        // Action buttons are only relevant while the PR is open.
        let actions_enabled = matches!(detail.state, PullRequestState::Open) && !in_flight;
        let agent_available = self.workspace.upgrade().is_some_and(|workspace| {
            crate::review_with_agent::is_available(workspace.read(cx), cx)
        });
        // Enable merge unless the host reports a real conflict. Bitbucket never
        // reports mergeability and GitHub computes it lazily, so treating
        // "unknown" as mergeable keeps the buttons usable for anyone with merge
        // rights; the host still enforces permission and surfaces a rejection on
        // click for anyone who lacks them.
        let merge_enabled = actions_enabled && detail.is_mergeable != Some(false);
        let is_open = matches!(detail.state, PullRequestState::Open);
        let supports_drafts = self.provider.supports_draft_pull_requests();
        let close_verb = self.provider.close_verb();
        // Only demote the author-only actions when the host positively says this
        // is someone else's pull request. An unresolved viewer (unauthenticated,
        // or a host that never reported it) keeps the buttons where they were.
        let viewer_owns = detail.viewer_is_author != Some(false);
        let viewer_approved = detail.viewer_review == Some(PullRequestReviewVerdict::Approve);
        let viewer_requested_changes =
            detail.viewer_review == Some(PullRequestReviewVerdict::RequestChanges);

        v_flex()
            .w_full()
            .px_4()
            .py_3()
            .gap_1()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Label::new(format!("#{}", detail.number))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .child(Label::new(detail.title.clone()).size(LabelSize::Large))
                    .child(Label::new(state_label).color(state_color))
                    .when_some(mergeable_label, |this, (label, color)| {
                        this.child(Label::new(label).color(color).size(LabelSize::Small))
                    })
                    .when(detail.is_draft, |this| this.child(render_draft_badge(cx)))
                    .children(render_checks_chip(detail))
                    .child(div().flex_1())
                    .child(
                        IconButton::new(
                            "pr-view-refresh",
                            if self.loading {
                                IconName::ArrowCircle
                            } else {
                                IconName::RotateCw
                            },
                        )
                        .icon_size(IconSize::Small)
                        .disabled(self.loading)
                        .tooltip(ui::Tooltip::text("Refresh Pull Request"))
                        .on_click(cx.listener(|this, _, _window, cx| this.refresh(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        Label::new(detail.author_login.clone())
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!(
                            "{} → {}",
                            detail.source_branch, detail.target_branch
                        ))
                        .color(Color::Muted)
                        .size(LabelSize::Small),
                    )
                    .when_some(iso_calendar_date(&detail.created_at), |this, date| {
                        this.child(
                            Label::new(format!("Created {date}"))
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        )
                    })
                    .when_some(iso_calendar_date(&detail.updated_at), |this, date| {
                        this.child(
                            Label::new(format!("Updated {date}"))
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        )
                    })
                    .child({
                        // Bitbucket's PR detail omits these counts; fall back to
                        // the numbers parsed from the unified diff.
                        let (files, additions, deletions) = if detail.changed_files == 0
                            && detail.additions == 0
                            && detail.deletions == 0
                        {
                            self.computed_diff_stats()
                        } else {
                            (
                                detail.changed_files as usize,
                                detail.additions,
                                detail.deletions,
                            )
                        };
                        let mut stats =
                            format!("{files} {}", if files == 1 { "file" } else { "files" });
                        // Omit a zero side entirely: "+25" says what "+25 -0"
                        // says, without implying a deletion count was measured
                        // and found empty.
                        if additions > 0 {
                            stats.push_str(&format!(", +{additions}"));
                        }
                        if deletions > 0 {
                            stats.push_str(&format!(
                                "{} -{deletions}",
                                if additions > 0 { "" } else { "," }
                            ));
                        }
                        Label::new(stats).color(Color::Muted).size(LabelSize::Small)
                    })
                    .when_some(detail.commits, |this, commits| {
                        this.child(
                            Label::new(format!(
                                "{commits} commit{}",
                                if commits == 1 { "" } else { "s" }
                            ))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                        )
                    }),
            )
            .when_some(
                detail
                    .behind_by
                    .filter(|behind| *behind > 0 && matches!(detail.state, PullRequestState::Open)),
                |this, behind| {
                    this.child(
                        Label::new(format!(
                            "This pull request is {behind} commit{} behind \"{}\".",
                            if behind == 1 { "" } else { "s" },
                            detail.target_branch,
                        ))
                        .color(Color::Info)
                        .size(LabelSize::Small),
                    )
                },
            )
            .when_some(description, |this, description| {
                // Collapsible + drag-resizable description. Collapsing hides the
                // body but leaves the action buttons below in place; the buttons
                // live in a sibling row so a long body never pushes them off.
                let expanded = self.description_expanded;
                let height = self.description_height;
                this.child(
                    v_flex()
                        .flex_none()
                        .w_full()
                        .pt_2()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Disclosure::new("pr-view-description-disclosure", expanded)
                                        .on_toggle_expanded(Arc::new(cx.listener(
                                            |this, _, _window, cx| {
                                                this.description_expanded =
                                                    !this.description_expanded;
                                                cx.notify();
                                            },
                                        ))
                                            as Arc<dyn Fn(&ClickEvent, &mut Window, &mut App)>),
                                )
                                .child(
                                    Label::new("Description")
                                        .color(Color::Muted)
                                        .size(LabelSize::Small),
                                ),
                        )
                        .when(expanded, |this| {
                            let body = v_flex()
                                .id("pr-view-description")
                                .flex_none()
                                .w_full()
                                .overflow_y_scroll()
                                .child(description)
                                .on_drag_move(cx.listener(
                                    |this,
                                     event: &DragMoveEvent<DescriptionResizeDrag>,
                                     _window,
                                     cx| {
                                        // Body top is fixed; the mouse Y sets the
                                        // new bottom, so height = mouse.y - top.
                                        let raw = event.event.position.y - event.bounds.top();
                                        let min = px(48.);
                                        let max = px(720.);
                                        this.description_height = Some(if raw < min {
                                            min
                                        } else if raw > max {
                                            max
                                        } else {
                                            raw
                                        });
                                        cx.notify();
                                    },
                                ));
                            let body = match height {
                                Some(height) => body.h(height),
                                None => body.max_h(rems(13.)),
                            };
                            let resize_line = cx.theme().colors().border;
                            let resize_line_hover = cx.theme().colors().border_focused;
                            this.child(body).child(
                                div()
                                    .id("pr-view-description-resize")
                                    .h(px(6.))
                                    .w_full()
                                    .cursor_row_resize()
                                    // A divider marking where the description ends;
                                    // it doubles as the drag target for resizing.
                                    .border_t_1()
                                    .border_color(resize_line)
                                    .hover(move |style| style.border_color(resize_line_hover))
                                    .on_drag(DescriptionResizeDrag, |_, _, _, cx| {
                                        cx.new(|_| Empty)
                                    }),
                            )
                        }),
                )
            })
            .when(!detail.reviewers.is_empty(), |this| {
                this.child(
                    h_flex()
                        .gap_3()
                        .pt_2()
                        .flex_wrap()
                        .children(detail.reviewers.iter().map(render_reviewer_chip)),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new(
                            "pr-approve",
                            if viewer_approved {
                                "Approved"
                            } else {
                                "Approve"
                            },
                        )
                        .style(ButtonStyle::Tinted(TintColor::Success))
                        .when(viewer_approved, |button| {
                            button.start_icon(Icon::new(IconName::Check))
                        })
                        .disabled(!actions_enabled)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                if viewer_approved {
                                    this.retract_review(PullRequestReviewVerdict::Approve, cx);
                                } else {
                                    this.submit_review(PullRequestReviewVerdict::Approve, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        Button::new(
                            "pr-request-changes",
                            if viewer_requested_changes {
                                "Changes requested"
                            } else {
                                "Request changes"
                            },
                        )
                        .style(ButtonStyle::Tinted(TintColor::Error))
                        .when(viewer_requested_changes, |button| {
                            button.start_icon(Icon::new(IconName::Close))
                        })
                        .disabled(!actions_enabled)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                if viewer_requested_changes {
                                    this.retract_review(
                                        PullRequestReviewVerdict::RequestChanges,
                                        cx,
                                    );
                                } else {
                                    this.submit_review(
                                        PullRequestReviewVerdict::RequestChanges,
                                        cx,
                                    );
                                }
                            },
                        )),
                    )
                    .child(
                        Button::new("pr-add-reviewer", "Add reviewer")
                            .disabled(!actions_enabled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_add_reviewer(window, cx);
                            })),
                    )
                    .when(agent_available, |this| {
                        this.child(
                            Button::new("pr-review-with-agent", "Review with agent").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.start_review_with_agent(window, cx);
                                }),
                            ),
                        )
                    })
                    // Merging, closing and flipping draft state belong to whoever
                    // opened the pull request. A reviewer can still reach them,
                    // but from behind a menu, so that landing or declining
                    // someone else's work takes a deliberate second click rather
                    // than one stray one next to Approve.
                    .map(|this| {
                        if viewer_owns {
                            this.child(
                                Button::new("pr-merge", "Merge")
                                    .style(ButtonStyle::Tinted(TintColor::Accent))
                                    .disabled(!merge_enabled)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.merge(PullRequestMergeMethod::Merge, cx);
                                    })),
                            )
                            .child(
                                Button::new("pr-squash", "Squash & merge")
                                    .style(ButtonStyle::Tinted(TintColor::Accent))
                                    .disabled(!merge_enabled)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.merge(PullRequestMergeMethod::Squash, cx);
                                    })),
                            )
                            // Draft controls only where the host models drafts at all.
                            .when(supports_drafts && is_open, |this| {
                                if detail.is_draft {
                                    this.child(
                                        Button::new("pr-ready", "Ready for review")
                                            .style(ButtonStyle::Tinted(TintColor::Warning))
                                            .disabled(!actions_enabled)
                                            .on_click(cx.listener(|this, _, _window, cx| {
                                                this.set_draft(false, cx);
                                            })),
                                    )
                                } else {
                                    this.child(
                                        Button::new("pr-to-draft", "Convert to draft")
                                            .disabled(!actions_enabled)
                                            .on_click(cx.listener(|this, _, _window, cx| {
                                                this.set_draft(true, cx);
                                            })),
                                    )
                                }
                            })
                            // Closing is destructive and irreversible on some hosts,
                            // so it sits apart from the merge actions and is tinted
                            // as such.
                            .when(is_open, |this| {
                                this.child(
                                    Button::new("pr-close", close_verb)
                                        .style(ButtonStyle::Tinted(TintColor::Error))
                                        .disabled(!actions_enabled)
                                        .on_click(cx.listener(|this, _, _window, cx| {
                                            this.close_pull_request(cx);
                                        })),
                                )
                            })
                        } else {
                            // Nothing in the menu applies once the PR has landed
                            // or been closed, so it is dropped rather than shown
                            // with every entry dead.
                            this.when(is_open, |this| {
                                this.child(self.render_author_actions_menu(
                                    detail,
                                    merge_enabled,
                                    actions_enabled,
                                    cx,
                                ))
                            })
                        }
                    })
                    .when(
                        matches!(detail.state, PullRequestState::Closed) && !in_flight,
                        |this| {
                            this.child(Button::new("pr-reopen", "Reopen").on_click(cx.listener(
                                |this, _, _window, cx| {
                                    this.reopen_pull_request(cx);
                                },
                            )))
                        },
                    )
                    .when(in_flight, |this| {
                        this.child(Label::new("…").color(Color::Muted).size(LabelSize::Small))
                    }),
            )
            .into_any_element()
    }
}

/// A prominent "Draft" badge. Draft means do not merge this yet, so it is drawn
/// as a bordered warning chip rather than a word in the same muted grey used for
/// incidental metadata.
fn render_draft_badge(cx: &App) -> impl IntoElement {
    let warning = Color::Warning.color(cx);
    h_flex()
        .px_1p5()
        .py_0p5()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(warning.opacity(0.5))
        .bg(warning.opacity(0.12))
        .child(
            Icon::new(IconName::Pencil)
                .size(IconSize::XSmall)
                .color(Color::Warning),
        )
        .child(
            Label::new("Draft")
                .size(LabelSize::Small)
                .color(Color::Warning),
        )
}

/// A one-glance CI summary for the PR header: an icon coloured by the worst
/// state present, plus a count. `None` when the host reported no checks at all,
/// which must not be drawn as a failure.
fn render_checks_chip(detail: &PullRequestDetail) -> Option<impl IntoElement> {
    let checks = detail.checks.as_ref()?;
    let (icon, color, label) = match checks.overall() {
        git::CheckState::Succeeded => (
            IconName::Check,
            Color::Success,
            format!("{} passed", checks.succeeded),
        ),
        git::CheckState::Failed => (
            IconName::XCircle,
            Color::Error,
            format!("{} failed", checks.failed),
        ),
        git::CheckState::Pending => (
            IconName::ArrowCircle,
            Color::Warning,
            format!("{} running", checks.pending),
        ),
        git::CheckState::Neutral => (
            IconName::Dash,
            Color::Muted,
            format!("{} checks", checks.total()),
        ),
    };
    // The headline count covers only the dominant state, so spell out the full
    // breakdown in the tooltip.
    let tooltip = format!(
        "{} passed, {} failed, {} running, {} other",
        checks.succeeded, checks.failed, checks.pending, checks.neutral
    );
    Some(
        h_flex()
            .id("pr-checks-chip")
            .gap_1()
            .items_center()
            .child(Icon::new(icon).size(IconSize::XSmall).color(color))
            .child(Label::new(label).color(color).size(LabelSize::Small))
            .tooltip(ui::Tooltip::text(tooltip)),
    )
}
