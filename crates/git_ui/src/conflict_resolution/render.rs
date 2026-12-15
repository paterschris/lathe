use super::*;

impl Render for ConflictResolutionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ConflictResolutionView")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(self.render_header(cx))
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_file_list(cx))
                    .child(self.render_body(cx)),
            )
    }
}

impl Item for ConflictResolutionView {
    type Event = ConflictResolutionViewEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitMergeConflict).color(Color::Warning))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        let unresolved = self.unresolved_count();
        if unresolved == 0 {
            "Conflicts".into()
        } else {
            format!("Conflicts ({unresolved})").into()
        }
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Conflict Resolution Opened")
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.merge_editor
            .as_ref()
            .is_some_and(|(_, merge_editor)| merge_editor.read(cx).is_dirty(cx))
    }

    fn can_save(&self, cx: &App) -> bool {
        self.merge_editor
            .as_ref()
            .is_some_and(|(_, merge_editor)| merge_editor.read(cx).can_save(cx))
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some((_, merge_editor)) = self.merge_editor.clone() else {
            return Task::ready(Ok(()));
        };
        merge_editor.update(cx, |merge_editor, cx| {
            merge_editor.save(options, project, window, cx)
        })
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            ConflictResolutionViewEvent::UpdateTab => f(ItemEvent::UpdateTab),
        }
    }

    fn show_toolbar(&self) -> bool {
        false
    }
}

impl ConflictResolutionView {
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.entries.len();
        let unresolved = self.unresolved_count();
        let title: SharedString = match self.operation {
            Some(operation) => format!("Resolving {operation}").into(),
            None => "Conflicts".into(),
        };
        let can_continue = self.operation.is_some() && unresolved == 0 && total > 0;
        let has_selection = self.merge_editor.is_some()
            || self
                .whole_file
                .as_ref()
                .is_some_and(|whole_file| !whole_file.resolving && whole_file.resolved.is_none());

        h_flex()
            .px_4()
            .py_2()
            .gap_3()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(Label::new(title).size(LabelSize::Large))
            .child(
                Label::new(format!("{} of {total} resolved", total - unresolved))
                    .size(LabelSize::Small)
                    .color(if unresolved == 0 {
                        Color::Success
                    } else {
                        Color::Muted
                    }),
            )
            .child(div().flex_1())
            .child(
                Button::new("resolve-file-ours", "File: all ours")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small)
                    .disabled(!has_selection)
                    .tooltip(Tooltip::text(
                        "Resolve every conflict in the selected file as ours",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.resolve_selected_file_with(ConflictSide::Ours, cx);
                    })),
            )
            .child(
                Button::new("resolve-file-theirs", "File: all theirs")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small)
                    .disabled(!has_selection)
                    .tooltip(Tooltip::text(
                        "Resolve every conflict in the selected file as theirs",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.resolve_selected_file_with(ConflictSide::Theirs, cx);
                    })),
            )
            .when_some(self.operation, |header, operation| {
                header
                    .child(
                        Button::new("abort-operation", format!("Abort {operation}"))
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::Small)
                            .color(Color::Error)
                            .tooltip(Tooltip::text(
                                "Undo the operation and restore the previous state",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_operation_action(ConflictResolutionAction::Abort, cx);
                            })),
                    )
                    .when(operation.is_sequenced(), |header| {
                        header.child(
                            Button::new("skip-commit", "Skip commit")
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::Small)
                                .tooltip(Tooltip::text(format!(
                                    "Drop the commit being applied, discarding its changes, \
                                     and carry on with the {operation}"
                                )))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_operation_action(ConflictResolutionAction::Skip, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("continue-operation", format!("Continue {operation}"))
                            .style(ButtonStyle::Filled)
                            .label_size(LabelSize::Small)
                            .disabled(!can_continue)
                            .tooltip(Tooltip::text(
                                "Stage the resolved files and carry on with the operation",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_operation_action(ConflictResolutionAction::Continue, cx);
                            })),
                    )
            })
    }

    pub(super) fn render_file_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_path = self.selected_path.clone();
        let rows = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let path = entry.path.clone();
                let label: SharedString = path.as_unix_str().to_string().into();
                let is_selected = selected_path.as_ref() == Some(&path);
                let unresolved = entry.unresolved;
                let path_for_select = path.clone();
                let path_for_resolve = path;

                ListItem::new(("conflicted-file", index))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(is_selected)
                    .start_slot(
                        Icon::new(if unresolved {
                            IconName::GitMergeConflict
                        } else {
                            IconName::Check
                        })
                        .size(IconSize::Small)
                        .color(if unresolved {
                            Color::Warning
                        } else {
                            Color::Success
                        }),
                    )
                    .child(
                        Label::new(label.clone())
                            .size(LabelSize::Small)
                            .truncate()
                            .color(if unresolved {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                    )
                    .tooltip(Tooltip::text(label))
                    .end_slot(
                        IconButton::new(("mark-resolved", index), IconName::Check)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Stage this file as resolved"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mark_resolved(path_for_resolve.clone(), cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_path(path_for_select.clone(), window, cx);
                    }))
            })
            .collect::<Vec<_>>();

        v_flex()
            .id("conflicted-files")
            .w(rems(18.))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .overflow_y_scroll()
            .child(
                div().px_3().py_2().child(
                    Label::new("Conflicted files")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .children(rows)
    }

    pub(super) fn render_whole_file(
        &self,
        whole_file: &WholeFileConflict,
        cx: &Context<Self>,
    ) -> AnyElement {
        let status: Option<(SharedString, Color)> = match whole_file.resolved {
            Some(WholeFileResolution::KeepOurs) => {
                Some(("Resolved: kept ours".into(), Color::Success))
            }
            Some(WholeFileResolution::KeepTheirs) => {
                Some(("Resolved: kept theirs".into(), Color::Success))
            }
            Some(WholeFileResolution::Delete) => {
                Some(("Resolved: file deleted".into(), Color::Success))
            }
            None if whole_file.resolving => Some(("Resolving…".into(), Color::Muted)),
            None => None,
        };
        let has_ours = whole_file.stages.ours.is_some();
        let has_theirs = whole_file.stages.theirs.is_some();
        let can_delete = !has_ours || !has_theirs;
        let buttons_disabled = whole_file.resolving || whole_file.resolved.is_some();

        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .px_4()
            .child(Label::new(whole_file.path.as_unix_str().to_string()).size(LabelSize::Large))
            .child(
                // A fixed width, capped by the pane, so the description wraps
                // instead of running past the edge of the panel.
                div()
                    .w(rems(32.))
                    .max_w_full()
                    .text_center()
                    .child(Label::new(whole_file.description()).color(Color::Muted)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(has_ours, |row| {
                        row.child(
                            Button::new("keep-ours", "Keep ours")
                                .style(ButtonStyle::Filled)
                                .disabled(buttons_disabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_whole_file(WholeFileResolution::KeepOurs, cx);
                                })),
                        )
                    })
                    .when(has_theirs, |row| {
                        row.child(
                            Button::new("keep-theirs", "Keep theirs")
                                .style(ButtonStyle::Filled)
                                .disabled(buttons_disabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_whole_file(WholeFileResolution::KeepTheirs, cx);
                                })),
                        )
                    })
                    .when(can_delete, |row| {
                        row.child(
                            Button::new("delete-file", "Delete file")
                                .style(ButtonStyle::Subtle)
                                .color(Color::Error)
                                .disabled(buttons_disabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_whole_file(WholeFileResolution::Delete, cx);
                                })),
                        )
                    }),
            )
            .when_some(status, |panel, (status, color)| {
                panel.child(Label::new(status).size(LabelSize::Small).color(color))
            })
            .into_any_element()
    }

    pub(super) fn render_body(&self, cx: &Context<Self>) -> AnyElement {
        if self.entries.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Label::new("No conflicted files")
                        .color(Color::Muted)
                        .size(LabelSize::Small),
                )
                .into_any_element();
        }

        if let Some(whole_file) = &self.whole_file {
            return self.render_whole_file(whole_file, cx);
        }

        match &self.merge_editor {
            Some((_, merge_editor)) => v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .when_some(self.merge_note.clone(), |body, note| {
                    body.child(
                        h_flex()
                            .px_4()
                            .py_1()
                            .gap_2()
                            .border_b_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(
                                Icon::new(IconName::Info)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(Label::new(note).size(LabelSize::Small).color(Color::Muted)),
                    )
                })
                .child(div().flex_1().min_h_0().child(merge_editor.clone()))
                .into_any_element(),
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Label::new(match (&self.body_message, &self.selected_path) {
                        (Some(error), _) => error.clone(),
                        (None, Some(_)) => "Loading conflicts…".into(),
                        (None, None) => "Select a file to resolve".into(),
                    })
                    .color(Color::Muted)
                    .size(LabelSize::Small),
                )
                .into_any_element(),
        }
    }
}
