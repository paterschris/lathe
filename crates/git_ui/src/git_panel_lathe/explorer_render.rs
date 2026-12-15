use super::*;

pub(super) fn render_tracking_chip(status: UpstreamTrackingStatus) -> impl IntoElement {
    h_flex()
        .gap_0p5()
        .when(status.behind > 0, |this| {
            this.child(
                Icon::new(IconName::ArrowDown)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(status.behind.to_string())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .when(status.ahead > 0, |this| {
            this.child(
                Icon::new(IconName::ArrowUp)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(status.ahead.to_string())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
}

pub(super) fn render_pinned_strip_row(
    ix: usize,
    path: String,
    cx: &Context<GitPanel>,
) -> AnyElement {
    let label: SharedString = std::path::Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string().into())
        .unwrap_or_else(|| path.clone().into());
    let path_buf = std::path::PathBuf::from(&path);
    h_flex()
        .id(("git-panel-pinned-row", ix))
        .h(rems(1.5))
        .px_2()
        .gap_1p5()
        .hover(|this| this.bg(cx.theme().colors().element_hover))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.dispatch_action(
                zed_actions::OpenWorktreeInNewWindow {
                    path: path_buf.clone(),
                }
                .boxed_clone(),
                cx,
            );
        })
        .child(
            Icon::new(IconName::Pin)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(Label::new(label).size(LabelSize::XSmall).truncate())
        .into_any_element()
}

impl super::super::GitPanel {
    pub(super) fn render_explorer_row(
        &self,
        row_ix: usize,
        row: &ExplorerRow,
        explorer_entries: &[ExplorerEntry],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            ExplorerRow::Header {
                section,
                count,
                collapsed,
            } => {
                let section = *section;
                let collapsed = *collapsed;
                h_flex()
                    .id(("git-explorer-header", row_ix))
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().colors().element_hover))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Label::new(section.label())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().flex_grow(1.0))
                    .child(
                        Label::new(count.to_string())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.explorer_rows.take();
                        if this.explorer_collapsed_sections.contains(&section) {
                            this.explorer_collapsed_sections.remove(&section);
                        } else {
                            this.explorer_collapsed_sections.insert(section);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            ExplorerRow::Folder {
                section,
                path,
                name,
                depth,
                collapsed,
                count,
            } => {
                let section = *section;
                let path = path.clone();
                let collapsed = *collapsed;
                let depth = *depth;
                h_flex()
                    .id(("git-explorer-folder", row_ix))
                    .w_full()
                    .pl(px(20.0 + (depth as f32) * 14.0))
                    .pr_3()
                    .py_0p5()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().colors().element_hover))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Icon::new(if collapsed {
                            IconName::Folder
                        } else {
                            IconName::FolderOpen
                        })
                        .size(IconSize::Small)
                        .color(Color::Muted),
                    )
                    .child(Label::new(name.clone()).size(LabelSize::Small))
                    .child(div().flex_1())
                    .child(
                        Label::new(count.to_string())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_explorer_folder(section, path.clone(), cx);
                    }))
                    .into_any_element()
            }
            ExplorerRow::Entry { entry_ix, depth } => {
                let entry_ix = *entry_ix;
                let depth = *depth;
                let entry = match explorer_entries.get(entry_ix) {
                    Some(entry) => entry.clone(),
                    None => return div().into_any_element(),
                };
                let selected = self.explorer_selected_row == Some(row_ix);
                let full_label = entry.label();
                let label: SharedString = if depth > 0 {
                    let last = full_label
                        .as_ref()
                        .rsplit('/')
                        .next()
                        .unwrap_or(full_label.as_ref());
                    SharedString::from(last.to_string())
                } else {
                    full_label
                };
                let (icon, is_head) = match &entry {
                    ExplorerEntry::LocalBranch(b) => (IconName::GitBranch, b.is_head),
                    ExplorerEntry::RemoteBranch(_) => (IconName::GitBranch, false),
                    ExplorerEntry::Worktree(w) => (IconName::FolderOpen, w.is_main),
                    ExplorerEntry::Stash(_) => (IconName::Archive, false),
                };
                let (drag_source_name, drop_target_name) = match &entry {
                    ExplorerEntry::LocalBranch(b) => (
                        Some(SharedString::from(b.name().to_string())),
                        Some(SharedString::from(b.name().to_string())),
                    ),
                    ExplorerEntry::RemoteBranch(b) => {
                        (None, Some(SharedString::from(b.name().to_string())))
                    }
                    ExplorerEntry::Worktree(_) | ExplorerEntry::Stash(_) => (None, None),
                };
                let tracking_status = match &entry {
                    ExplorerEntry::LocalBranch(b) => b.tracking_status(),
                    _ => None,
                }
                .filter(|s| s.ahead > 0 || s.behind > 0);
                let remote_counterpart = match &entry {
                    ExplorerEntry::LocalBranch(b) => self.explorer_remote_counterpart(b),
                    _ => None,
                };
                let indent = px(20.0 + (depth as f32) * 14.0);
                h_flex()
                    .id(("git-explorer-row", row_ix))
                    .debug_selector(|| format!("git-explorer-row-{label}"))
                    .w_full()
                    .relative()
                    .pl(indent)
                    .pr_3()
                    .py_0p5()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .hover(|s| s.bg(cx.theme().colors().element_hover))
                    .child(Icon::new(icon).size(IconSize::Small).color(if is_head {
                        Color::Accent
                    } else {
                        Color::Muted
                    }))
                    .child(
                        Label::new(label)
                            .size(LabelSize::Small)
                            .when(is_head, |label| label.color(Color::Accent)),
                    )
                    .child(div().flex_1())
                    .when_some(
                        remote_counterpart,
                        |this, (remote_name, remote_branch_name)| {
                            // Rendered in the indent gutter just left of the branch
                            // icon, so rows keep the same alignment whether or not
                            // the branch exists on a remote.
                            this.child(
                                h_flex()
                                    .id(("git-explorer-on-remote", entry_ix))
                                    .absolute()
                                    .left(indent - px(16.0))
                                    .top_0()
                                    .bottom_0()
                                    .tooltip(Tooltip::text(format!(
                                        "On {remote_name}/{remote_branch_name}"
                                    )))
                                    .child(
                                        Icon::new(IconName::Public)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                            )
                        },
                    )
                    .when_some(tracking_status, |this, status| {
                        this.child(render_tracking_chip(status))
                    })
                    .when_some(drag_source_name, |this, source| {
                        this.on_drag(
                            DraggedExplorerBranch { name: source },
                            |payload, _, _, cx| {
                                cx.new(|_| DraggedBranchView {
                                    name: payload.name.clone(),
                                })
                            },
                        )
                    })
                    .when_some(drop_target_name, |this, target_name| {
                        let target_for_drag = target_name.clone();
                        this.drag_over::<DraggedExplorerBranch>(
                            move |style, payload, _window, cx| {
                                if payload.name == target_for_drag {
                                    style
                                } else {
                                    style.bg(cx.theme().colors().drop_target_background)
                                }
                            },
                        )
                        .on_drop(cx.listener(
                            move |this, payload: &DraggedExplorerBranch, window, cx| {
                                if payload.name == target_name {
                                    return;
                                }
                                this.rebase_branch_onto(
                                    payload.name.to_string(),
                                    target_name.to_string(),
                                    window,
                                    cx,
                                );
                            },
                        ))
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.explorer_selected_row = Some(row_ix);
                        if event.click_count() > 1 {
                            this.checkout_explorer_entry(entry_ix, window, cx);
                        } else {
                            this.activate_explorer_entry(entry_ix, window, cx);
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.explorer_selected_row = Some(row_ix);
                            this.deploy_explorer_context_menu(event.position, entry_ix, window, cx);
                        }),
                    )
                    .into_any_element()
            }
        }
    }
}
