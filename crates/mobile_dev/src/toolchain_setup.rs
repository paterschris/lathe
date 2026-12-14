//! Detecting the Android and Apple toolchains and offering, running and reporting their installs.

use super::*;

impl MobileDevPanel {
    pub(super) fn spawn_toolchain_detection(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let status = cx.background_spawn(async { toolchain::detect() }).await;
            this.update(cx, |panel, cx| {
                panel.toolchain_status = Some(status);
                panel.maybe_offer_toolchain_install(cx);
                cx.notify();
            })
            .ok();
        })
    }

    pub(super) fn spawn_apple_toolchain_detection(cx: &mut Context<Self>) -> Task<()> {
        // Detection runs `xcode-select` and `xcodebuild` as async child processes,
        // whose reaper thread breaks the deterministic scheduler in app tests.
        if !cfg!(target_os = "macos") || cx.is_test() {
            return Task::ready(());
        }
        cx.spawn(async move |this, cx| {
            let status = cx.background_spawn(apple::detect()).await;
            this.update(cx, |panel, cx| {
                panel.apple_toolchain_status = Some(status);
                cx.notify();
            })
            .ok();
        })
    }

    /// Once both detections have finished and this turns out to be an Expo
    /// project with toolchain components missing, offer the managed install
    /// via a workspace notification. Fires at most once per panel instance.
    pub(super) fn maybe_offer_toolchain_install(&mut self, cx: &mut Context<Self>) {
        struct ToolchainInstallOffer;

        if self.toolchain_offer_made
            || self.mobile_project.is_none()
            || self.toolchain_install.is_some()
        {
            return;
        }
        let Some(status) = self.toolchain_status.as_ref() else {
            return;
        };
        if status.all_present() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };

        self.toolchain_offer_made = true;
        workspace.update(cx, |workspace, cx| {
            workspace.show_notification(
                NotificationId::unique::<ToolchainInstallOffer>(),
                cx,
                |cx| {
                    cx.new(|cx| {
                        MessageNotification::new(
                            "This is a mobile project, but some of the Android build tools it \
                             needs are missing. Lathe can download JDK 17 and the Android SDK \
                             into a managed directory and accept the SDK licenses for you.",
                            cx,
                        )
                        .with_title("Install Android toolchain?")
                        .primary_message("Install")
                        .primary_icon(IconName::Download)
                        .primary_on_click(|window, cx| {
                            window.dispatch_action(Box::new(InstallAndroidToolchain), cx);
                        })
                    })
                },
            );
        });
    }

    fn refresh_toolchain(&mut self, cx: &mut Context<Self>) {
        self._toolchain_detector = Self::spawn_toolchain_detection(cx);
    }

    fn refresh_apple_toolchain(&mut self, cx: &mut Context<Self>) {
        self._apple_toolchain_detector = Self::spawn_apple_toolchain_detection(cx);
    }

    /// Forward install progress events into one of the panel's install-state
    /// fields (`target`), re-running the matching toolchain detection when
    /// the install finishes.
    fn spawn_install_forwarder(
        events: smol::channel::Receiver<toolchain::InstallEvent>,
        target: fn(&mut Self) -> &mut Option<ToolchainInstallUiState>,
        refresh: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            pin_mut!(events);
            while let Some(event) = events.next().await {
                let Ok(_) = this.update(cx, |panel, cx| {
                    match event {
                        toolchain::InstallEvent::Line(line) => {
                            if let Some(state) = target(panel).as_mut() {
                                state.lines.push(line);
                                if state.lines.len() > BUILD_OUTPUT_LINE_CAP {
                                    let overflow = state.lines.len() - BUILD_OUTPUT_LINE_CAP;
                                    state.lines.drain(..overflow);
                                }
                            }
                        }
                        toolchain::InstallEvent::Finished(outcome) => {
                            if let Some(state) = target(panel).as_mut() {
                                state.status = match outcome {
                                    toolchain::InstallOutcome::Success => BuildStatus::Success,
                                    toolchain::InstallOutcome::Failure(reason) => {
                                        BuildStatus::Failure(reason)
                                    }
                                };
                            }
                            refresh(panel, cx);
                        }
                    }
                    cx.notify();
                }) else {
                    break;
                };
            }
        })
    }

    /// Kick off (or ignore, if one is already running) a managed toolchain
    /// install, streaming its progress into the panel's toolchain section.
    pub fn start_toolchain_install(&mut self, cx: &mut Context<Self>) {
        if self
            .toolchain_install
            .as_ref()
            .is_some_and(|state| state.status == BuildStatus::Running)
        {
            return;
        }

        let session = toolchain::InstallSession::spawn(cx.http_client());
        let forwarder = Self::spawn_install_forwarder(
            session.events(),
            |panel| &mut panel.toolchain_install,
            |panel, cx| panel.refresh_toolchain(cx),
            cx,
        );

        self.toolchain_install = Some(ToolchainInstallUiState {
            status: BuildStatus::Running,
            lines: Vec::new(),
            _forwarder: forwarder,
        });
        cx.notify();
    }

    /// Kick off (or ignore, if one is already running) the iOS simulator
    /// runtime download, streaming its progress into the Apple toolchain
    /// section.
    pub fn start_ios_runtime_install(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            log::warn!("mobile_dev: the iOS simulator runtime requires macOS");
            return;
        }
        if self
            .apple_install
            .as_ref()
            .is_some_and(|state| state.status == BuildStatus::Running)
        {
            return;
        }

        let session = apple::RuntimeInstallSession::spawn();
        let forwarder = Self::spawn_install_forwarder(
            session.events(),
            |panel| &mut panel.apple_install,
            |panel, cx| panel.refresh_apple_toolchain(cx),
            cx,
        );

        self.apple_install = Some(ToolchainInstallUiState {
            status: BuildStatus::Running,
            lines: Vec::new(),
            _forwarder: forwarder,
        });
        cx.notify();
    }
}
