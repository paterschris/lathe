use super::*;

pub(super) fn action_label(action: RebaseAction) -> &'static str {
    match action {
        RebaseAction::Pick => "pick",
        RebaseAction::Reword => "reword",
        RebaseAction::Squash => "squash",
        RebaseAction::Fixup => "fixup",
        RebaseAction::Drop => "drop",
        RebaseAction::Edit => "edit",
    }
}

pub(super) fn action_color(action: RebaseAction) -> Color {
    match action {
        RebaseAction::Pick => Color::Default,
        RebaseAction::Reword => Color::Accent,
        RebaseAction::Squash | RebaseAction::Fixup => Color::Warning,
        RebaseAction::Drop => Color::Error,
        RebaseAction::Edit => Color::Info,
    }
}

impl Render for InteractiveRebaseModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entry_count = self.entries.len();
        let in_progress = self.in_progress;
        let weak_self = cx.weak_entity();

        // Pre-compute everything that needs `cx` so the row-builder closure
        // below doesn't have to capture the context mutably (which would clash
        // with the `cx.listener` and `cx.theme()` calls that follow).
        let row_data: Vec<(
            SharedString,
            SharedString,
            RebaseAction,
            Option<Entity<Editor>>,
        )> = self
            .entries
            .iter()
            .map(|entry| {
                let subject = self.entry_subject(&entry.sha, &entry.short_sha, cx);
                let editor = if entry.action == RebaseAction::Reword {
                    self.reword_editors.get(&entry.sha).cloned()
                } else {
                    None
                };
                (entry.short_sha.clone(), subject, entry.action, editor)
            })
            .collect();
        let theme = cx.theme();

        let rows: Vec<_> = row_data
            .into_iter()
            .enumerate()
            .map(|(idx, (short_sha, subject, action, reword_editor))| {
                let chip_label: SharedString = action_label(action).into();
                let chip_color = action_color(action);
                let trigger_button = Button::new(("rebase-action-btn", idx), chip_label)
                    .label_size(LabelSize::Small)
                    .color(chip_color)
                    .style(ButtonStyle::Outlined)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .disabled(in_progress);
                let menu_owner = weak_self.clone();
                let action_menu = PopoverMenu::new(("rebase-action-menu", idx))
                    .trigger(trigger_button)
                    .menu(move |window, cx| {
                        let menu_owner = menu_owner.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for &candidate in SELECTABLE_ACTIONS {
                                let menu_owner = menu_owner.clone();
                                menu =
                                    menu.entry(action_label(candidate), None, move |window, cx| {
                                        menu_owner
                                            .update(cx, |this, cx| {
                                                this.set_action(idx, candidate, window, cx);
                                            })
                                            .ok();
                                    });
                            }
                            menu
                        }))
                    });

                let move_buttons = h_flex()
                    .flex_none()
                    .child(
                        IconButton::new(("rebase-move-up", idx), IconName::ArrowUp)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .disabled(in_progress || idx == 0)
                            .tooltip(Tooltip::text("Move up"))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.move_entry(idx, idx.saturating_sub(1), cx);
                            })),
                    )
                    .child(
                        IconButton::new(("rebase-move-down", idx), IconName::ArrowDown)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .disabled(in_progress || idx + 1 >= entry_count)
                            .tooltip(Tooltip::text("Move down"))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.move_entry(idx, idx + 1, cx);
                            })),
                    );

                let drag_payload = DraggedRebaseEntry {
                    index: idx,
                    short_sha: short_sha.clone(),
                    subject: subject.clone(),
                };
                // Only the header is draggable so text selection inside the
                // reword editor below doesn't start a row drag.
                let row_header = h_flex()
                    .id(("rebase-row-header", idx))
                    .w_full()
                    .gap_2()
                    .child(move_buttons)
                    .child(action_menu)
                    .child(
                        Label::new(short_sha)
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .when(reword_editor.is_none(), |this| {
                        this.child(Label::new(subject).size(LabelSize::Small).truncate())
                    })
                    .when(!in_progress, |this| {
                        this.cursor_grab()
                            .on_drag(drag_payload, |payload, _, _, cx| {
                                cx.new(|_| DraggedRebaseEntryView {
                                    short_sha: payload.short_sha.clone(),
                                    subject: payload.subject.clone(),
                                })
                            })
                    });

                v_flex()
                    .id(("rebase-row", idx))
                    .w_full()
                    .py_1()
                    .px_3()
                    .gap_1()
                    .drag_over::<DraggedRebaseEntry>(move |style, payload, _window, cx| {
                        if payload.index == idx {
                            style
                        } else {
                            style.bg(cx.theme().colors().drop_target_background)
                        }
                    })
                    .on_drop(
                        cx.listener(move |this, payload: &DraggedRebaseEntry, _window, cx| {
                            this.move_entry(payload.index, idx, cx);
                        }),
                    )
                    .child(row_header)
                    .when_some(reword_editor, |this, editor| {
                        this.child(
                            div()
                                .w_full()
                                .pl_8()
                                .py_1()
                                .child(editor.into_any_element()),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        // A live plan problem outranks a stale error from an earlier attempt,
        // since it's what the user has to fix before they can start again.
        let plan_error = self.plan_error();
        let plan_is_valid = plan_error.is_none();
        let footer_error = plan_error.or_else(|| self.last_error.clone());
        let has_footer_error = footer_error.is_some();

        let count_label: SharedString =
            format!("{entry_count} commit(s) onto {}", self.upstream).into();

        v_flex()
            .key_context("InteractiveRebaseModal")
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(ui::rems(40.))
            .max_h(ui::rems(40.))
            .overflow_hidden()
            .child(
                v_flex()
                    .w_full()
                    .p_3()
                    .border_b_1()
                    .border_color(theme.colors().border_variant)
                    .child(Label::new("Interactive rebase").size(LabelSize::Large))
                    .child(
                        Label::new(count_label)
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    ),
            )
            .child(
                div()
                    .id("rebase-rows")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .py_2()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows)
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .justify_between()
                    .when_some(footer_error, |this, error| {
                        this.child(Label::new(error).color(Color::Error).size(LabelSize::Small))
                    })
                    .when(!has_footer_error, |this| {
                        this.child(
                            Label::new(
                                "Pick an action per commit, drag or use the arrows to reorder.",
                            )
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("rebase-cancel", "Cancel")
                                    .style(ButtonStyle::Subtle)
                                    .disabled(in_progress)
                                    .on_click(cx.listener(|_, _, _window, cx| {
                                        cx.emit(DismissEvent);
                                    })),
                            )
                            .child(
                                Button::new(
                                    "rebase-start",
                                    if in_progress {
                                        "Rebasing…"
                                    } else {
                                        "Start rebase"
                                    },
                                )
                                .style(ButtonStyle::Filled)
                                .disabled(in_progress || !plan_is_valid)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.start_rebase(window, cx);
                                    },
                                )),
                            ),
                    ),
            )
    }
}
