//! The panel's project, scripts, terminals and README sections, and the panel's layout.

use super::*;

impl MobileDevPanel {
    fn render_project_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let v = v_flex().w_full().gap_1().px_3().py_2();
        if !self.project_scanned {
            return v.child(
                Label::new("Scanning workspace for a mobile project...")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        match &self.mobile_project {
            Some(project) => v
                .child(
                    Label::new("Project")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            ui::Icon::new(IconName::Folder)
                                .size(ui::IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(self.render_project_name(project, cx))
                        .child(div().flex_1())
                        .child(
                            Label::new(project.kind.label())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(project.package_manager.label())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new("Android package")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(SharedString::from(
                                project
                                    .android_package
                                    .clone()
                                    .unwrap_or_else(|| "(not set)".to_string()),
                            ))
                            .size(LabelSize::XSmall)
                            .color(
                                if project.android_package.is_some() {
                                    Color::Default
                                } else {
                                    Color::Warning
                                },
                            ),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new("iOS bundle id")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(SharedString::from(
                                project
                                    .ios_bundle_identifier
                                    .clone()
                                    .unwrap_or_else(|| "(not set)".to_string()),
                            ))
                            .size(LabelSize::XSmall)
                            .color(
                                if project.ios_bundle_identifier.is_some() {
                                    Color::Default
                                } else {
                                    Color::Warning
                                },
                            ),
                        ),
                ),
            None => v
                .child(
                    Label::new("No mobile project detected")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(
                        "Open a React Native or Expo project (a package.json with a react-native \
                         or expo dependency, or ios/ and android/ folders) to enable build and run \
                         actions.",
                    )
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                ),
        }
    }

    /// A labeled dropdown of `options`; picking one sets the iOS scheme (when
    /// `is_scheme`) or the Android variant.
    pub(super) fn render_selection_dropdown(
        &self,
        label: &'static str,
        id: &'static str,
        options: Vec<SharedString>,
        selected: Option<SharedString>,
        is_scheme: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let trigger_label = selected
            .clone()
            .unwrap_or_else(|| SharedString::from("Select"));
        let panel = cx.entity();
        let menu = PopoverMenu::new(id)
            .trigger(
                Button::new(SharedString::from(format!("{id}-trigger")), trigger_label)
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        ui::Icon::new(IconName::ChevronDown)
                            .size(ui::IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| {
                let panel = panel.clone();
                let options = options.clone();
                let selected = selected.clone();
                Some(ContextMenu::build(
                    window,
                    cx,
                    move |mut menu, _window, _cx| {
                        for option in &options {
                            let toggled = selected.as_ref() == Some(option);
                            let value = option.clone();
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                option.clone(),
                                toggled,
                                IconPosition::Start,
                                None,
                                move |_window, cx| {
                                    let value = value.clone();
                                    panel.update(cx, |panel, cx| {
                                        if is_scheme {
                                            panel.selected_scheme = Some(value);
                                        } else {
                                            panel.selected_variant = Some(value);
                                        }
                                        cx.notify();
                                    });
                                },
                            );
                        }
                        menu
                    },
                ))
            });
        h_flex()
            .w_full()
            .gap_2()
            .child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .child(menu)
    }

    /// A button per `package.json` script, so every command the project
    /// defines is one click away. Scripts that need positional arguments print
    /// their own usage into the output pane, which is itself useful feedback.
    fn render_scripts_section(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let project = self.mobile_project.as_ref()?;
        if project.scripts.is_empty() {
            return None;
        }
        let mut row = h_flex().w_full().flex_wrap().gap_1();
        for (index, script) in project.scripts.iter().enumerate() {
            let name = script.name.clone();
            let command = script.command.clone();
            row = row.child(
                Button::new(("mobile-script", index), script.name.clone())
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(command))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_project_script(&name, window, cx);
                    })),
            );
        }
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(
                    Label::new("Scripts")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(row),
        )
    }

    /// Interactive terminal tabs (Metro, builds, scripts): a tab strip plus
    /// the active terminal, fully interactive with its own scrollback.
    fn render_terminals_section(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.terminals.is_empty() {
            return None;
        }
        let active = self.active_terminal.min(self.terminals.len() - 1);
        let border = cx.theme().colors().border;

        let mut tabs = h_flex().w_full().gap_1().flex_wrap();
        for (index, tab) in self.terminals.iter().enumerate() {
            let is_active = index == active;
            let id = tab.id;
            tabs = tabs.child(
                h_flex()
                    .id(("mobile-term-tab", tab.id))
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(is_active, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .when(!is_active, |this| {
                        this.hover(|style| style.bg(cx.theme().colors().element_hover))
                    })
                    .child(Label::new(tab.title.clone()).size(LabelSize::Small))
                    .child(
                        ui::IconButton::new(("mobile-term-close", tab.id), IconName::Close)
                            .icon_size(ui::IconSize::XSmall)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.close_terminal(id, cx)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_terminal = index;
                        cx.notify();
                    })),
            );
        }

        let view = self.terminals[active].view.clone();
        Some(
            v_flex()
                .w_full()
                .border_t_1()
                .border_color(border)
                .child(h_flex().w_full().px_3().py_1().child(tabs))
                .child(div().w_full().h(px(320.)).occlude().child(view)),
        )
    }

    /// Run/start commands scraped from the project's README, so the panel
    /// suggests how to run this specific app. Hidden when the README yielded
    /// no recognizable commands.
    fn render_readme_section(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let project = self.mobile_project.as_ref()?;
        if project.readme_run_hints.is_empty() {
            return None;
        }
        let mut rows = v_flex().w_full().gap_1();
        for (index, hint) in project.readme_run_hints.iter().enumerate() {
            rows = rows.child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        ui::Icon::new(IconName::Terminal)
                            .size(ui::IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(hint.clone()).size(LabelSize::XSmall))
                    .child(div().flex_1())
                    .child(
                        CopyButton::new(("mobile-readme-hint", index), hint.clone())
                            .tooltip_label("Copy command"),
                    ),
            );
        }
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(
                    Label::new("How to run (from README)")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    if project.readme_run_hints.len() > README_INLINE_HINT_LIMIT {
                        // Long list: its own scrollable, occluded pane.
                        div()
                            .id("mobile-readme-scroll")
                            .max_h(px(160.))
                            .w_full()
                            .overflow_y_scroll()
                            .occlude()
                            .child(rows)
                            .into_any_element()
                    } else {
                        // Short list: flow with the panel so hovering it doesn't
                        // lock the panel's scroll (occlude would block a pane that
                        // has nothing to scroll).
                        rows.into_any_element()
                    },
                ),
        )
    }
}

impl Render for MobileDevPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        v_flex()
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        ui::Icon::new(IconName::ToolHammer)
                            .size(ui::IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Headline::new("Mobile development").size(HeadlineSize::XSmall))
                    .child(div().flex_1())
                    .child(
                        Label::new(format!(
                            "{} device(s)",
                            self.device_state.devices.len() + self.apple_device_state.devices.len()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    ),
            )
            .child(
                // The section stack easily outgrows the dock, especially with
                // both toolchains and a simulator roster; everything below
                // the header scrolls as one body.
                v_flex()
                    .id("mobile-panel-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(self.render_project_section(cx))
                    .when_some(self.render_readme_section(cx), |this, section| {
                        this.child(section)
                    })
                    .when_some(self.render_scripts_section(cx), |this, section| {
                        this.child(section)
                    })
                    .when_some(self.render_actions_section(cx), |this, section| {
                        this.child(section)
                    })
                    .child(self.render_devices_section(cx))
                    .child(self.render_toolchain_section(cx))
                    .when_some(self.render_apple_toolchain_section(cx), |this, section| {
                        this.child(section)
                    })
                    .when_some(self.render_terminals_section(cx), |this, section| {
                        this.child(section)
                    })
                    .when_some(self.render_logcat_section(cx), |this, section| {
                        this.child(section)
                    }),
            )
    }
}
