//! Mobile development panel for Lathe.
//!
//! Surfaces a bottom-dock panel with device picker, log tailing, and build
//! controls when a React Native / Expo project is detected in the active
//! workspace. The ADB integration lives in [`adb`], the iOS/Xcode
//! integration in [`apple`]; this module is the GPUI surface that consumes
//! them.

mod action_sections;
pub mod adb;
pub mod apple;
pub mod build;
pub mod commands;
mod device_logs;
mod device_menus;
mod device_picker;
mod devices;
pub mod emulator;
pub mod mobile_project;
mod project_sections;
mod running;
pub mod toolchain;
mod toolchain_sections;
mod toolchain_setup;
mod workspace_actions;

pub use device_picker::MobileDeviceSelector;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt as _;
use futures::pin_mut;
use gpui::{
    App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity, Window, actions, div, px,
};
use project::Project;
use serde::{Deserialize, Serialize};
use settings::{IntoGpui, RegisterSetting, Settings};
use task::{
    HideStrategy, RevealStrategy, RevealTarget, SaveStrategy, Shell, SpawnInTerminal, TaskId,
};
use terminal_view::TerminalView;
use ui::prelude::*;
use ui::{
    Color, ContextMenu, CopyButton, Headline, HeadlineSize, IconName, IconPosition, Label,
    LabelSize, PopoverMenu, Tooltip, h_flex, v_flex,
};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

use crate::adb::AdbDevice;
use crate::apple::{AppleDevice, AppleDeviceKind, AppleDeviceState};
use crate::build::{BuildKind, MobilePlatform};
use crate::commands::ResolvedCommand;
use crate::mobile_project::{MobileProject, ProjectKind};

use workspace_actions::{register_workspace_actions};

const PANEL_KEY: &str = "MobileDevPanel";
const DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Slower than the ADB cadence: `devicectl` takes noticeably longer per
/// invocation than `adb devices`.
const APPLE_DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// AVD listing barely changes, so poll it lazily.
const AVD_POLL_INTERVAL: Duration = Duration::from_secs(15);
const BUILD_OUTPUT_LINE_CAP: usize = 500;
const LOGCAT_LINE_CAP: usize = 1000;
/// Up to this many README run-hints render inline (flowing with the panel
/// scroll); beyond it the section becomes its own fixed-height scroll pane.
const README_INLINE_HINT_LIMIT: usize = 8;

#[derive(Debug, RegisterSetting)]
pub struct MobileDevPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
}

impl Settings for MobileDevPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let panel = content.mobile_dev_panel.as_ref().unwrap();
        Self {
            button: panel.button.unwrap(),
            dock: panel.dock.unwrap().into(),
            default_width: panel.default_width.unwrap().into_gpui(),
        }
    }
}

actions!(
    mobile_dev,
    [
        /// Build the active mobile project as a debug variant and run it on the picked device
        /// (Android or iOS, following the device selection).
        BuildAndRun,
        /// Build a preview APK for Android in the cloud via EAS.
        BuildEasPreview,
        /// Build a preview app for iOS in the cloud via EAS.
        BuildEasPreviewIos,
        /// Install the most recent local APK on the picked device.
        InstallApk,
        /// Stream the picked device's log in the Mobile panel.
        OpenLogcat,
        /// Cycle through connected devices.
        PickDevice,
        /// Pair a wireless ADB device.
        PairWirelessDevice,
        /// Download JDK 17 and the Android SDK into a Lathe-managed directory.
        InstallAndroidToolchain,
        /// Download the iOS simulator runtime via xcodebuild.
        InstallIosRuntime,
        /// Start the Metro bundler for the active project.
        StartMetro,
        /// Stop the running Metro bundler.
        StopMetro,
        /// Boot the selected iOS simulator.
        BootSimulator,
        /// Shut down the selected iOS simulator.
        ShutdownSimulator,
        /// Install iOS CocoaPods for the active project.
        PodInstall,
        /// Run the project's lint script.
        RunLint,
        /// Run the project's test script.
        RunTests,
        /// Run the project's iOS end-to-end (Appium) test script.
        RunE2eIos,
        /// Run the project's Android end-to-end (Appium) test script.
        RunE2eAndroid,
        /// Forward the Metro dev-server port to a USB-attached Android device.
        AdbReverse,
        /// Create a default Android phone emulator (AVD) within Lathe.
        CreateAvd,
        /// Create a default Android tablet emulator (AVD) within Lathe.
        CreateTabletAvd,
        /// Create a default Android foldable emulator (AVD) within Lathe.
        CreateFoldableAvd,
        /// Launch the Spotlight sidecar for live Sentry monitoring.
        StartSpotlight,
        /// Stop the running Spotlight sidecar.
        StopSpotlight,
        /// Toggle the Mobile panel's focus.
        ToggleFocus,
    ]
);

/// One-time initialization. Currently wires action handlers; richer
/// project-detection and event subscription will land in later commits.
pub fn init(cx: &mut App) {
    cx.observe_new(register_workspace_actions).detach();
}

/// POSIX single-quote escaping for embedding a path/arg in a shell command.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Join `commands` into one `&&`-chained shell command, each step `cd`-ing into
/// its own working directory first. When any step needs the managed Android
/// toolchain, its env is exported up front (prepended to `$PATH` so the user's
/// shell PATH still wins for everything else).
fn build_compound_command(
    commands: &[ResolvedCommand],
    toolchain: Option<&toolchain::ToolchainStatus>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if commands.iter().any(|command| command.wants_android_env) {
        let exports = android_export_prefix(toolchain);
        if !exports.is_empty() {
            parts.push(exports);
        }
    }
    for command in commands {
        let mut step = format!(
            "cd {} && {}",
            shell_quote(&command.cwd.to_string_lossy()),
            shell_quote(&command.program)
        );
        for arg in &command.args {
            step.push(' ');
            step.push_str(&shell_quote(arg));
        }
        parts.push(step);
    }
    parts.join(" && ")
}

/// `export`s for the Lathe-managed Android toolchain, or an empty string when
/// nothing is managed (the user's own env is assumed set up).
fn android_export_prefix(toolchain: Option<&toolchain::ToolchainStatus>) -> String {
    let Some(status) = toolchain else {
        return String::new();
    };
    let mut exports: Vec<String> = Vec::new();
    if let toolchain::ComponentStatus::Managed(home) = &status.jdk {
        exports.push(format!(
            "export JAVA_HOME={}",
            shell_quote(&home.to_string_lossy())
        ));
    }
    if let toolchain::ComponentStatus::Managed(sdk) = &status.sdk {
        let sdk = sdk.to_string_lossy();
        exports.push(format!("export ANDROID_HOME={}", shell_quote(&sdk)));
        exports.push(format!("export ANDROID_SDK_ROOT={}", shell_quote(&sdk)));
        // Double-quoted so $PATH expands; managed SDK paths never contain
        // spaces (see toolchain::managed_root).
        exports.push(format!(
            "export PATH=\"{sdk}/platform-tools:{sdk}/cmdline-tools/latest/bin:$PATH\""
        ));
    }
    exports.join(" && ")
}

#[derive(Default, Serialize, Deserialize)]
#[allow(dead_code)] // wired up by the panel-serialization commit in Phase 2.
struct SerializedMobileDevPanel {
    width: Option<Pixels>,
}

/// What the device-tracking task most recently reported.
#[derive(Clone, Default)]
struct DeviceListState {
    devices: Vec<AdbDevice>,
    error: Option<SharedString>,
    /// `false` until the first successful poll, used to show a loading state.
    loaded: bool,
}

/// What the Apple device-tracking task most recently reported.
#[derive(Clone, Default)]
struct AppleDeviceListState {
    devices: Vec<AppleDevice>,
    error: Option<SharedString>,
    loaded: bool,
}

/// Identity of the device the user picked, across both platforms. `id` is
/// an ADB serial for Android and a CoreSimulator/CoreDevice UDID for iOS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectedDevice {
    pub(crate) platform: MobilePlatform,
    pub(crate) id: SharedString,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum BuildStatus {
    Running,
    Success,
    Failure(SharedString),
}

/// Live state for an active log tail (Android logcat or an iOS simulator's
/// unified log).
struct LogcatUiState {
    platform: MobilePlatform,
    /// Serial for Android, device name for iOS.
    device_label: SharedString,
    /// Android package id, or the iOS process-name filter.
    target: SharedString,
    pid: Option<u32>,
    lines: VecDeque<SharedString>,
    error: Option<SharedString>,
    _forwarder: Task<()>,
}

/// Live state for a running (or most-recent) managed toolchain install.
struct ToolchainInstallUiState {
    status: BuildStatus,
    lines: Vec<SharedString>,
    _forwarder: Task<()>,
}

/// One interactive terminal tab: a PTY-backed process (Metro, a build, a
/// script) rendered as a real terminal with input, scrollback, and colors.
/// Dropping the [`TerminalView`] tears down the terminal and kills its child.
struct TerminalTab {
    id: usize,
    title: SharedString,
    view: Entity<TerminalView>,
}

/// Bottom-dock panel for mobile development.
pub struct MobileDevPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    width: Option<Pixels>,
    device_state: DeviceListState,
    apple_device_state: AppleDeviceListState,
    /// The currently selected device, if any.
    selected_device: Option<SelectedDevice>,
    /// Every React Native / Expo project detected across the workspace's
    /// folders, in worktree order.
    mobile_projects: Vec<MobileProject>,
    /// The project that build, run and script actions target, chosen from
    /// `mobile_projects`. `None` while detection is in flight or when the
    /// workspace has no mobile project.
    mobile_project: Option<MobileProject>,
    /// `true` once the first detection pass has completed (so we can show
    /// the "not a mobile project" empty state instead of a perpetual
    /// loading spinner).
    project_scanned: bool,
    /// Installed Android emulator (AVD) names, from `emulator -list-avds`.
    avds: Vec<SharedString>,
    /// The iOS scheme chosen for the native Build & run, if the project has
    /// shared schemes. Defaults to the first detected scheme.
    selected_scheme: Option<SharedString>,
    /// The Android gradle variant chosen for the native Build & run.
    selected_variant: Option<SharedString>,
    /// Interactive terminal tabs, one per started process.
    terminals: Vec<TerminalTab>,
    active_terminal: usize,
    next_terminal_id: usize,
    logcat_state: Option<LogcatUiState>,
    toolchain_status: Option<toolchain::ToolchainStatus>,
    toolchain_install: Option<ToolchainInstallUiState>,
    apple_toolchain_status: Option<apple::AppleToolchainStatus>,
    /// Reuses the toolchain-install UI shape for the iOS simulator runtime
    /// download driven by `xcodebuild -downloadPlatform`.
    apple_install: Option<ToolchainInstallUiState>,
    /// Whether this panel already offered the toolchain install via a
    /// workspace notification (once per workspace session, so a dismissal
    /// isn't nagged).
    toolchain_offer_made: bool,
    panel_active: bool,
    /// adb, simctl/devicectl and AVD polling. Each poll spawns subprocesses, and
    /// this panel exists in every workspace, so it only runs while the panel is
    /// open or the project is a mobile project (which shows the status-bar picker).
    device_trackers: Option<[Task<()>; 3]>,
    _project_detector: Task<()>,
    _toolchain_detector: Task<()>,
    _apple_toolchain_detector: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl MobileDevPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
            cx.new(|cx| Self::new(workspace, window, cx))
        })?;
        Ok(panel)
    }

    fn new(workspace: &Workspace, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let project = workspace.project().clone();

        let worktree_subscription = cx.subscribe(&project, |panel, _, event, cx| match event {
            project::Event::WorktreeAdded(_)
            | project::Event::WorktreeRemoved(_)
            | project::Event::WorktreeOrderChanged => {
                panel._project_detector = panel.spawn_project_detection(cx);
            }
            _ => {}
        });

        let mut panel = Self {
            workspace: workspace.weak_handle(),
            project,
            focus_handle,
            width: None,
            device_state: DeviceListState::default(),
            apple_device_state: AppleDeviceListState::default(),
            selected_device: None,
            mobile_projects: Vec::new(),
            mobile_project: None,
            project_scanned: false,
            avds: Vec::new(),
            selected_scheme: None,
            selected_variant: None,
            terminals: Vec::new(),
            active_terminal: 0,
            next_terminal_id: 0,
            logcat_state: None,
            toolchain_status: None,
            toolchain_install: None,
            apple_toolchain_status: None,
            apple_install: None,
            toolchain_offer_made: false,
            panel_active: false,
            device_trackers: None,
            _project_detector: Task::ready(()),
            _toolchain_detector: Self::spawn_toolchain_detection(cx),
            _apple_toolchain_detector: Self::spawn_apple_toolchain_detection(cx),
            _subscriptions: vec![worktree_subscription],
        };
        panel._project_detector = panel.spawn_project_detection(cx);
        panel
    }

    /// Scan every visible worktree for mobile projects. Re-run whenever the
    /// workspace's folders change; the active project is kept when it's still
    /// present, otherwise the first detected project becomes active.
    fn spawn_project_detection(&self, cx: &mut Context<Self>) -> Task<()> {
        let worktree_roots: Vec<PathBuf> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect();
        cx.spawn(async move |this, cx| {
            let detected = cx
                .background_spawn(async move {
                    worktree_roots
                        .iter()
                        .flat_map(|root| mobile_project::detect_in(root))
                        .collect::<Vec<_>>()
                })
                .await;

            this.update(cx, |panel, cx| {
                let previous_root = panel
                    .mobile_project
                    .as_ref()
                    .map(|project| project.root.clone());
                let active_index = previous_root
                    .and_then(|root| detected.iter().position(|project| project.root == root))
                    .unwrap_or(0);
                panel.mobile_projects = detected;
                panel.project_scanned = true;
                panel.select_mobile_project(active_index, cx);
                panel.maybe_offer_toolchain_install(cx);
            })
            .ok();
        })
    }

    /// Make `mobile_projects[index]` the project every build, run and script
    /// action targets. Keeps the scheme and variant when re-selecting the same
    /// project (a re-scan), and resets them to the new project's defaults
    /// otherwise.
    fn select_mobile_project(&mut self, index: usize, cx: &mut Context<Self>) {
        let selected = self.mobile_projects.get(index).cloned();
        let same_project = selected.as_ref().map(|project| &project.root)
            == self.mobile_project.as_ref().map(|project| &project.root);
        if !same_project {
            self.selected_scheme = selected
                .as_ref()
                .and_then(|project| project.ios_schemes.first().cloned())
                .map(SharedString::from);
            self.selected_variant = selected
                .as_ref()
                .and_then(|project| project.android_variants.first().cloned())
                .map(SharedString::from);
        }
        self.mobile_project = selected;
        self.update_device_tracking(cx);
        cx.notify();
    }

    fn update_device_tracking(&mut self, cx: &mut Context<Self>) {
        let wanted = self.panel_active || self.mobile_project.is_some();
        if wanted == self.device_trackers.is_some() {
            return;
        }
        if !wanted {
            self.device_trackers = None;
            return;
        }

        let device_tracker = cx.spawn(async move |this, cx| {
            let stream = adb::track_devices(DEVICE_POLL_INTERVAL, cx.background_executor().clone());
            pin_mut!(stream);
            while let Some(result) = stream.next().await {
                let Ok(_) = this.update(cx, |panel, cx| {
                    panel.apply_device_poll(result);
                    cx.notify();
                }) else {
                    break;
                };
            }
        });

        let apple_device_tracker = if cfg!(target_os = "macos") {
            cx.spawn(async move |this, cx| {
                let stream = apple::track_devices(
                    APPLE_DEVICE_POLL_INTERVAL,
                    cx.background_executor().clone(),
                );
                pin_mut!(stream);
                while let Some(result) = stream.next().await {
                    let Ok(_) = this.update(cx, |panel, cx| {
                        panel.apply_apple_device_poll(result);
                        cx.notify();
                    }) else {
                        break;
                    };
                }
            })
        } else {
            Task::ready(())
        };

        let avd_tracker = cx.spawn(async move |this, cx| {
            loop {
                let env = this
                    .read_with(cx, |panel, _| {
                        toolchain::build_env(panel.toolchain_status.as_ref())
                    })
                    .unwrap_or_default();
                let avds = cx
                    .background_spawn(async move { emulator::list_avds(&env).await })
                    .await;
                let Ok(_) = this.update(cx, |panel, cx| {
                    if let Ok(avds) = avds {
                        panel.avds = avds.into_iter().map(SharedString::from).collect();
                        cx.notify();
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(AVD_POLL_INTERVAL).await;
            }
        });

        self.device_trackers = Some([device_tracker, apple_device_tracker, avd_tracker]);
    }
}

impl Focusable for MobileDevPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for MobileDevPanel {}

impl Panel for MobileDevPanel {
    fn persistent_name() -> &'static str {
        "MobileDevPanel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    // Device logs and build output are wide, so the panel only lives in the
    // bottom dock. A `dock` setting from before is ignored rather than
    // honored, since a side dock would cramp it.
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |settings, _| {
            settings.mobile_dev_panel.get_or_insert_default().dock = Some(position.into())
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        self.width
            .unwrap_or_else(|| MobileDevPanelSettings::get_global(cx).default_width)
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        MobileDevPanelSettings::get_global(cx)
            .button
            .then_some(IconName::ToolHammer)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Mobile development")
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(ToggleFocus)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.panel_active = active;
        self.update_device_tracking(cx);
    }

    fn activation_priority(&self) -> u32 {
        // Must be unique across all registered panels (dock.rs asserts this on
        // startup). 6 collides with GitActivityPanel; 8 is the next free slot
        // after the debugger panel (7).
        8
    }
}

/// Program and arguments for running `compound` in the user's shell.
///
/// On Unix this is deliberately a login *and* interactive shell. The
/// toolchains this panel drives (node, adb, rbenv, the JDK) are usually only
/// on `PATH` once the user's profile has been sourced, so `-lic` is
/// load-bearing rather than incidental.
///
/// Windows has no counterpart. There is no `$SHELL`, `/bin/zsh` does not
/// exist, and `-lic` are POSIX flags, so every terminal this panel opened on
/// Windows failed to spawn. Windows resolves `PATH` from machine and user
/// scope instead of a sourced profile, so there is nothing for a login shell
/// to do there; the host shell's own command flags are enough. Those flags
/// come from `ShellKind` so this stays consistent with the terminal panel
/// rather than hard-coding `cmd.exe` quoting here.
fn shell_invocation(compound: String) -> (String, Vec<String>) {
    if cfg!(target_os = "windows") {
        let program = util::shell::get_windows_system_shell();
        let args = util::shell::ShellKind::new(&program, true).args_for_shell(true, compound);
        (program, args)
    } else {
        // `/bin/sh` rather than `/bin/zsh` as the fallback: it is the one
        // shell guaranteed to exist on both macOS and Linux, and it is only
        // reached when `$SHELL` is unset.
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        (shell, vec!["-lic".to_string(), compound])
    }
}

#[cfg(test)]
mod shell_invocation_tests;
