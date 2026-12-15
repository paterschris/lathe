use gpui::{Context, Window};
use task::{HideStrategy, RevealStrategy, Shell, SpawnInTerminal, TaskId};
use terminal_view::terminal_panel::TerminalPanel;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::notifications::NotificationId;
use workspace::{OpenOptions, OpenVisible, Toast};

use crate::run_login;

use super::{AwsProfileSelector, AwsToast};

impl AwsProfileSelector {
    pub(super) fn login(&mut self, cx: &mut Context<Self>) {
        let state = self.state(cx);
        let Some(profile) = state.profile else {
            return;
        };
        let config_file = state.config_file;
        // A profile that proxies another via `aws configure
        // export-credentials` can't hold a login session itself; the browser
        // login has to happen on the profile it chains to.
        let login_profile = self
            .profiles
            .iter()
            .find(|candidate| candidate.name.as_ref() == profile)
            .and_then(|candidate| candidate.chained_to.clone())
            .unwrap_or(profile);
        let sso = self
            .profiles
            .iter()
            .find(|candidate| candidate.name.as_ref() == login_profile)
            .is_some_and(|candidate| candidate.sso);
        let workspace = self.workspace.clone();
        self.login_in_flight = true;
        self._login_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(run_login(login_profile.clone(), sso, config_file))
                .await;
            let message = match &result {
                Ok(()) => format!("AWS login for '{login_profile}' succeeded"),
                Err(error) => format!("AWS login for '{login_profile}' failed: {error}"),
            };
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<AwsToast>(), message),
                        cx,
                    );
                })
                .ok();
            this.update(cx, |this, cx| {
                this.login_in_flight = false;
                this.refresh_now(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The AWS CLI's own `aws configure sso` wizard handles naming, browser
    /// auth, and account/role selection, so profile creation is delegated to
    /// it in a terminal tab instead of reimplementing the flow as a modal.
    pub(super) fn open_sso_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
            return;
        };
        let mut task = SpawnInTerminal {
            id: TaskId("aws-configure-sso".to_string()),
            full_label: "aws configure sso".to_string(),
            label: "aws configure sso".to_string(),
            command: Some("aws".to_string()),
            args: vec!["configure".to_string(), "sso".to_string()],
            command_label: "aws configure sso".to_string(),
            use_new_terminal: true,
            reveal: RevealStrategy::Always,
            hide: HideStrategy::Never,
            shell: Shell::System,
            show_summary: true,
            show_command: true,
            ..Default::default()
        };
        // In a project-config window the wizard should create the profile in
        // the project's config file, not the global one.
        if let Some(config) = self.project_config.as_ref() {
            task.env.insert(
                "AWS_CONFIG_FILE".to_string(),
                config.to_string_lossy().into_owned(),
            );
        }
        terminal_panel
            .update(cx, |terminal_panel, cx| {
                terminal_panel.spawn_task(&task, window, cx)
            })
            .detach_and_log_err(cx);
    }

    pub(super) fn open_aws_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let path = self
            .project_config
            .clone()
            .unwrap_or_else(crate::aws_config_path);
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).log_err();
            }
            std::fs::write(&path, "").log_err();
        }
        workspace.update(cx, |workspace, cx| {
            workspace
                .open_abs_path(
                    path,
                    OpenOptions {
                        visible: Some(OpenVisible::None),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
                .detach_and_log_err(cx);
        });
    }
}
