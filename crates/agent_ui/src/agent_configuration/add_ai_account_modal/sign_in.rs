use ai_accounts::{AgentDescriptor, AiAccount, LaunchProfile, LoginFlow, api_key_keychain_url};
use collections::HashMap;
use gpui::{DismissEvent, WeakEntity, prelude::*};
use notifications::status_toast::StatusToast;
use project::AgentId;
use task::{RevealStrategy, RevealTarget, SpawnInTerminal, TaskId};
use terminal_view::terminal_panel::TerminalPanel;
use ui::prelude::*;
use workspace::Workspace;

use super::AddAiAccountModal;
use crate::NewExternalAgentThread;
use crate::agent_panel::AgentPanel;
use crate::ai_account_chip::bind_account_to_workspace;

impl AddAiAccountModal {
    /// Stores an API-key account's key in the system keychain, binds the account
    /// to this workspace, and confirms via toast. The bound account's key is
    /// injected into the agent subprocess at spawn (see `api_key_for_gemini_cli`
    /// in `agent_servers`), so no shell config is needed, but a running agent
    /// is restarted to pick it up.
    pub(super) fn connect_api_key_account(
        &self,
        descriptor: &AgentDescriptor,
        account: ai_accounts::AiAccount,
        key: String,
        cx: &mut Context<Self>,
    ) {
        let credentials_provider = zed_credentials_provider::global(cx);
        let keychain_url = api_key_keychain_url(&account.agent_id, &account.id);
        let workspace = self.workspace.clone();
        let agent_id = account.agent_id.clone();
        let account_id = account.id.clone();
        let display_name = account.display_name;
        let agent_display_name = descriptor.display_name.clone();

        cx.spawn(async move |this, cx| {
            // Username must be non-empty: the macOS keychain read
            // (gpui_macos `read_credentials`) requires a `kSecAttrAccount`
            // attribute and errors with "account was missing from keychain
            // item" otherwise, so an empty username makes the key unreadable at
            // spawn. "Bearer" matches the convention used for every other API
            // key in the codebase (e.g. `language_model::ApiKey`).
            if let Err(error) = credentials_provider
                .write_credentials(&keychain_url, "Bearer", key.as_bytes(), &*cx)
                .await
            {
                this.update(cx, |this, cx| {
                    this.last_error = Some(SharedString::from(format!(
                        "Couldn't save the API key to the keychain: {error}"
                    )));
                    cx.notify();
                })
                .ok();
                return;
            }

            this.update(cx, |_this, cx| {
                bind_account_and_restart_agent(&workspace, agent_id, account_id, cx);
                if let Some(workspace) = workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.toggle_status_toast(
                            StatusToast::new(
                                SharedString::from(format!(
                                    "{agent_display_name} account \"{display_name}\" added and bound to this workspace. Open a {agent_display_name} thread to start."
                                )),
                                cx,
                                |this, _cx| this,
                            ),
                            cx,
                        );
                    });
                }
                cx.emit(DismissEvent);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn trigger_login_flow(
        &self,
        descriptor: &AgentDescriptor,
        account: &AiAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &descriptor.profile.login_flow {
            LoginFlow::AgentAuth => {
                // Open a new ACP thread for this agent. The ACP spawn pipeline
                // will inject the just-set workspace binding's profile env var,
                // so the spawned subprocess is already pointed at the new
                // account, and the agent's own ACP sign-in runs against it.
                window.dispatch_action(
                    Box::new(NewExternalAgentThread {
                        agent: AgentId::new(descriptor.agent_id.to_string()),
                    }),
                    cx,
                );
            }
            LoginFlow::EmbeddedTerminal { argv } => {
                // Terminal logins (Codex's browser OAuth, settings-defined
                // commands) have to run in a real terminal, not in an ACP
                // context. Spawn a dock terminal
                // with the account's config-dir env injected and the agent's
                // login argv ready to go.
                let Some(workspace) = self.workspace.upgrade() else {
                    return;
                };
                let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
                    return;
                };
                // Sign in under the same environment the agent is launched
                // with, or an inherited key could make the login land on a
                // different account than the one being added.
                let launch_profile = LaunchProfile::new(&descriptor.profile, Some(account));
                let mut env = launch_profile.terminal_env(|key| std::env::var_os(key).is_some());
                let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
                let argv = unset_in_login_terminal(&launch_profile.removed_env, argv, &mut env);
                let task = SpawnInTerminal {
                    id: TaskId(format!("ai-account-login-{}", descriptor.agent_id)),
                    label: format!("Sign in to {}", descriptor.display_name),
                    full_label: format!("Sign in to {}", descriptor.display_name),
                    command: argv.first().cloned(),
                    args: argv.iter().skip(1).cloned().collect(),
                    env,
                    use_new_terminal: true,
                    reveal: RevealStrategy::Always,
                    reveal_target: RevealTarget::Dock,
                    ..Default::default()
                };
                terminal_panel
                    .update(cx, |panel, cx| {
                        panel.add_terminal_task(task, RevealStrategy::Always, window, cx)
                    })
                    .detach();
            }
        }
    }
}

/// A terminal task's variables are layered over the shell's environment, so a
/// removed variable can't be dropped by leaving it out. On Unix the login runs
/// under `env -u`. Windows has no equivalent, so the variable is set to an
/// empty value instead, the closest a task can get to removing it.
pub(super) fn unset_in_login_terminal(
    removed_env: &[String],
    argv: Vec<String>,
    env: &mut HashMap<String, String>,
) -> Vec<String> {
    if removed_env.is_empty() {
        return argv;
    }
    if cfg!(windows) {
        for key in removed_env {
            env.insert(key.clone(), String::new());
        }
        return argv;
    }
    let mut wrapped = vec!["env".to_string()];
    for key in removed_env {
        env.remove(key);
        wrapped.push("-u".to_string());
        wrapped.push(key.clone());
    }
    wrapped.extend(argv);
    wrapped
}

/// Binds the account to the workspace and restarts the agent's connection.
/// Account config and keys are only read when the agent process spawns, so an
/// agent already running would otherwise keep using the previous account.
pub(super) fn bind_account_and_restart_agent(
    workspace: &WeakEntity<Workspace>,
    agent_id: String,
    account_id: String,
    cx: &mut App,
) {
    let panel = workspace
        .upgrade()
        .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
    match panel {
        Some(panel) => panel.update(cx, |panel, cx| {
            panel.switch_ai_account(agent_id, account_id, cx);
        }),
        None => bind_account_to_workspace(workspace, &agent_id, Some(account_id), cx),
    }
}
