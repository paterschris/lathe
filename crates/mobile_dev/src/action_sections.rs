//! The panel's actions section and project name.

use super::*;

impl MobileDevPanel {
    /// One-click access to the operations that are otherwise only reachable
    /// through the command palette. Hidden until a mobile project is detected,
    /// and each button is shown only when the project supports it.
    pub(super) fn render_actions_section(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let project = self.mobile_project.clone()?;
        let build_label = match self.selected_platform() {
            MobilePlatform::Android => "Build & run (Android)",
            MobilePlatform::Ios => "Build & run (iOS)",
        };
        // Whether the selected device is a simulator, and if so whether it is
        // already booted (drives the boot/shutdown button).
        let simulator_booted = self
            .selected_apple_device()
            .filter(|device| device.kind == AppleDeviceKind::Simulator)
            .map(|device| device.state == AppleDeviceState::Booted);
        let has_android_device = self.selected_android_device().is_some();

        let mut row = h_flex()
            .w_full()
            .flex_wrap()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                Button::new("mobile-action-build-run", build_label)
                    .style(ui::ButtonStyle::Tinted(ui::TintColor::Success))
                    .label_size(LabelSize::Small)
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Debug build on the selected device", &BuildAndRun, cx)
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(BuildAndRun), cx);
                    }),
            )
            .child(
                Button::new("mobile-action-metro", "Start Metro")
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text("Start the Metro dev server in a terminal"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.start_metro(false, window, cx)),
                    ),
            )
            .child(
                Button::new("mobile-action-logs", "Logs")
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Stream the selected device's log", &OpenLogcat, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.start_logcat(cx))),
            );

        // Expo only: the LAN dev-server URL an emulator can't reach is the
        // usual Android-emulator failure, so offer a localhost variant.
        if project.kind == ProjectKind::Expo {
            row = row.child(
                Button::new("mobile-action-metro-localhost", "Metro (localhost)")
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(
                        "Start Metro on localhost so an Android emulator can reach it (via adb reverse)",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.start_metro(true, window, cx))),
            );
        }

        if let Some(booted) = simulator_booted {
            row = row.child(
                Button::new(
                    "mobile-action-simulator",
                    if booted {
                        "Shut down simulator"
                    } else {
                        "Boot simulator"
                    },
                )
                .style(ui::ButtonStyle::Filled)
                .label_size(LabelSize::Small)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if booted {
                        this.shutdown_selected_simulator(cx);
                    } else {
                        this.boot_selected_simulator(cx);
                    }
                })),
            );
        }

        if project.has_podfile {
            row = row.child(
                Button::new("mobile-action-pods", "Install pods")
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(|_window, cx| Tooltip::for_action("Run pod install", &PodInstall, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.pod_install(window, cx))),
            );
        }

        if has_android_device {
            row = row.child(
                Button::new("mobile-action-adb-reverse", "adb reverse")
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Forward Metro to the device", &AdbReverse, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.adb_reverse(window, cx))),
            );
        }

        row = row.child(
            Button::new("mobile-action-spotlight", "Spotlight")
                .style(ui::ButtonStyle::Filled)
                .label_size(LabelSize::Small)
                .on_click(cx.listener(|this, _, window, cx| this.start_spotlight(window, cx))),
        );

        if project.uses_eas {
            row = row.child(
                Button::new("mobile-action-eas-android", "EAS preview (Android)")
                    .style(ui::ButtonStyle::Tinted(ui::TintColor::Accent))
                    .label_size(LabelSize::Small)
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Cloud preview build", &BuildEasPreview, cx)
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(BuildEasPreview), cx);
                    }),
            );
            if cfg!(target_os = "macos") {
                row = row.child(
                    Button::new("mobile-action-eas-ios", "EAS preview (iOS)")
                        .style(ui::ButtonStyle::Tinted(ui::TintColor::Accent))
                        .label_size(LabelSize::Small)
                        .tooltip(|_window, cx| {
                            Tooltip::for_action("Cloud preview build", &BuildEasPreviewIos, cx)
                        })
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(BuildEasPreviewIos), cx);
                        }),
                );
            }
        }

        Some(row)
    }

    /// The active project's name, as a dropdown of every detected project when
    /// the workspace holds more than one.
    pub(super) fn render_project_name(
        &self,
        project: &MobileProject,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = SharedString::from(project.display_name.clone());
        if self.mobile_projects.len() < 2 {
            return Label::new(name).size(LabelSize::Small).into_any_element();
        }
        let options: Vec<(SharedString, PathBuf)> = self
            .mobile_projects
            .iter()
            .map(|project| {
                (
                    SharedString::from(project.display_name.clone()),
                    project.root.clone(),
                )
            })
            .collect();
        let active_root = project.root.clone();
        let panel = cx.entity();
        PopoverMenu::new("mobile-project")
            .trigger(
                Button::new("mobile-project-trigger", name)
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
                let active_root = active_root.clone();
                Some(ContextMenu::build(
                    window,
                    cx,
                    move |mut menu, _window, _cx| {
                        for (index, (name, root)) in options.iter().enumerate() {
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                name.clone(),
                                *root == active_root,
                                IconPosition::Start,
                                None,
                                move |_window, cx| {
                                    panel.update(cx, |panel, cx| {
                                        panel.select_mobile_project(index, cx);
                                    });
                                },
                            );
                        }
                        menu
                    },
                ))
            })
            .into_any_element()
    }
}
