use ai_accounts::{AiAccountsSettings, WorkspaceAccountBindings, api_key_keychain_url, load_index};
use anyhow::{Context as _, Result};
use gpui::{App, EntityId, Task};
use language_model::{ApiKey, EnvVar, GOOGLE_AI_API_URL};
use settings::SettingsStore;

use super::{CODEX_ID, GEMINI_ID};

/// The AI Studio key to start Gemini with, if any. A workspace-bound account
/// only ever uses the key it was added with: falling back to a shared key
/// would run it under credentials that belong to no account in particular.
/// Without an account, an ambient env var or a legacy global keychain entry
/// keeps setups that predate AI accounts working. `None` is the normal case
/// for accounts that sign in through the CLI's own methods.
pub(super) fn api_key_for_gemini_cli(
    project: EntityId,
    cx: &mut App,
) -> Task<Result<Option<String>>> {
    let workspace_binding = WorkspaceAccountBindings::binding_for(project, GEMINI_ID, cx);
    let account_url = match cx
        .try_global::<SettingsStore>()
        .map(|store| store.get::<AiAccountsSettings>(None).clone())
        .map(|settings| {
            settings
                .resolve_account(GEMINI_ID, workspace_binding.as_deref(), &load_index())
                .map(|account| {
                    account.map(|account| api_key_keychain_url(&account.agent_id, &account.id))
                })
        })
        .transpose()
    {
        Ok(account_url) => account_url.flatten(),
        Err(unresolved) => return Task::ready(Err(unresolved.into())),
    };

    let env_var = EnvVar::new("GEMINI_API_KEY".into()).or(EnvVar::new("GOOGLE_AI_API_KEY".into()));
    let credentials_provider = zed_credentials_provider::global(cx);
    let global_url = GOOGLE_AI_API_URL.to_string();

    cx.spawn(async move |cx| {
        if let Some(url) = account_url {
            let credentials = credentials_provider
                .read_credentials(&url, &*cx)
                .await
                .with_context(|| format!("reading the account's API key from {url}"))?;
            return credentials
                .map(|(_, key)| String::from_utf8(key).context("the account's API key isn't UTF-8"))
                .transpose();
        }
        if let Some(key) = env_var.value {
            return Ok(Some(key));
        }
        match ApiKey::load_from_system_keychain(&global_url, credentials_provider.as_ref(), cx)
            .await
        {
            Ok(api_key) => Ok(Some(api_key.key().to_string())),
            Err(error) => {
                log::debug!("gemini: no legacy global API key at {global_url}: {error}");
                Ok(None)
            }
        }
    })
}

/// Translate a stored approval level into the CLI flags to launch the agent with.
///
/// The valid levels differ per agent and are the ones offered by the approval
/// selector in the agent panel. An unknown agent or level yields no flags, so the
/// agent falls back to its own default behaviour.
pub(super) fn approval_args(agent_id: &str, level: &str) -> Vec<String> {
    match agent_id {
        CODEX_ID => match level {
            "read_only" => codex_config_args("on-request", "read-only"),
            "auto" => codex_config_args("on-failure", "workspace-write"),
            "full_access" => codex_config_args("never", "danger-full-access"),
            _ => Vec::new(),
        },
        GEMINI_ID => match level {
            "default" | "auto_edit" | "yolo" => {
                vec!["--approval-mode".to_string(), level.to_string()]
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Codex reads approval and sandbox policy from `config.toml`; `-c key=value`
/// overrides those at launch. Values are quoted so codex parses them as TOML strings.
fn codex_config_args(approval_policy: &str, sandbox_mode: &str) -> Vec<String> {
    vec![
        "-c".to_string(),
        format!("approval_policy=\"{approval_policy}\""),
        "-c".to_string(),
        format!("sandbox_mode=\"{sandbox_mode}\""),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_args_maps_levels_to_flags() {
        assert_eq!(
            approval_args(CODEX_ID, "full_access"),
            vec![
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "sandbox_mode=\"danger-full-access\"",
            ]
        );
        assert_eq!(
            approval_args(CODEX_ID, "read_only"),
            vec![
                "-c",
                "approval_policy=\"on-request\"",
                "-c",
                "sandbox_mode=\"read-only\"",
            ]
        );
        assert_eq!(
            approval_args(GEMINI_ID, "yolo"),
            vec!["--approval-mode", "yolo"]
        );

        // Unknown agent or level yields no flags (agent uses its own default).
        assert!(approval_args(CODEX_ID, "bogus").is_empty());
        assert!(approval_args("other-agent", "full_access").is_empty());
    }
}
