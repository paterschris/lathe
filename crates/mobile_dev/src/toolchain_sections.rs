//! The panel's log, toolchain and install sections.

use super::*;

impl MobileDevPanel {
    pub(super) fn render_logcat_section(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let state = self.logcat_state.as_ref()?;
        let border_color = cx.theme().colors().border;

        let visible_lines: Vec<SharedString> =
            state.lines.iter().rev().take(80).rev().cloned().collect();
        let panel = cx.weak_entity();

        // The pid annotation only means something for logcat; the iOS log
        // stream is filtered by process name instead.
        let pid_label = match (state.platform, state.pid) {
            (MobilePlatform::Android, Some(pid)) => Some(SharedString::from(format!("pid {pid}"))),
            (MobilePlatform::Android, None) => Some(SharedString::from("app not running")),
            (MobilePlatform::Ios, _) => None,
        };
        let title = match state.platform {
            MobilePlatform::Android => "Logcat",
            MobilePlatform::Ios => "Device log",
        };

        let header = h_flex()
            .gap_2()
            .child(
                ui::Icon::new(IconName::Terminal)
                    .size(ui::IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(Label::new(title).size(LabelSize::Small))
            .child(
                Label::new(state.target.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .child(
                Label::new(state.device_label.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when_some(pid_label, |this, pid_label| {
                this.child(
                    Label::new(pid_label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(
                // The log streams, so join it only when copied rather than on
                // every render.
                CopyButton::new("mobile-logcat-copy", "")
                    .tooltip_label("Copy log")
                    .custom_on_click(move |_, cx| {
                        cx.stop_propagation();
                        let Some(panel) = panel.upgrade() else {
                            return;
                        };
                        let text = panel
                            .read(cx)
                            .logcat_state
                            .as_ref()
                            .map(|state| {
                                state
                                    .lines
                                    .iter()
                                    .map(|line| line.as_ref())
                                    .collect::<Vec<&str>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    }),
            );

        let error_line = state.error.as_ref().map(|err| {
            Label::new(err.clone())
                .size(LabelSize::XSmall)
                .color(Color::Error)
        });

        let mut log = v_flex().w_full().gap_0p5();
        for line in visible_lines {
            log = log.child(Label::new(line).size(LabelSize::XSmall).color(Color::Muted));
        }

        Some(
            v_flex()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(border_color)
                .child(header)
                .when_some(error_line, |this, line| this.child(line))
                .child(
                    div()
                        .id("mobile-logcat-output")
                        .h(px(240.))
                        .w_full()
                        .overflow_y_scroll()
                        .occlude()
                        .child(log),
                ),
        )
    }

    pub(super) fn render_toolchain_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let mut section = v_flex()
            .w_full()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(border_color);

        let header = h_flex()
            .gap_2()
            .child(
                Label::new("Android toolchain")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(div().flex_1());

        let Some(status) = self.toolchain_status.as_ref() else {
            return section.child(header).child(
                Label::new("Checking toolchain...")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        };

        let installing = self
            .toolchain_install
            .as_ref()
            .is_some_and(|state| state.status == BuildStatus::Running);

        let header = if installing {
            header.child(
                Label::new("installing...")
                    .size(LabelSize::XSmall)
                    .color(Color::Info),
            )
        } else if status.all_present() {
            header.child(
                Label::new("ready")
                    .size(LabelSize::XSmall)
                    .color(Color::Success),
            )
        } else {
            header.child(
                Button::new("mobile-toolchain-install", "Install missing")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.start_toolchain_install(cx))),
            )
        };
        section = section.child(header);

        for (name, component) in [
            ("JDK 17", &status.jdk),
            ("SDK command-line tools", &status.sdk),
            ("Platform tools (adb)", &status.platform_tools),
            ("SDK licenses", &status.licenses),
        ] {
            let (state_label, color) = match component {
                toolchain::ComponentStatus::Managed(_) => ("managed", Color::Success),
                toolchain::ComponentStatus::System(_) => ("system", Color::Default),
                toolchain::ComponentStatus::Missing => ("missing", Color::Warning),
            };
            section = section.child(
                h_flex()
                    .gap_2()
                    .child(Label::new(name).size(LabelSize::XSmall))
                    .child(div().flex_1())
                    .child(Label::new(state_label).size(LabelSize::XSmall).color(color)),
            );
        }

        if let Some(install) = self.toolchain_install.as_ref() {
            if let BuildStatus::Failure(reason) = &install.status {
                section = section.child(
                    Label::new(reason.clone())
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                );
            }
            section = section.child(Self::render_install_log("mobile-toolchain-output", install));
        }

        section
    }

    fn render_install_log(id: &'static str, install: &ToolchainInstallUiState) -> impl IntoElement {
        let mut log = v_flex().w_full();
        for line in install.lines.iter().rev().take(30).rev() {
            log = log.child(
                Label::new(line.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        }
        div()
            .id(id)
            .h(px(120.))
            .w_full()
            .overflow_y_scroll()
            .occlude()
            .child(log)
    }

    /// Xcode and friends. macOS only; Xcode itself can't be auto-installed,
    /// so the header action is a link when it's missing and a runtime
    /// download when only the simulator runtime is.
    pub(super) fn render_apple_toolchain_section(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let border_color = cx.theme().colors().border;
        let section = v_flex()
            .w_full()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(border_color);

        let header = h_flex()
            .gap_2()
            .child(
                Label::new("Apple toolchain")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when_some(
                self.apple_toolchain_status
                    .as_ref()
                    .and_then(|status| status.xcode_version.clone()),
                |this, version| {
                    this.child(
                        Label::new(version)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                },
            )
            .child(div().flex_1());

        let Some(status) = self.apple_toolchain_status.as_ref() else {
            return Some(
                section.child(header).child(
                    Label::new("Checking toolchain...")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
        };

        let installing = self
            .apple_install
            .as_ref()
            .is_some_and(|state| state.status == BuildStatus::Running);

        let header = if installing {
            header.child(
                Label::new("downloading...")
                    .size(LabelSize::XSmall)
                    .color(Color::Info),
            )
        } else if status.all_present() {
            header.child(
                Label::new("ready")
                    .size(LabelSize::XSmall)
                    .color(Color::Success),
            )
        } else if !status.xcode.is_present() {
            header.child(
                Button::new("mobile-get-xcode", "Get Xcode")
                    .label_size(LabelSize::Small)
                    .on_click(|_, _, cx| cx.open_url("https://developer.apple.com/xcode/")),
            )
        } else if !status.ios_runtime.is_present() {
            header.child(
                Button::new("mobile-ios-runtime-install", "Download iOS runtime")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.start_ios_runtime_install(cx))),
            )
        } else {
            // Only CocoaPods is missing; there's no safe automated install,
            // so the hint below carries the action.
            header
        };
        let mut section = section.child(header);

        for (name, component) in [
            ("Xcode", &status.xcode),
            ("iOS simulator runtime", &status.ios_runtime),
            ("CocoaPods", &status.cocoapods),
        ] {
            let (state_label, color) = match component {
                toolchain::ComponentStatus::Managed(_) | toolchain::ComponentStatus::System(_) => {
                    ("installed", Color::Success)
                }
                toolchain::ComponentStatus::Missing => ("missing", Color::Warning),
            };
            section = section.child(
                h_flex()
                    .gap_2()
                    .child(Label::new(name).size(LabelSize::XSmall))
                    .child(div().flex_1())
                    .child(Label::new(state_label).size(LabelSize::XSmall).color(color)),
            );
        }

        if status.xcode.is_present() && !status.cocoapods.is_present() {
            section = section.child(
                Label::new(
                    "Install CocoaPods (e.g. `brew install cocoapods`) to enable local iOS builds.",
                )
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            );
        }

        if let Some(install) = self.apple_install.as_ref() {
            if let BuildStatus::Failure(reason) = &install.status {
                section = section.child(
                    Label::new(reason.clone())
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                );
            }
            section = section.child(Self::render_install_log(
                "mobile-apple-toolchain-output",
                install,
            ));
        }

        Some(section)
    }
}
