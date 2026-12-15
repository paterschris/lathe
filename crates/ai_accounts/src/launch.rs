use anyhow::Result;
use collections::HashMap;
use gpui::{App, EntityId, Global, SharedString};
use settings::{RegisterSetting, Settings, SettingsContent};

use crate::*;

#[derive(Clone, Debug, Default, RegisterSetting)]
pub struct AiAccountsSettings {
    /// Binding map from the user settings file: agent ID → account ID. Only
    /// user settings are read, so a project's `.zed/settings.json` can't hold
    /// a binding; per-workspace bindings live in `WorkspaceAccountBindings`.
    pub bindings: HashMap<String, String>,
    /// Profile contracts from the `ai_account_profiles` setting, keyed by agent
    /// ID. Entries for built-in agents are ignored: their contract includes
    /// setup steps a settings entry can't express.
    pub profile_overrides: HashMap<String, ProfileOverride>,
}

impl Settings for AiAccountsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let profile_overrides = content
            .ai_account_profiles
            .iter()
            .flatten()
            .filter(|(agent_id, _)| builtin_descriptor(agent_id).is_none())
            .filter_map(|(agent_id, profile)| {
                Some((
                    agent_id.clone(),
                    ProfileOverride::from_content(agent_id, profile)?,
                ))
            })
            .collect();
        Self {
            bindings: content
                .ai_accounts
                .as_ref()
                .map(|map| map.0.clone())
                .unwrap_or_default(),
            profile_overrides,
        }
    }
}

impl AiAccountsSettings {
    /// The profile contract for `agent_id`: built in, then from settings. An
    /// agent with neither cannot hold isolated accounts. Settings-defined
    /// agents are named by their ID here; [`build_catalog`] substitutes the
    /// installed agent's display name.
    pub fn descriptor_for(&self, agent_id: &str) -> Option<AgentDescriptor> {
        if let Some(descriptor) = builtin_descriptor(agent_id) {
            return Some(descriptor);
        }
        let profile_override = self.profile_overrides.get(agent_id)?;
        Some(AgentDescriptor {
            agent_id: agent_id.to_string().into(),
            display_name: agent_id.to_string().into(),
            signup_url: profile_override.signup_url.clone(),
            brand_accent: None,
            profile: profile_override.profile.clone(),
        })
    }
}

/// Names of the authentication methods each agent advertised over ACP when it
/// last connected in this session. Agents without a profile contract are
/// classified by whether they authenticate themselves this way.
#[derive(Default)]
pub struct AdvertisedAuthMethods(HashMap<String, Vec<SharedString>>);

impl Global for AdvertisedAuthMethods {}

impl AdvertisedAuthMethods {
    pub fn record(agent_id: &str, method_names: Vec<SharedString>, cx: &mut App) {
        cx.default_global::<Self>()
            .0
            .insert(agent_id.to_string(), method_names);
    }

    pub fn for_agent(&self, agent_id: &str) -> Option<&[SharedString]> {
        self.0.get(agent_id).map(Vec::as_slice)
    }
}

/// How far Lathe's account management reaches for one agent.
#[derive(Clone, Debug, PartialEq)]
pub enum AccountSupport {
    /// Multiple Lathe accounts, each its own profile dir, selectable per workspace.
    IsolatedProfile(AgentDescriptor),
    /// The agent signs in through its own ACP authentication methods. Lathe
    /// can't keep separate accounts for it.
    AgentManaged { auth_methods: Vec<SharedString> },
    /// No profile-isolation contract, and no ACP authentication seen yet.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledAgent {
    pub agent_id: SharedString,
    pub display_name: SharedString,
}

/// One agent's section in the account UI.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogEntry {
    pub agent_id: SharedString,
    pub display_name: SharedString,
    pub installed: bool,
    pub support: AccountSupport,
}

impl CatalogEntry {
    pub fn descriptor(&self) -> Option<&AgentDescriptor> {
        match &self.support {
            AccountSupport::IsolatedProfile(descriptor) => Some(descriptor),
            AccountSupport::AgentManaged { .. } | AccountSupport::Unsupported => None,
        }
    }
}

/// Lists every agent the account UI should show: the built-in agents, every
/// installed external agent, and any agent that still has accounts in the
/// registry after being uninstalled, so its bindings and data stay visible
/// rather than silently orphaned.
pub fn build_catalog(
    installed: &[InstalledAgent],
    settings: &AiAccountsSettings,
    advertised_auth: Option<&AdvertisedAuthMethods>,
    index: &AiAccountsIndex,
) -> Vec<CatalogEntry> {
    let classify = |agent_id: &str, display_name: SharedString| {
        let support = match settings.descriptor_for(agent_id) {
            Some(mut descriptor) => {
                if builtin_descriptor(agent_id).is_none() {
                    descriptor.display_name = display_name.clone();
                }
                AccountSupport::IsolatedProfile(descriptor)
            }
            None => match advertised_auth.and_then(|methods| methods.for_agent(agent_id)) {
                Some(methods) if !methods.is_empty() => AccountSupport::AgentManaged {
                    auth_methods: methods.to_vec(),
                },
                _ => AccountSupport::Unsupported,
            },
        };
        (display_name, support)
    };
    let installed_agent = |agent_id: &str| {
        installed
            .iter()
            .find(|agent| agent.agent_id.as_ref() == agent_id)
    };

    let mut entries: Vec<CatalogEntry> = BUILTIN_AGENT_IDS
        .iter()
        .filter_map(|agent_id| {
            let descriptor = builtin_descriptor(agent_id)?;
            Some(CatalogEntry {
                agent_id: descriptor.agent_id.clone(),
                display_name: descriptor.display_name.clone(),
                installed: installed_agent(agent_id).is_some(),
                support: AccountSupport::IsolatedProfile(descriptor),
            })
        })
        .collect();

    let mut external: Vec<CatalogEntry> = installed
        .iter()
        .filter(|agent| builtin_descriptor(&agent.agent_id).is_none())
        .map(|agent| {
            let (display_name, support) = classify(&agent.agent_id, agent.display_name.clone());
            CatalogEntry {
                agent_id: agent.agent_id.clone(),
                display_name,
                installed: true,
                support,
            }
        })
        .collect();
    external.sort_by_key(|entry| entry.display_name.to_lowercase());
    entries.extend(external);

    let mut orphaned: Vec<CatalogEntry> = Vec::new();
    for account in &index.accounts {
        let agent_id = account.agent_id.as_str();
        let known = entries
            .iter()
            .chain(orphaned.iter())
            .any(|entry| entry.agent_id.as_ref() == agent_id);
        if known {
            continue;
        }
        let (display_name, support) = classify(agent_id, agent_id.to_string().into());
        orphaned.push(CatalogEntry {
            agent_id: agent_id.to_string().into(),
            display_name,
            installed: false,
            support,
        });
    }
    orphaned.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    entries.extend(orphaned);
    entries
}

/// The environment changes Lathe makes to one agent child process for the
/// account bound to it. They apply only to that child: Lathe's own environment
/// is never touched, and nothing here reaches a process that is already
/// running, so a switch takes effect for new or reconnected threads only.
#[derive(Clone, Debug, Default)]
pub struct LaunchProfile {
    pub account: Option<AiAccount>,
    /// Always set, overriding any inherited or configured value.
    pub set_env: Vec<(String, String)>,
    /// Set only when nothing upstream of the spawn already provides a value.
    pub default_env: Vec<(String, String)>,
    /// Removed from both the configured and the inherited environment.
    pub removed_env: Vec<String>,
}

impl LaunchProfile {
    pub fn new(profile: &ProfileCapability, account: Option<&AiAccount>) -> Self {
        let mut set_env = Vec::new();
        let mut removed_env = Vec::new();
        if let Some(account) = account {
            set_env.push((
                profile.profile_env_var.to_string(),
                account.config_dir.display().to_string(),
            ));
            set_env.extend(
                profile
                    .bound_env
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.to_string())),
            );
            // Scrubbing only protects a bound account's login from an ambient
            // API key, so an agent running without an account keeps it.
            removed_env.extend(profile.scrub_env.iter().map(|key| key.to_string()));
        }
        Self {
            account: account.cloned(),
            set_env,
            default_env: profile
                .default_env
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            removed_env,
        }
    }

    /// The variables to pass to a login terminal so it signs in under the
    /// same environment the agent is later launched with. A terminal's
    /// variables override the shell's rather than filling gaps, so defaults
    /// the user already has in `is_inherited` are left out. `removed_env` is
    /// not reflected here and has to be unset by the caller.
    pub fn terminal_env(&self, is_inherited: impl Fn(&str) -> bool) -> HashMap<String, String> {
        let mut env = HashMap::default();
        self.apply(&mut env);
        env.retain(|key, _| {
            self.set_env.iter().any(|(set_key, _)| set_key == key) || !is_inherited(key)
        });
        env
    }

    pub fn apply(&self, env: &mut HashMap<String, String>) {
        for (key, value) in &self.set_env {
            env.insert(key.clone(), value.clone());
        }
        for key in &self.removed_env {
            env.remove(key);
        }
        for (key, value) in &self.default_env {
            env.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

/// Resolves which account an agent launch uses and the environment that
/// selects it. `Ok(None)` when the agent has no profile contract: such agents
/// are launched exactly as configured, with no guessed isolation.
pub fn resolve_launch_profile(
    agent_id: &str,
    workspace_binding: Option<&str>,
    settings: &AiAccountsSettings,
    index: &AiAccountsIndex,
) -> Result<Option<(AgentDescriptor, LaunchProfile)>, UnresolvedAccountBinding> {
    let Some(descriptor) = settings.descriptor_for(agent_id) else {
        return Ok(None);
    };
    let account = settings.resolve_account(agent_id, workspace_binding, index)?;
    let launch_profile = LaunchProfile::new(&descriptor.profile, account);
    Ok(Some((descriptor, launch_profile)))
}

/// Spawn-time upkeep for the account a launch resolved to. Failures are logged
/// rather than returned because they shouldn't block the agent starting.
pub fn prepare_account_for_launch(account: &AiAccount) {
    // Touch last_used_at so the account floats to the top of the Manage
    // modal's per-agent list.
    if let Err(error) = mark_account_used(&account.id) {
        log::warn!(
            "ai_accounts: failed to update last_used_at for {}: {error:#}",
            account.id
        );
    }
}

/// Account bindings made from inside a workspace, keyed by that workspace's
/// project. The `ai_accounts` setting lives in the user settings file that
/// every window and every running Lathe instance shares, so a switch recorded
/// there would move all of them at once.
#[derive(Default)]
pub struct WorkspaceAccountBindings(HashMap<EntityId, HashMap<String, String>>);

impl Global for WorkspaceAccountBindings {}

impl WorkspaceAccountBindings {
    pub fn binding(&self, project: EntityId, agent_id: &str) -> Option<&str> {
        self.0.get(&project)?.get(agent_id).map(String::as_str)
    }

    pub fn binding_for(project: EntityId, agent_id: &str, cx: &App) -> Option<String> {
        cx.try_global::<Self>()?
            .binding(project, agent_id)
            .map(str::to_owned)
    }

    pub fn set_all(project: EntityId, bindings: HashMap<String, String>, cx: &mut App) {
        cx.default_global::<Self>().0.insert(project, bindings);
    }

    /// Drops every open workspace's binding to `account_id`.
    pub fn remove_account(account_id: &str, cx: &mut App) {
        if let Some(this) = cx.has_global::<Self>().then(|| cx.global_mut::<Self>()) {
            for bindings in this.0.values_mut() {
                remove_bindings_to(bindings, account_id);
            }
        }
    }

    /// Binds (`Some`) or unbinds (`None`) `agent_id` for `project`, returning
    /// the project's full binding map so the caller can persist it.
    pub fn set(
        project: EntityId,
        agent_id: &str,
        account_id: Option<String>,
        cx: &mut App,
    ) -> HashMap<String, String> {
        let bindings = cx.default_global::<Self>().0.entry(project).or_default();
        match account_id {
            Some(account_id) => {
                bindings.insert(agent_id.to_string(), account_id);
            }
            None => {
                bindings.remove(agent_id);
            }
        }
        bindings.clone()
    }
}

/// Drops the entries of an agent → account binding map that point at
/// `account_id`. Returns whether anything was removed.
pub fn remove_bindings_to(bindings: &mut HashMap<String, String>, account_id: &str) -> bool {
    let before = bindings.len();
    bindings.retain(|_, bound_id| bound_id != account_id);
    bindings.len() != before
}

/// An agent is bound to an account the registry no longer has. This is an
/// error rather than a reason to fall back to the default account, because
/// running the agent as some other account would use credentials the user
/// didn't choose for this workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedAccountBinding {
    pub agent_id: String,
    pub account_id: String,
}

impl std::fmt::Display for UnresolvedAccountBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} is bound to an AI account that no longer exists ({}). \
             Pick another account from the account chip in the agent panel.",
            self.agent_id, self.account_id
        )
    }
}

impl std::error::Error for UnresolvedAccountBinding {}

impl AiAccountsSettings {
    /// Resolves the active account for an agent in the current workspace.
    /// Order:
    /// 1. `workspace_binding`, from `WorkspaceAccountBindings`.
    /// 2. Binding from the `ai_accounts` setting.
    /// 3. Index-level default resolution (`AiAccountsIndex::default_for_agent`).
    /// 4. None.
    ///
    /// The first binding present decides: if it points at an account that no
    /// longer exists, resolution fails instead of moving on to a lower-priority
    /// binding or the default.
    pub fn resolve_account<'a>(
        &self,
        agent_id: &str,
        workspace_binding: Option<&str>,
        index: &'a AiAccountsIndex,
    ) -> Result<Option<&'a AiAccount>, UnresolvedAccountBinding> {
        let bound_id =
            workspace_binding.or_else(|| self.bindings.get(agent_id).map(String::as_str));
        match bound_id {
            Some(bound_id) => {
                index
                    .find(bound_id)
                    .map(Some)
                    .ok_or_else(|| UnresolvedAccountBinding {
                        agent_id: agent_id.to_string(),
                        account_id: bound_id.to_string(),
                    })
            }
            None => Ok(index.default_for_agent(agent_id)),
        }
    }
}

#[cfg(test)]
mod tests;
