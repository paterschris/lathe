use std::time::Duration;

use ai_accounts::{
    AccountState, AiAccountsSettings, VerifyStrategy, api_key_keychain_url, delete_account,
    import_from_claude_profiles, is_managed_config_dir, save_index, verify_account,
};
use fs::RemoveOptions;
use futures::channel::oneshot;
use gpui::{AsyncApp, DismissEvent, prelude::*};
use settings::{Settings as _, update_settings_file_with_completion};
use ui::prelude::*;

use super::super::set_ai_account_key_modal::SetAiAccountKeyModal;
use crate::agent_panel::AgentPanel;
use crate::ai_account_chip::{unbind_account, unbind_account_from_workspaces};

use super::ManageAiAccountsModal;

impl ManageAiAccountsModal {
    pub(super) fn delete(
        &mut self,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Snapshot the account up-front so the prompt stays informative even
        // if the index changes between the click and the prompt resolving.
        let Some(account) = self.index.find(&account_id).cloned() else {
            return;
        };
        let display_name = account.display_name.clone();
        let config_dir = account.config_dir.clone();
        let managed = is_managed_config_dir(&config_dir);

        // For API-key accounts, capture the keychain location now (while the
        // account still exists in the index) so we can clean up the stored key
        // after the registry entry is removed.
        let keychain_url = AiAccountsSettings::get_global(cx)
            .descriptor_for(&account.agent_id)
            .filter(|descriptor| descriptor.profile.api_key.is_some())
            .map(|_| api_key_keychain_url(&account.agent_id, &account.id));
        let credentials_provider = zed_credentials_provider::global(cx);
        let fs = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).app_state().fs.clone());
        // Checked while the account still exists and resolves. A running
        // agent keeps the credentials it started with, so it has to be
        // restarted to stop using the deleted account.
        let panel_using_account = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
            .filter(|panel| {
                panel
                    .read(cx)
                    .is_account_in_use(&account.agent_id, &account.id, cx)
            })
            .map(|panel| panel.downgrade());
        let agent_id = account.agent_id;

        // An account Lathe created owns its config dir, so removing it is the
        // expected outcome. An imported account only *references* a directory
        // the user maintains elsewhere. A `~/.claude-profiles` profile holds
        // their real conversation history and credentials, and the shell
        // helper keeps using it, so touching those files is opt-in and never
        // the default button.
        let prompt = if managed {
            window.prompt(
                gpui::PromptLevel::Critical,
                &format!("Delete AI account \"{display_name}\"?"),
                Some(&format!(
                    "Removes the account and moves {} to the Trash.",
                    config_dir.display()
                )),
                &["Delete", "Cancel"],
                cx,
            )
        } else {
            window.prompt(
                gpui::PromptLevel::Critical,
                &format!("Remove AI account \"{display_name}\"?"),
                Some(&format!(
                    "{} was not created by Lathe and may still be in use outside it. \
                     Removing the account leaves that directory untouched.",
                    config_dir.display()
                )),
                &["Remove Account", "Remove and Trash Files", "Cancel"],
                cx,
            )
        };
        cx.spawn(async move |this, cx| {
            let Ok(answer) = prompt.await else {
                return;
            };
            let trash_files = match (managed, answer) {
                (true, 0) => true,
                (false, 0) => false,
                (false, 1) => true,
                _ => return,
            };

            // Both the registry write and the directory move are blocking
            // filesystem work. Running them on the foreground thread stalled
            // the window long enough to trip the hang detector on config dirs
            // with a lot of history in them.
            let deleted = cx
                .background_spawn({
                    let account_id = account_id.clone();
                    async move { delete_account(&account_id) }
                })
                .await;
            let success = match deleted {
                Ok(_) => true,
                Err(error) => {
                    log::error!("ai_accounts: delete failed: {error:#}");
                    false
                }
            };

            let files_trashed = if success && trash_files {
                match fs.clone() {
                    Some(fs) => {
                        let options = RemoveOptions {
                            recursive: true,
                            ignore_if_not_exists: true,
                        };
                        match fs.trash(&config_dir, options).await {
                            Ok(_) => true,
                            Err(error) => {
                                log::error!(
                                    "ai_accounts: failed to move {} to the trash: {error:#}",
                                    config_dir.display()
                                );
                                false
                            }
                        }
                    }
                    None => false,
                }
            } else {
                false
            };

            // Best-effort keychain cleanup: a leftover key is harmless but
            // untidy, so don't fail the delete on it.
            if success {
                if let Some(url) = keychain_url {
                    if let Err(error) = credentials_provider.delete_credentials(&url, &*cx).await {
                        log::warn!("ai_accounts: failed to delete keychain key: {error:#}");
                    }
                }
            }

            // Done outside the modal's own update so it still happens if the
            // modal was closed while the delete ran. A binding left pointing at
            // the deleted account makes `resolve_account` fail, so the agent
            // wouldn't start until the user picks another account.
            let unbound = success.then(|| {
                cx.update(|cx| {
                    let settings_written = fs.map(|fs| {
                        let account_id = account_id.clone();
                        update_settings_file_with_completion(fs, cx, move |settings, _| {
                            unbind_account(settings, &account_id);
                        })
                    });
                    let workspaces_unbound = unbind_account_from_workspaces(&account_id, cx);
                    (settings_written, workspaces_unbound)
                })
            });

            this.update(cx, |this, cx| {
                this.refresh(cx);
                let message = match (success, trash_files, files_trashed) {
                    (false, _, _) => format!("Couldn't remove \"{display_name}\", see logs"),
                    (true, true, false) => {
                        format!("Removed \"{display_name}\", but its files couldn't be trashed")
                    }
                    (true, true, true) => format!("Deleted account \"{display_name}\""),
                    (true, false, _) => {
                        format!("Removed \"{display_name}\". Its files were left on disk")
                    }
                };
                this.toast(message, cx);
            })
            .ok();
            let Some((settings_written, workspaces_unbound)) = unbound else {
                return;
            };
            if let Err(error) = workspaces_unbound.await {
                log::error!(
                    "ai_accounts: failed to clear workspace bindings to a deleted account: {error:#}"
                );
            }
            let Some(panel) = panel_using_account else {
                return;
            };
            if let Some(settings_written) = settings_written {
                wait_for_setting_unbound(settings_written, &account_id, cx).await;
            }
            panel
                .update(cx, |panel, cx| {
                    panel.restart_ai_agent_connection(&agent_id, cx);
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn verify(&mut self, account_id: String, cx: &mut Context<Self>) {
        let Some(account) = self.index.find(&account_id).cloned() else {
            return;
        };
        let Some(descriptor) = AiAccountsSettings::get_global(cx).descriptor_for(&account.agent_id)
        else {
            return;
        };
        if descriptor.profile.verify == VerifyStrategy::OnConnect {
            self.toast(
                format!(
                    "{} checks its sign-in when a thread connects. Open a thread to verify \"{}\".",
                    descriptor.display_name, account.display_name
                ),
                cx,
            );
            return;
        }
        // Optimistic UI: flip the row to Pending immediately so the user
        // sees something happen. The async verify resolves it to
        // Authenticated or Failed.
        if let Err(error) = self.index.set_state(&account_id, AccountState::Pending) {
            log::error!("ai_accounts: set Pending state failed: {error:#}");
            return;
        }
        let _ = save_index(&self.index);
        cx.notify();

        let display_name = account.display_name.clone();

        // API-key agents have no CLI status command; "verified" means a key is
        // present in the keychain for this account.
        if descriptor.profile.verify == VerifyStrategy::StoredApiKey {
            let previous_state = account.state;
            let agent_display_name = descriptor.display_name;
            let credentials_provider = zed_credentials_provider::global(cx);
            let keychain_url = api_key_keychain_url(&account.agent_id, &account.id);
            cx.spawn(async move |this, cx| {
                let present = credentials_provider
                    .read_credentials(&keychain_url, &*cx)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|(_, key)| !key.is_empty());
                this.update(cx, |this, cx| {
                    let (state, message) = if present {
                        (
                            AccountState::Authenticated,
                            format!("API key present for \"{display_name}\""),
                        )
                    } else {
                        // Without a key the account signs in through the agent,
                        // which only reports on that when a thread connects, so
                        // leave the state as it was.
                        (
                            previous_state,
                            format!(
                                "\"{display_name}\" has no API key. {agent_display_name} checks \
                                 its own sign-in when a thread connects."
                            ),
                        )
                    };
                    if let Err(error) = this.index.set_state(&account_id, state) {
                        log::error!("ai_accounts: set state failed: {error:#}");
                    }
                    let _ = save_index(&this.index);
                    this.refresh(cx);
                    this.toast(message, cx);
                })
                .ok();
            })
            .detach();
            return;
        }

        cx.spawn(async move |this, cx| {
            let result = verify_account(&account, &descriptor).await;
            this.update(cx, |this, cx| {
                let (state, message) = match result {
                    Ok(true) => (
                        AccountState::Authenticated,
                        format!("Connection verified for \"{display_name}\""),
                    ),
                    Ok(false) => (
                        AccountState::Failed,
                        format!(
                            "Verification failed for \"{display_name}\" — try signing in again"
                        ),
                    ),
                    Err(error) => {
                        log::error!("ai_accounts: verify spawn failed: {error:#}");
                        (
                            AccountState::Failed,
                            format!("Couldn't run verify command for \"{display_name}\""),
                        )
                    }
                };
                if let Err(error) = this.index.set_state(&account_id, state) {
                    log::error!("ai_accounts: set state failed: {error:#}");
                }
                let _ = save_index(&this.index);
                this.refresh(cx);
                this.toast(message, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn set_api_key(
        &mut self,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.index.find(&account_id).cloned() else {
            return;
        };
        let Some(descriptor) = AiAccountsSettings::get_global(cx).descriptor_for(&account.agent_id)
        else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.emit(DismissEvent);
        // Opening the next modal replaces this one, which updates this modal
        // while it is still handling the click, so wait for the click to finish.
        window.defer(cx, move |window, cx| {
            let Some(workspace_entity) = workspace.upgrade() else {
                return;
            };
            workspace_entity.update(cx, |workspace_ref, cx| {
                workspace_ref.toggle_modal(window, cx, |window, cx| {
                    SetAiAccountKeyModal::new(account, descriptor, workspace, window, cx)
                });
            });
        });
    }

    pub(super) fn import_claude_profiles(&mut self, cx: &mut Context<Self>) {
        let toast_message = match import_from_claude_profiles() {
            Ok(report) => {
                if !report.failed.is_empty() {
                    log::warn!(
                        "ai_accounts: failed to import {} claude-account-switcher profile(s): {:?}",
                        report.failed.len(),
                        report.failed
                    );
                }
                let imported = report.imported.len();
                let skipped = report.skipped_existing.len();
                if imported == 0 && skipped == 0 {
                    "No claude-account-switcher profiles found to import.".to_string()
                } else if imported == 0 {
                    format!("All {skipped} profile(s) already imported.")
                } else if skipped == 0 {
                    format!("Imported {imported} profile(s) from claude-account-switcher.")
                } else {
                    format!("Imported {imported}, skipped {skipped} (already registered).")
                }
            }
            Err(error) => {
                log::error!("ai_accounts: claude-profiles import failed: {error:#}");
                "Import failed — see logs.".to_string()
            }
        };
        self.refresh(cx);
        self.toast(toast_message, cx);
    }

    pub(super) fn set_default(
        &mut self,
        agent_id: String,
        account_id: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self
            .index
            .set_default(&agent_id, Some(account_id))
            .and_then(|_| save_index(&self.index))
        {
            log::error!("ai_accounts: set default failed: {error:#}");
            // Reload to discard any in-memory mutation that didn't persist.
            self.refresh(cx);
            return;
        }
        cx.notify();
    }
}

/// Waits until the settings store no longer binds anything to `account_id`.
/// A completed settings file write only means the file is on disk: the store
/// picks it up later through its file watcher, and restarting an agent before
/// then would resolve the stale binding and fail to launch.
async fn wait_for_setting_unbound(
    settings_written: oneshot::Receiver<anyhow::Result<()>>,
    account_id: &str,
    cx: &mut AsyncApp,
) {
    match settings_written.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            log::error!("ai_accounts: failed to unbind a deleted account in settings: {error:#}");
            return;
        }
        Err(_canceled) => return,
    }
    for _ in 0..SETTINGS_RELOAD_ATTEMPTS {
        let still_bound = cx.update(|cx| {
            AiAccountsSettings::get_global(cx)
                .bindings
                .values()
                .any(|bound_id| bound_id == account_id)
        });
        if !still_bound {
            return;
        }
        cx.background_executor()
            .timer(SETTINGS_RELOAD_POLL_INTERVAL)
            .await;
    }
    log::warn!("ai_accounts: settings still bind deleted account {account_id}; restarting anyway");
}

const SETTINGS_RELOAD_ATTEMPTS: usize = 40;
const SETTINGS_RELOAD_POLL_INTERVAL: Duration = Duration::from_millis(50);
