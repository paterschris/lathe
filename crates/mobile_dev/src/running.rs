//! Building and running the app, project scripts, Metro, and the terminals they run in.

use super::*;

impl MobileDevPanel {
    /// Route the primary "Build & run" affordance to the right command for the
    /// project kind, run in an interactive terminal tab.
    pub fn build_and_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            log::warn!("mobile_dev: cannot build without a detected mobile project");
            return;
        };
        let platform = self.selected_platform();
        let run_commands: Vec<ResolvedCommand> = match platform {
            MobilePlatform::Ios => {
                let udid = self
                    .selected_apple_device()
                    .map(|device| device.udid.clone());
                let scheme = match project.kind {
                    ProjectKind::BareReactNative => self.selected_scheme.as_deref(),
                    ProjectKind::Expo => None,
                };
                vec![commands::run_ios(&project, scheme, udid.as_deref())]
            }
            MobilePlatform::Android => {
                let device = self.selected_android_device();
                let serial = device.map(|device| device.serial.clone());
                let expo_name = device.map(|device| device.expo_device_name());
                self.android_run_commands(&project, serial.as_deref(), expo_name.as_deref())
            }
        };
        let steps = self.with_prereqs(&project, run_commands, platform == MobilePlatform::Ios);
        self.run_in_terminal(format!("Run {}", platform.label()), steps, window, cx);
    }

    /// Android run commands. For bare React Native with a known variant and
    /// applicationId, use gradle install + adb launch (robust against the RN
    /// CLI's flavored-APK bug); otherwise fall back to `react-native
    /// run-android` / `expo run:android`.
    fn android_run_commands(
        &self,
        project: &MobileProject,
        serial: Option<&str>,
        expo_device_name: Option<&str>,
    ) -> Vec<ResolvedCommand> {
        if project.kind == ProjectKind::BareReactNative {
            let variant = self.selected_variant.clone().or_else(|| {
                project
                    .android_variants
                    .first()
                    .cloned()
                    .map(SharedString::from)
            });
            if let Some(variant) = variant
                && let Some(application_id) = project.variant_application_id(&variant)
            {
                return commands::run_android_gradle(project, &variant, serial, &application_id);
            }
        }
        vec![commands::run_android(
            project,
            None,
            serial,
            expo_device_name,
        )]
    }

    /// Start an EAS cloud build in a terminal tab.
    pub fn start_build(
        &mut self,
        kind: BuildKind,
        platform: MobilePlatform,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.mobile_project.clone() else {
            log::warn!("mobile_dev: cannot start build without a detected mobile project");
            return;
        };
        let (program, args) = crate::build::build_command(kind, platform, None);
        let command = ResolvedCommand {
            label: kind.label(platform),
            program,
            args,
            cwd: project.root,
            wants_android_env: false,
        };
        self.run_in_terminal(kind.label(platform), vec![command], window, cx);
    }

    /// Prepend prerequisite installs (JS deps, and CocoaPods setup for an iOS
    /// run) to `run_commands` so a terminal never fails just because setup
    /// hasn't been done.
    fn with_prereqs(
        &self,
        project: &MobileProject,
        run_commands: Vec<ResolvedCommand>,
        needs_pods: bool,
    ) -> Vec<ResolvedCommand> {
        let mut steps = Vec::new();
        if !project.root.join("node_modules").is_dir() {
            steps.push(commands::install_deps(project));
        }
        if needs_pods && project.has_podfile && !project.root.join("ios/Pods").is_dir() {
            steps.extend(Self::ios_pod_commands(project));
        }
        steps.extend(run_commands);
        steps
    }

    /// Project-specific iOS pod setup: Bundler under the project's pinned Ruby
    /// (provisioned via rbenv) when it has a Gemfile, else a direct pod install
    /// (installing CocoaPods via Homebrew first when missing).
    fn ios_pod_commands(project: &MobileProject) -> Vec<ResolvedCommand> {
        let mut steps = Vec::new();
        if project.has_gemfile {
            if let Some(version) = project.ruby_version.as_deref() {
                if let Some(rbenv) = commands::install_rbenv(project) {
                    steps.push(rbenv);
                }
                if !commands::ruby_installed(version) {
                    steps.push(commands::install_ruby(project, version));
                }
            }
            steps.push(commands::bundle_install(project));
            steps.push(commands::pod_install(project));
        } else {
            if let Some(cocoapods) = commands::install_cocoapods(project) {
                steps.push(cocoapods);
            }
            steps.push(commands::pod_install(project));
        }
        steps
    }

    pub(super) fn run_named_script(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        if !project.scripts.iter().any(|script| script.name == name) {
            log::warn!("mobile_dev: project has no `{name}` script");
            return;
        }
        self.run_script(&project, name, window, cx);
    }

    pub(super) fn run_project_script(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        self.run_script(&project, name, window, cx);
    }

    /// Run a package.json script, appending the selected scheme (iOS-named
    /// scripts) or gradle variant (Android-named scripts) as positional
    /// `variant config` arguments when the project defines them.
    fn run_script(
        &mut self,
        project: &MobileProject,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let extra = self.script_extra_args(name);
        let command = commands::run_script(project, name, &extra);
        let title = command.label.clone();
        let steps = self.with_prereqs(project, vec![command], false);
        self.run_in_terminal(title, steps, window, cx);
    }

    /// The scheme/variant arguments to append to a script, based on its name:
    /// an `ios`-named script gets the selected iOS scheme, an `android`-named
    /// one gets the selected gradle variant, both split into `variant config`.
    fn script_extra_args(&self, script_name: &str) -> Vec<String> {
        let lower = script_name.to_lowercase();
        if lower.contains("ios") {
            if let Some(scheme) = self.selected_scheme.as_deref() {
                return mobile_project::split_variant_config(scheme);
            }
        } else if lower.contains("android")
            && let Some(variant) = self.selected_variant.as_deref()
        {
            return mobile_project::split_variant_config(variant);
        }
        Vec::new()
    }

    pub(super) fn pod_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        let mut steps = Vec::new();
        if !project.root.join("node_modules").is_dir() {
            steps.push(commands::install_deps(&project));
        }
        steps.extend(Self::ios_pod_commands(&project));
        self.run_in_terminal("Install pods", steps, window, cx);
    }

    pub(super) fn adb_reverse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        let serial = self
            .selected_android_device()
            .map(|device| device.serial.to_string());
        self.run_in_terminal(
            "adb reverse",
            vec![commands::adb_reverse(&project, serial.as_deref())],
            window,
            cx,
        );
    }

    /// Start the Metro dev server. When `localhost` (Expo only), serves the
    /// dev-server URL on localhost so an Android emulator can reach it.
    pub fn start_metro(&mut self, localhost: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        let mut commands = Vec::new();
        if !project.root.join("node_modules").is_dir() {
            commands.push(commands::install_deps(&project));
        }
        commands.push(commands::metro(&project, localhost));
        let title = if localhost {
            "Metro (localhost)"
        } else {
            "Metro"
        };
        self.run_in_terminal(title, commands, window, cx);
    }

    /// Run `commands` (chained with `&&`) in a new interactive terminal tab.
    /// The compound is executed by the user's login+interactive shell so it
    /// inherits their real PATH (nvm, rbenv, Homebrew); managed Android tools
    /// are exported inline when a step needs them.
    pub(super) fn run_in_terminal(
        &mut self,
        title: impl Into<SharedString>,
        commands: Vec<ResolvedCommand>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = commands.first() else {
            return;
        };
        let cwd = first.cwd.clone();
        let compound = build_compound_command(&commands, self.toolchain_status.as_ref());
        self.spawn_terminal(title, compound, cwd, window, cx);
    }

    /// Run a raw shell command string in a terminal tab. When `android_env`,
    /// the managed Android toolchain is exported first (so `sdkmanager` /
    /// `avdmanager` find Java and the SDK).
    pub(super) fn run_shell_in_terminal(
        &mut self,
        title: impl Into<SharedString>,
        shell_command: String,
        cwd: PathBuf,
        android_env: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compound = if android_env {
            let exports = android_export_prefix(self.toolchain_status.as_ref());
            if exports.is_empty() {
                shell_command
            } else {
                format!("{exports} && {shell_command}")
            }
        } else {
            shell_command
        };
        self.spawn_terminal(title, compound, cwd, window, cx);
    }

    /// Open a new interactive terminal tab running `compound` in the user's
    /// shell.
    fn spawn_terminal(
        &mut self,
        title: impl Into<SharedString>,
        compound: String,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = title.into();
        let (shell_program, shell_args) = shell_invocation(compound);
        let id = self.next_terminal_id;
        self.next_terminal_id += 1;

        let spawn = SpawnInTerminal {
            id: TaskId(format!("mobile-dev-{id}")),
            full_label: title.to_string(),
            label: title.to_string(),
            command: Some(shell_program),
            args: shell_args,
            command_label: title.to_string(),
            cwd: Some(cwd),
            env: Default::default(),
            use_new_terminal: true,
            allow_concurrent_runs: true,
            reveal: RevealStrategy::NoFocus,
            reveal_target: RevealTarget::Dock,
            hide: HideStrategy::Never,
            shell: Shell::System,
            show_summary: false,
            show_command: false,
            show_rerun: false,
            save: SaveStrategy::default(),
        };

        let project = self.project.clone();
        let workspace = self.workspace.clone();
        let terminal_task =
            project.update(cx, |project, cx| project.create_terminal_task(spawn, cx));
        cx.spawn_in(window, async move |this, cx| {
            let terminal = terminal_task.await?;
            let view = cx.new_window_entity(|window, cx| {
                TerminalView::new(terminal, workspace, None, project.downgrade(), window, cx)
            })?;
            this.update_in(cx, |this, _window, cx| {
                this.terminals.push(TerminalTab { id, title, view });
                this.active_terminal = this.terminals.len() - 1;
                cx.notify();
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn close_terminal(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(index) = self.terminals.iter().position(|tab| tab.id == id) {
            self.terminals.remove(index);
            if self.active_terminal >= self.terminals.len() {
                self.active_terminal = self.terminals.len().saturating_sub(1);
            }
            cx.notify();
        }
    }

    /// Closes every terminal tab whose title starts with `prefix` ("Metro"
    /// also matches "Metro (localhost)"). Dropping the terminal ends its
    /// process, the same as the tab's close button.
    pub(super) fn close_terminals_titled(&mut self, prefix: &str, cx: &mut Context<Self>) {
        let ids: Vec<usize> = self
            .terminals
            .iter()
            .filter(|tab| tab.title.starts_with(prefix))
            .map(|tab| tab.id)
            .collect();
        for id in ids {
            self.close_terminal(id, cx);
        }
    }
}
