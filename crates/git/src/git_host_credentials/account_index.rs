use super::*;

/// One connected account on a git host. Holds no secret: that lives in the
/// keychain and is read only when an API call is made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHostAccount {
    pub id: String,
    /// The account's login, shown in menus. Empty when the host couldn't
    /// report it at connect time.
    pub username: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct HostAccounts {
    pub(super) accounts: Vec<GitHostAccount>,
    /// Used by workspaces that haven't picked an account of their own: the
    /// account connected or switched to most recently.
    pub(super) default: Option<String>,
}

impl HostAccounts {
    pub(super) fn find(&self, account_id: &str) -> Option<&GitHostAccount> {
        self.accounts
            .iter()
            .find(|account| account.id == account_id)
    }

    pub(super) fn default_account(&self) -> Option<&GitHostAccount> {
        self.default
            .as_deref()
            .and_then(|id| self.find(id))
            .or_else(|| self.accounts.first())
    }

    /// The account with the most access to a repository. Among equally capable
    /// accounts the workspace's own pick wins, then the host default, so a
    /// manual choice still applies wherever it works. `None` when no account's
    /// access is known or none can use the repository, leaving the choice to
    /// [`active_account`].
    pub(super) fn most_capable_account(
        &self,
        access: &HashMap<String, RepositoryAccess>,
        workspace_pick: Option<&str>,
    ) -> Option<&GitHostAccount> {
        let best = self
            .accounts
            .iter()
            .filter_map(|account| access.get(&account.id))
            .max()
            .copied()?;
        if best == RepositoryAccess::None {
            return None;
        }
        let is_best = |account: &&GitHostAccount| access.get(&account.id) == Some(&best);
        workspace_pick
            .and_then(|id| self.find(id))
            .filter(is_best)
            .or_else(|| {
                self.default
                    .as_deref()
                    .and_then(|id| self.find(id))
                    .filter(is_best)
            })
            .or_else(|| self.accounts.iter().find(is_best))
    }
}

/// Which accounts each host has. Shared by every window and every running
/// instance, since it is just a list of what's in the keychain; which one a
/// workspace uses is tracked separately, per workspace.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct AccountIndex {
    #[serde(default)]
    pub(super) hosts: HashMap<String, HostAccounts>,
}

pub(super) fn index_path() -> PathBuf {
    paths::account_indexes_dir().join("git_host_accounts.json")
}

pub(super) fn load_index() -> AccountIndex {
    match std::fs::read(index_path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).log_err().unwrap_or_default(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AccountIndex::default(),
        Err(error) => {
            log::error!("git host accounts: failed to read index: {error}");
            AccountIndex::default()
        }
    }
}

pub(super) fn save_index(index: &AccountIndex) -> Result<()> {
    let path = index_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    paths::write_account_index(&path, &serde_json::to_vec_pretty(index)?)
        .with_context(|| format!("writing {}", path.display()))
}
