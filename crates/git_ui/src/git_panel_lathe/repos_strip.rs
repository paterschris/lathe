use super::*;

impl super::super::GitPanel {
    pub(crate) fn fetch_all_repositories(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_push_and_pull(cx) {
            return;
        }
        let workspace = self.workspace.clone();
        let project = self.project.clone();

        let repo_entities: Vec<_> = project
            .read(cx)
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect();

        if repo_entities.is_empty() {
            return;
        }
        telemetry::event!("Git Fetched All Repositories");

        let total = repo_entities.len();
        let mut fetch_tasks = Vec::with_capacity(total);
        for repo in repo_entities {
            let askpass = self.askpass_delegate("git fetch", window, cx);
            let receiver = repo.update(cx, |repo, cx| {
                repo.fetch(FetchOptions::All, Some(askpass), cx)
            });
            fetch_tasks.push(receiver);
        }

        cx.spawn_in(window, async move |this, cx| {
            let results = futures::future::join_all(fetch_tasks).await;
            let mut succeeded = 0usize;
            let mut failed_with_errors = Vec::new();
            for result in results {
                match result {
                    Ok(Ok(_)) => succeeded += 1,
                    Ok(Err(error)) => failed_with_errors.push(format!("{error}")),
                    Err(_canceled) => {
                        failed_with_errors.push("cancelled".to_string());
                    }
                }
            }

            let summary: SharedString = if failed_with_errors.is_empty() {
                format!("Fetched {succeeded}/{total} repositories").into()
            } else {
                format!(
                    "Fetched {succeeded}/{total} repositories — {} failed",
                    failed_with_errors.len()
                )
                .into()
            };

            this.update_in(cx, |_, _window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        let toast = StatusToast::new(summary.clone(), cx, |this, _cx| {
                            this.icon(
                                ui::Icon::new(ui::IconName::Download)
                                    .size(ui::IconSize::Small)
                                    .color(ui::Color::Muted),
                            )
                            .dismiss_button(true)
                        });
                        workspace.toggle_status_toast(toast, cx);
                    })
                    .ok();
            })
            .ok();

            let _ = project;
            Ok::<(), anyhow::Error>(())
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn pull_all_repositories(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_push_and_pull(cx) {
            return;
        }
        let workspace = self.workspace.clone();
        let project = self.project.clone();

        let repo_entities: Vec<_> = project
            .read(cx)
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect();

        if repo_entities.is_empty() {
            return;
        }
        telemetry::event!("Git Pulled All Repositories");

        let total = repo_entities.len();
        let mut pull_tasks = Vec::new();
        let mut skipped_no_upstream = 0usize;
        for repo in repo_entities {
            // Per-repo: only pull when the current branch has a tracked
            // upstream we can derive a remote from. Anything else (detached
            // HEAD, no branch, upstream gone, no upstream at all) is skipped
            // so we don't prompt for input mid-bulk.
            let pull_args = repo.read_with(cx, |repo, _| {
                let branch = repo.branch.as_ref()?;
                let upstream = branch.upstream.as_ref()?;
                if upstream.tracking.is_gone() {
                    return None;
                }
                let remote = upstream.remote_name()?.to_string();
                Some(remote)
            });
            let Some(remote) = pull_args else {
                skipped_no_upstream += 1;
                continue;
            };
            let askpass = self.askpass_delegate(format!("git pull {remote}"), window, cx);
            let receiver = repo.update(cx, |repo, cx| {
                repo.pull(None, remote.into(), false, askpass, cx)
            });
            pull_tasks.push(receiver);
        }

        if pull_tasks.is_empty() {
            // Nothing to pull: tell the user why up front instead of silently
            // doing nothing.
            cx.spawn_in(window, async move |_, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        let summary: SharedString = format!(
                            "Pulled 0/{total} repositories; {skipped_no_upstream} skipped (no upstream)"
                        )
                        .into();
                        let toast = StatusToast::new(summary, cx, |this, _cx| {
                            this.icon(
                                ui::Icon::new(ui::IconName::ArrowCircle)
                                    .size(ui::IconSize::Small)
                                    .color(ui::Color::Muted),
                            )
                            .dismiss_button(true)
                        });
                        workspace.toggle_status_toast(toast, cx);
                    })
                    .ok();
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
            let _ = project;
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let results = futures::future::join_all(pull_tasks).await;
            let mut succeeded = 0usize;
            let mut failed_with_errors = Vec::new();
            for result in results {
                match result {
                    Ok(Ok(_)) => succeeded += 1,
                    Ok(Err(error)) => failed_with_errors.push(format!("{error}")),
                    Err(_canceled) => {
                        failed_with_errors.push("cancelled".to_string());
                    }
                }
            }

            let mut summary = format!("Pulled {succeeded}/{total} repositories");
            if skipped_no_upstream > 0 {
                summary.push_str(&format!("; {skipped_no_upstream} skipped (no upstream)"));
            }
            if !failed_with_errors.is_empty() {
                summary.push_str(&format!(", {} failed", failed_with_errors.len()));
            }
            let summary: SharedString = summary.into();

            this.update_in(cx, |_, _window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        let toast = StatusToast::new(summary.clone(), cx, |this, _cx| {
                            this.icon(
                                ui::Icon::new(ui::IconName::ArrowCircle)
                                    .size(ui::IconSize::Small)
                                    .color(ui::Color::Muted),
                            )
                            .dismiss_button(true)
                        });
                        workspace.toggle_status_toast(toast, cx);
                    })
                    .ok();
            })
            .ok();

            let _ = project;
            Ok::<(), anyhow::Error>(())
        })
        .detach_and_log_err(cx);
    }

    pub(in crate::git_panel) fn render_repos_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let project = self.project.clone();
        let git_store = project.read(cx).git_store().clone();
        let store_ref = git_store.read(cx);
        let mut repos: Vec<Entity<Repository>> =
            store_ref.repositories().values().cloned().collect();
        repos.sort_by(|a, b| {
            a.read(cx)
                .display_name()
                .to_lowercase()
                .cmp(&b.read(cx).display_name().to_lowercase())
        });
        let active_id = store_ref.active_repository().map(|r| r.read(cx).id);

        let pinned = crate::new_panel_settings::RepositoryDashboardPanelSettings::get_global(cx)
            .pinned_repos
            .clone();
        let count = repos.len();
        let has_pinned = !pinned.is_empty();
        let expanded = self.repos_strip_expanded;

        let header = h_flex()
            .h(rems(1.75))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .justify_between()
            .child(
                h_flex()
                    .gap_1()
                    .id("git-panel-repos-strip-toggle")
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Label::new("Repositories")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!("({count})"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.repos_strip_expanded = !this.repos_strip_expanded;
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        IconButton::new("git-panel-fetch-all", IconName::Download)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Fetch all repositories"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(git::FetchAllRepositories.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        IconButton::new("git-panel-pull-all", IconName::ArrowCircle)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Pull all repositories"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(git::PullAllRepositories.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        IconButton::new("git-panel-open-graph", IconName::GitBranch)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Open commit graph"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Open.boxed_clone(), cx);
                            }),
                    ),
            );

        let body = if expanded {
            let mut list = v_flex().py_0p5();
            for (ix, repo) in repos.iter().enumerate() {
                list = list.child(self.render_repo_strip_row(ix, repo.clone(), active_id, cx));
            }
            if has_pinned {
                list = list
                    .child(
                        Label::new("Pinned")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .children(
                        pinned
                            .iter()
                            .enumerate()
                            .map(|(ix, path)| render_pinned_strip_row(ix, path.clone(), cx)),
                    );
            }
            Some(
                list.border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .into_any_element(),
            )
        } else {
            None
        };

        v_flex()
            .child(header)
            .when_some(body, |this, body| this.child(body))
            .into_any_element()
    }

    fn render_repo_strip_row(
        &self,
        ix: usize,
        repo: Entity<Repository>,
        active_id: Option<RepositoryId>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let repo_ref = repo.read(cx);
        let id = repo_ref.id;
        let is_active = active_id == Some(id);
        let display_name = repo_ref.display_name();
        let branch_label: SharedString = repo_ref
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string().into())
            .unwrap_or_else(|| "(detached)".into());
        let tracking = repo_ref
            .branch
            .as_ref()
            .and_then(|branch| branch.tracking_status());
        let dirty_count = repo_ref.status_summary().count;
        let work_dir = repo_ref.snapshot().work_directory_abs_path.to_path_buf();

        let row_bg = is_active.then(|| cx.theme().colors().ghost_element_selected);

        h_flex()
            .id(("git-panel-repo-strip-row", ix))
            .h(rems(1.5))
            .px_2()
            .gap_2()
            .when_some(row_bg, |this, color| this.bg(color))
            .hover(|this| this.bg(cx.theme().colors().element_hover))
            .on_mouse_down(MouseButton::Left, {
                let repo = repo.clone();
                move |_, _window, cx| {
                    repo.update(cx, |repo, cx| repo.set_as_active_repository(cx));
                }
            })
            .child(
                Icon::new(if is_active {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                })
                .size(IconSize::XSmall)
                .color(if is_active {
                    Color::Accent
                } else {
                    Color::Muted
                }),
            )
            .child(Label::new(display_name).size(LabelSize::XSmall).truncate())
            .child(
                Label::new(branch_label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            )
            .when_some(tracking, |this, status| {
                this.child(render_tracking_chip(status))
            })
            .when(dirty_count > 0, |this| {
                this.child(
                    Label::new(format!("{dirty_count}"))
                        .size(LabelSize::XSmall)
                        .color(Color::Modified),
                )
            })
            .child(
                PopoverMenu::new(("git-panel-repo-strip-menu", ix))
                    .trigger(
                        IconButton::new(
                            ("git-panel-repo-strip-menu-trigger", ix),
                            IconName::Ellipsis,
                        )
                        .shape(ui::IconButtonShape::Square)
                        .icon_size(IconSize::XSmall),
                    )
                    .menu(move |window, cx| {
                        let repo = repo.clone();
                        let work_dir = work_dir.clone();
                        Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                            menu.entry("Fetch this repository", None, {
                                let repo = repo.clone();
                                move |window, cx| {
                                    repo.update(cx, |repo, cx| repo.set_as_active_repository(cx));
                                    window.dispatch_action(git::Fetch.boxed_clone(), cx);
                                }
                            })
                            .entry("Pull this repository", None, {
                                let repo = repo.clone();
                                move |window, cx| {
                                    repo.update(cx, |repo, cx| repo.set_as_active_repository(cx));
                                    window.dispatch_action(git::Pull.boxed_clone(), cx);
                                }
                            })
                            .entry("Open in terminal", None, {
                                move |window, cx| {
                                    window.dispatch_action(
                                        workspace::OpenTerminal {
                                            working_directory: work_dir.clone(),
                                            local: false,
                                        }
                                        .boxed_clone(),
                                        cx,
                                    );
                                }
                            })
                        }))
                    }),
            )
            .into_any_element()
    }
}
