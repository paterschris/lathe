use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use collections::HashMap;
use gpui::SharedString;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

mod conversations;
mod descriptors;
mod launch;

pub use conversations::*;
pub use descriptors::*;
pub use launch::*;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    #[default]
    Created,
    Pending,
    Authenticated,
    Failed,
    Expired,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiAccount {
    pub id: String,
    pub agent_id: String,
    pub display_name: String,
    pub config_dir: PathBuf,
    #[serde(default)]
    pub state: AccountState,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_used_at: Option<DateTime<Utc>>,
}

impl AiAccount {
    pub fn new(
        agent_id: impl Into<String>,
        display_name: impl Into<String>,
        config_dir: PathBuf,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            agent_id: agent_id.into(),
            display_name: display_name.into(),
            config_dir,
            state: AccountState::Created,
            created_at: Some(Utc::now()),
            last_used_at: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiAccountsIndex {
    #[serde(default)]
    pub accounts: Vec<AiAccount>,
    /// Explicit user-chosen default account per agent (`agent_id` → `account_id`).
    /// When absent, falls back to implicit single-account default.
    #[serde(default)]
    pub global_defaults: HashMap<String, String>,
}

impl AiAccountsIndex {
    pub fn find(&self, id: &str) -> Option<&AiAccount> {
        self.accounts.iter().find(|a| a.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut AiAccount> {
        self.accounts.iter_mut().find(|a| a.id == id)
    }

    pub fn for_agent(&self, agent_id: &str) -> impl Iterator<Item = &AiAccount> {
        self.accounts.iter().filter(move |a| a.agent_id == agent_id)
    }

    /// Resolves the default account for an agent. Order:
    /// 1. Explicit `global_defaults` entry, if it points at an existing account.
    /// 2. Implicit: if exactly one account exists for the agent, return it.
    /// 3. None.
    pub fn default_for_agent(&self, agent_id: &str) -> Option<&AiAccount> {
        if let Some(default_id) = self.global_defaults.get(agent_id) {
            if let Some(account) = self.find(default_id) {
                return Some(account);
            }
        }
        let mut iter = self.for_agent(agent_id);
        let first = iter.next()?;
        if iter.next().is_some() {
            return None;
        }
        Some(first)
    }

    pub fn upsert(&mut self, account: AiAccount) {
        if let Some(existing) = self.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account;
        } else {
            self.accounts.push(account);
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<AiAccount> {
        let position = self.accounts.iter().position(|a| a.id == id)?;
        let removed = self.accounts.remove(position);
        self.global_defaults
            .retain(|_, account_id| account_id != id);
        Some(removed)
    }

    pub fn set_state(&mut self, id: &str, state: AccountState) -> Result<()> {
        let account = self
            .find_mut(id)
            .ok_or_else(|| anyhow!("no account with id {id}"))?;
        account.state = state;
        Ok(())
    }

    pub fn touch(&mut self, id: &str) -> Result<()> {
        let account = self
            .find_mut(id)
            .ok_or_else(|| anyhow!("no account with id {id}"))?;
        account.last_used_at = Some(Utc::now());
        Ok(())
    }

    pub fn set_default(&mut self, agent_id: &str, account_id: Option<String>) -> Result<()> {
        match account_id {
            Some(id) => {
                let account = self
                    .find(&id)
                    .ok_or_else(|| anyhow!("no account with id {id}"))?;
                if account.agent_id != agent_id {
                    return Err(anyhow!(
                        "account {id} belongs to agent {} not {agent_id}",
                        account.agent_id
                    ));
                }
                self.global_defaults.insert(agent_id.to_string(), id);
            }
            None => {
                self.global_defaults.remove(agent_id);
            }
        }
        Ok(())
    }
}

fn accounts_path() -> PathBuf {
    paths::account_indexes_dir().join("ai_accounts.json")
}

/// The parsed index, keyed by the file's modification time. The agent panel's
/// account chip reads the index on every render (continuously while a reply
/// streams), so this turns a read and JSON parse into a `stat` while still
/// picking up edits made by hand or by other Lathe instances.
static INDEX_CACHE: Mutex<Option<(SystemTime, AiAccountsIndex)>> = Mutex::new(None);

fn index_cache() -> MutexGuard<'static, Option<(SystemTime, AiAccountsIndex)>> {
    INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn load_index() -> AiAccountsIndex {
    let path = accounts_path();
    let modified = std::fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok();
    if let Some(modified) = modified
        && let Some((cached_modified, index)) = index_cache().as_ref()
        && *cached_modified == modified
    {
        return index.clone();
    }
    let index = read_index(&path);
    *index_cache() = modified.map(|modified| (modified, index.clone()));
    index
}

fn read_index(path: &Path) -> AiAccountsIndex {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        // No file yet is the normal first-run case — an empty index is correct
        // and not worth logging.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AiAccountsIndex::default();
        }
        Err(error) => {
            log::warn!("ai_accounts: failed to read {}: {error:#}", path.display());
            return AiAccountsIndex::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(index) => index,
        // A parse failure used to silently fall back to an empty index, which
        // both hid the cause (the UI just showed "No AI accounts yet") and
        // risked a later save_index overwriting a recoverable file. Log loudly
        // so the real error is visible.
        Err(error) => {
            log::error!("ai_accounts: failed to parse {}: {error:#}", path.display());
            AiAccountsIndex::default()
        }
    }
}

pub fn save_index(index: &AiAccountsIndex) -> Result<()> {
    let path = accounts_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let bytes = serde_json::to_vec_pretty(index).context("serialize ai accounts index")?;
    *index_cache() = None;
    paths::write_account_index(&path, &bytes).context("write ai_accounts.json")
}

/// Returns the directory under which all per-agent account config dirs are stored.
/// Each individual account lives at `<accounts_root>/<agent_id>/<account_id>/`.
pub fn accounts_root() -> PathBuf {
    paths::data_dir().join("ai_accounts")
}

/// Whether `config_dir` is a directory Lathe created and owns. Accounts
/// imported from `~/.claude-profiles` (and any other account registered by
/// reference) point at directories the user's own workflow still depends on,
/// so removing such an account must not imply removing its files.
///
/// Accounts created before Lathe moved out of Zed's data dir stay under Zed's
/// `ai_accounts/` (moving them would change Claude Code's keychain entry and
/// force a new sign-in). Those count as shared: Lathe builds still on Zed's
/// folders have their own index pointing at the same directories.
pub fn is_managed_config_dir(config_dir: &Path) -> bool {
    config_dir.starts_with(accounts_root())
}

/// Keychain lookup key under which an account's provider API key is stored, for
/// accounts added with an [`ApiKeyOption`]. The value is opaque to
/// the keychain (used only as a service identifier); scoping it per account
/// keeps multiple API-key accounts for the same agent from colliding. Shared by
/// the Add-account modal (write), the ACP spawn path (read), and account delete
/// (cleanup) so all three agree on the location.
pub fn api_key_keychain_url(agent_id: &str, account_id: &str) -> String {
    format!("https://ai-account.lathe/{agent_id}/{account_id}")
}

/// Validates a proposed account display name for an agent. Returns Err with a
/// user-presentable message when the name is empty or already in use within the
/// same agent (case-insensitive). Caller has already loaded `index`.
pub fn validate_new_account_name(
    index: &AiAccountsIndex,
    agent_id: &str,
    display_name: &str,
) -> Result<()> {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("display name must not be empty"));
    }
    let collision = index
        .for_agent(agent_id)
        .any(|account| account.display_name.eq_ignore_ascii_case(trimmed));
    if collision {
        return Err(anyhow!(
            "an account named \"{trimmed}\" already exists for {agent_id}"
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn set_dir_permissions_700(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(path, perms).with_context(|| format!("chmod 700 {}", path.display()))
}

#[cfg(not(unix))]
fn set_dir_permissions_700(_path: &Path) -> Result<()> {
    Ok(())
}

/// Runs the descriptor's [`ProfileSetup`] once the account's config dir exists
/// and before the user attempts to log in.
fn apply_profile_setup(setup: ProfileSetup, config_dir: &Path) -> Result<()> {
    match setup {
        ProfileSetup::None => Ok(()),
        ProfileSetup::CodexFileCredentials => {
            let config_path = config_dir.join("config.toml");
            if config_path.exists() {
                return Ok(());
            }
            std::fs::write(&config_path, "cli_auth_credentials_store = \"file\"\n")
                .with_context(|| format!("writing Codex config.toml at {}", config_path.display()))
        }
        // Pre-select the AI Studio API-key method so the injected key is
        // actually used.
        ProfileSetup::GeminiApiKeyAuth => select_gemini_api_key_auth(config_dir),
    }
}

/// Prepares an account's profile to use a stored API key instead of the
/// agent's own sign-in, for a new account added with a key or an existing one
/// given a key later. The caller stores the key.
pub fn prepare_profile_for_api_key(descriptor: &AgentDescriptor, config_dir: &Path) -> Result<()> {
    let api_key = descriptor
        .profile
        .api_key
        .as_ref()
        .ok_or_else(|| anyhow!("{} doesn't accept an API key", descriptor.display_name))?;
    match api_key.setup {
        ProfileSetup::GeminiApiKeyAuth => select_gemini_api_key_auth(config_dir),
        setup => apply_profile_setup(setup, config_dir),
    }
}

/// Sets `security.auth.selectedType` in `<config_dir>/.gemini/settings.json`
/// to AI Studio API-key auth, keeping everything else in the file. A file that
/// doesn't parse is left alone rather than rewritten, since it's the CLI's.
fn select_gemini_api_key_auth(config_dir: &Path) -> Result<()> {
    let gemini_dir = config_dir.join(".gemini");
    let settings_path = gemini_dir.join("settings.json");
    let mut settings = match std::fs::read(&settings_path) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .with_context(|| format!("parsing Gemini settings at {}", settings_path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("reading Gemini settings at {}", settings_path.display())
            });
        }
    };
    let auth = ["security", "auth"]
        .into_iter()
        .try_fold(&mut settings, |value, key| {
            let object = value.as_object_mut()?;
            let entry = object.entry(key).or_insert_with(|| serde_json::json!({}));
            entry.is_object().then_some(entry)
        })
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| {
            anyhow!(
                "Gemini settings at {} have an unexpected shape",
                settings_path.display()
            )
        })?;
    auth.insert(
        "selectedType".to_string(),
        serde_json::Value::String("gemini-api-key".to_string()),
    );
    std::fs::create_dir_all(&gemini_dir)
        .with_context(|| format!("creating Gemini config dir {}", gemini_dir.display()))?;
    let mut bytes = serde_json::to_vec_pretty(&settings).context("serializing Gemini settings")?;
    bytes.push(b'\n');
    std::fs::write(&settings_path, bytes)
        .with_context(|| format!("writing Gemini settings at {}", settings_path.display()))
}

/// Creates a new account for an agent with a profile contract, materializes
/// its config dir, runs the descriptor's profile setup, and persists it to the
/// registry. `with_api_key` also prepares the profile for the descriptor's
/// [`ApiKeyOption`]; the caller stores the key. The account starts in
/// `AccountState::Created`: it has not yet been logged in.
pub fn create_account(
    descriptor: &AgentDescriptor,
    display_name: &str,
    with_api_key: bool,
) -> Result<AiAccount> {
    let agent_id = descriptor.agent_id.as_ref();
    let mut index = load_index();
    validate_new_account_name(&index, agent_id, display_name)?;

    let account_id = uuid::Uuid::new_v4().to_string();
    let config_dir = accounts_root().join(agent_id).join(&account_id);

    std::fs::create_dir_all(&config_dir)
        .with_context(|| format!("creating account config dir {}", config_dir.display()))?;
    let _ = set_dir_permissions_700(&config_dir);

    apply_profile_setup(descriptor.profile.setup, &config_dir)?;
    if with_api_key {
        prepare_profile_for_api_key(descriptor, &config_dir)?;
    }

    let account = AiAccount {
        id: account_id,
        agent_id: agent_id.to_string(),
        display_name: display_name.trim().to_string(),
        config_dir,
        state: AccountState::Created,
        created_at: Some(Utc::now()),
        last_used_at: None,
    };
    index.upsert(account.clone());
    save_index(&index)?;
    Ok(account)
}

/// Touches the `last_used_at` timestamp on an account and persists. Idempotent
/// when the account doesn't exist (returns Ok without writing). Called from
/// the ACP spawn site whenever a thread resolves to a bound account, and from
/// the chip's switch handler when the user explicitly activates an account.
pub fn mark_account_used(account_id: &str) -> Result<()> {
    let mut index = load_index();
    if index.find(account_id).is_none() {
        return Ok(());
    }
    index.touch(account_id)?;
    save_index(&index)
}

/// Removes an account from the registry and returns it. The config dir is
/// deliberately left on disk: a caller that wants it gone should move it to
/// the system trash (see the Manage AI Accounts modal) so the operation stays
/// recoverable, and so accounts that merely reference an external directory
/// (`is_managed_config_dir` is false) can be unregistered without destroying
/// data the user still uses outside Lathe.
///
/// Returns Err if no account with that id exists.
pub fn delete_account(account_id: &str) -> Result<AiAccount> {
    let mut index = load_index();
    let account = index
        .remove(account_id)
        .ok_or_else(|| anyhow!("no account with id {account_id}"))?;
    save_index(&index)?;
    Ok(account)
}

/// Outcome of a single `import_from_claude_profiles` invocation.
#[derive(Clone, Debug, Default)]
pub struct ClaudeProfilesImport {
    /// Newly registered AI accounts.
    pub imported: Vec<AiAccount>,
    /// Profile dirs that already had a matching account registered.
    pub skipped_existing: Vec<String>,
    /// Profile dir names that were unreadable (logged for diagnosis).
    pub failed: Vec<String>,
}

/// Resolves the directory used by Chris Paterson's `claude-account-switcher`
/// shell helper. Defaults to `~/.claude-profiles` and respects the same
/// `CLAUDE_PROFILES_DIR` env override that the shell helper uses.
pub fn claude_profiles_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("CLAUDE_PROFILES_DIR") {
        if !custom.is_empty() {
            return Some(PathBuf::from(custom));
        }
    }
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".claude-profiles"))
}

/// Walks `~/.claude-profiles/<name>/` and registers each existing profile dir
/// as a Claude Code AI account pointing at that directory. The profile dirs
/// are NOT copied — registration is by reference, so the user's existing
/// shell-based workflow keeps working alongside Lathe.
///
/// Idempotent: profile dirs whose path matches an already-registered Claude
/// Code account are reported as `skipped_existing` rather than re-imported.
/// Display name collisions are resolved by appending " (imported)".
pub fn import_from_claude_profiles() -> Result<ClaudeProfilesImport> {
    let mut report = ClaudeProfilesImport::default();
    let Some(root) = claude_profiles_dir() else {
        return Ok(report);
    };
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error).context("reading claude-profiles directory"),
    };

    let mut index = load_index();
    let agent_id = CLAUDE_CODE_AGENT_ID;
    let mut changed = false;

    for entry in entries.flatten() {
        let profile_path = entry.path();
        if !profile_path.is_dir() {
            continue;
        }
        let Some(name) = profile_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            report.failed.push(profile_path.display().to_string());
            continue;
        };
        // Skip dirs that don't look like a Claude Code config dir at all —
        // the shell helper symlinks settings.json from ~/.claude/ into each
        // profile, so the absence of any common indicator is a signal the
        // dir is something else entirely.
        let looks_like_profile = profile_path.join("settings.json").exists()
            || profile_path.join("projects").exists()
            || profile_path.join("sessions").exists();
        if !looks_like_profile {
            continue;
        }

        let already_registered = index
            .for_agent(agent_id)
            .any(|account| account.config_dir == profile_path);
        if already_registered {
            report.skipped_existing.push(name);
            continue;
        }

        let display_name = unique_display_name(&index, agent_id, &name);
        let account = AiAccount {
            id: uuid::Uuid::new_v4().to_string(),
            agent_id: agent_id.to_string(),
            display_name,
            config_dir: profile_path,
            state: AccountState::Authenticated,
            created_at: Some(Utc::now()),
            last_used_at: None,
        };
        report.imported.push(account.clone());
        index.upsert(account);
        changed = true;
    }

    if changed {
        save_index(&index)?;
    }
    Ok(report)
}

fn unique_display_name(index: &AiAccountsIndex, agent_id: &str, base: &str) -> String {
    if validate_new_account_name(index, agent_id, base).is_ok() {
        return base.to_string();
    }
    let candidate = format!("{base} (imported)");
    if validate_new_account_name(index, agent_id, &candidate).is_ok() {
        return candidate;
    }
    // Fall back to a numbered suffix so we never block the import on a name clash.
    for n in 2..1000 {
        let candidate = format!("{base} (imported {n})");
        if validate_new_account_name(index, agent_id, &candidate).is_ok() {
            return candidate;
        }
    }
    format!("{base} (imported {})", uuid::Uuid::new_v4())
}

/// Runs a [`VerifyStrategy::Command`] check with the account's profile env var
/// set, returning whether the process exited successfully. A non-zero exit is
/// `Ok(false)` rather than `Err` so callers can flip the account state to
/// `Failed` without distinguishing "verify command crashed" from "verify
/// command said not authenticated." Spawn-time IO errors propagate, as does a
/// descriptor whose strategy is not a command.
pub async fn verify_account(account: &AiAccount, descriptor: &AgentDescriptor) -> Result<bool> {
    let VerifyStrategy::Command(argv) = &descriptor.profile.verify else {
        return Err(anyhow!("{} has no verify command", descriptor.display_name));
    };
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| anyhow!("verify command is empty for agent {}", account.agent_id))?;
    let status = smol::process::Command::new(program.as_ref())
        .args(args.iter().map(SharedString::as_ref))
        .env(
            descriptor.profile.profile_env_var.as_ref(),
            &account.config_dir,
        )
        .stdout(smol::process::Stdio::null())
        .stderr(smol::process::Stdio::null())
        .status()
        .await
        .with_context(|| format!("spawning verify command for agent {}", account.agent_id))?;
    Ok(status.success())
}

#[cfg(test)]
mod ai_accounts_tests;
