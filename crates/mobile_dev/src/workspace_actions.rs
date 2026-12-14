//! Workspace actions that drive the mobile panel.

use super::*;

pub(super) fn register_workspace_actions(
    workspace: &mut Workspace,
    _: Option<&mut Window>,
    _: &mut Context<Workspace>,
) {
    workspace
        .register_action(|workspace, _: &ToggleFocus, window, cx| {
            // Only focusing the panel counts as use; toggling it closed doesn't.
            if workspace.toggle_panel_focus::<MobileDevPanel>(window, cx) {
                telemetry::lathe_feature_used(telemetry::LatheFeature::MobileDevices);
            }
        })
        .register_action(|workspace, _: &BuildAndRun, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.build_and_run(window, cx)
            });
        })
        .register_action(|workspace, _: &BuildEasPreview, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.start_build(BuildKind::EasPreview, MobilePlatform::Android, window, cx)
            });
        })
        .register_action(|workspace, _: &BuildEasPreviewIos, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.start_build(BuildKind::EasPreview, MobilePlatform::Ios, window, cx)
            });
        })
        .register_action(|_, _: &InstallApk, _, _| {
            log::warn!("mobile_dev: InstallApk is not yet implemented");
        })
        .register_action(|workspace, _: &OpenLogcat, window, cx| {
            if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.start_logcat(cx);
                });
            }
            workspace.toggle_panel_focus::<MobileDevPanel>(window, cx);
        })
        .register_action(|workspace, _: &PickDevice, window, cx| {
            if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.cycle_selected_device(cx);
                });
            }
            workspace.toggle_panel_focus::<MobileDevPanel>(window, cx);
        })
        .register_action(|_, _: &PairWirelessDevice, _, _| {
            log::warn!("mobile_dev: PairWirelessDevice is not yet implemented");
        })
        .register_action(|workspace, _: &InstallAndroidToolchain, window, cx| {
            if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
                workspace.focus_panel::<MobileDevPanel>(window, cx);
                panel.update(cx, |panel, cx| {
                    panel.start_toolchain_install(cx);
                });
            }
        })
        .register_action(|workspace, _: &InstallIosRuntime, window, cx| {
            if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
                workspace.focus_panel::<MobileDevPanel>(window, cx);
                panel.update(cx, |panel, cx| {
                    panel.start_ios_runtime_install(cx);
                });
            }
        })
        .register_action(|workspace, _: &StartMetro, window, cx| {
            if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
                panel.update(cx, |panel, cx| panel.start_metro(false, window, cx));
            }
        })
        .register_action(|workspace, _: &StopMetro, _, cx| {
            with_panel(workspace, cx, |panel, cx| {
                panel.close_terminals_titled("Metro", cx)
            });
        })
        .register_action(|workspace, _: &BootSimulator, _, cx| {
            with_panel(workspace, cx, |panel, cx| panel.boot_selected_simulator(cx));
        })
        .register_action(|workspace, _: &ShutdownSimulator, _, cx| {
            with_panel(workspace, cx, |panel, cx| {
                panel.shutdown_selected_simulator(cx)
            });
        })
        .register_action(|workspace, _: &PodInstall, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.pod_install(window, cx)
            });
        })
        .register_action(|workspace, _: &RunLint, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.run_named_script("lint", window, cx)
            });
        })
        .register_action(|workspace, _: &RunTests, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.run_named_script("test", window, cx)
            });
        })
        .register_action(|workspace, _: &RunE2eIos, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.run_named_script("test:e2e:ios", window, cx)
            });
        })
        .register_action(|workspace, _: &RunE2eAndroid, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.run_named_script("test:e2e:android", window, cx)
            });
        })
        .register_action(|workspace, _: &AdbReverse, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.adb_reverse(window, cx)
            });
        })
        .register_action(|workspace, _: &CreateAvd, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.create_avd(emulator::AvdProfile::Phone, window, cx)
            });
        })
        .register_action(|workspace, _: &CreateTabletAvd, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.create_avd(emulator::AvdProfile::Tablet, window, cx)
            });
        })
        .register_action(|workspace, _: &CreateFoldableAvd, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.create_avd(emulator::AvdProfile::Foldable, window, cx)
            });
        })
        .register_action(|workspace, _: &StartSpotlight, window, cx| {
            with_panel_in(workspace, window, cx, |panel, window, cx| {
                panel.start_spotlight(window, cx)
            });
        })
        .register_action(|workspace, _: &StopSpotlight, _, cx| {
            with_panel(workspace, cx, |panel, cx| {
                panel.close_terminals_titled("Spotlight", cx)
            });
        });
}

/// Like [`with_panel`] but threads the window through, for actions that spawn
/// terminals (which need a `Window` to build the [`TerminalView`]).
fn with_panel_in(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    f: impl FnOnce(&mut MobileDevPanel, &mut Window, &mut Context<MobileDevPanel>),
) {
    if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
        panel.update(cx, |panel, cx| f(panel, window, cx));
    }
}

/// Run `f` against the workspace's mobile panel if it exists. Keeps the action
/// handlers above to a single line each.
fn with_panel(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
    f: impl FnOnce(&mut MobileDevPanel, &mut Context<MobileDevPanel>),
) {
    if let Some(panel) = workspace.panel::<MobileDevPanel>(cx) {
        panel.update(cx, |panel, cx| f(panel, cx));
    }
}
