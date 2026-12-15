mod account_index;

pub use account_index::GitHostAccount;
use account_index::*;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result};
use collections::HashMap;
use credentials_provider::CredentialsProvider;
use futures::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, AsyncApp, BorrowAppContext as _, Context, EntityId, Global, Subscription,
    Task,
};
use http_client::HttpClient;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::hosting_provider::{
    GitHostAuth, GitHostAuthKind, GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote,
    RepositoryAccess,
};

/// A specific git host Lathe can authenticate against for pull-request
/// operations: the protocol it speaks plus the hostname it lives at.
///
/// Resolved from the hosting-provider registry rather than hardcoded, so
/// enterprise and self-hosted instances are first-class. Their hostnames are
/// only known at runtime (from the `git_hosting_providers` setting, or inferred
/// from the repository's own remote), which a fixed enum could never express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHost {
    kind: GitHostAuthKind,
    host: Arc<str>,
    /// The provider's configured name, e.g. "GitHub" or "BigCorp GitHub".
    display_name: Arc<str>,
}

impl GitHost {
    pub fn kind(&self) -> GitHostAuthKind {
        self.kind
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Name to show in menus and modals. Falls back to the hostname when a
    /// self-hosted provider was configured without a distinguishing name, so
    /// two GitHub entries never render identically.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Whether this is the vendor's public instance rather than an enterprise
    /// or self-hosted deployment. Drives the connect flow: only the public
    /// GitHub can use the device flow, because the OAuth app backing it is
    /// registered against `github.com`.
    pub fn is_public_instance(&self) -> bool {
        &*self.host == self.kind.public_host()
    }

    /// Builds the API auth value for a stored `(username, secret)` credential.
    pub fn auth(&self, username: String, secret: String) -> GitHostAuth {
        self.kind.auth(username, secret)
    }

    /// Resolves a hostname to a connectable host by asking the provider registry
    /// which provider serves it. Returns `None` for hosts with no registered
    /// provider, or whose provider has no authentication flow.
    pub fn resolve(cx: &App, host: &str) -> Option<GitHost> {
        connectable_hosts(cx)
            .into_iter()
            .find(|candidate| &*candidate.host == host)
    }

    /// Async-context counterpart of [`GitHost::resolve`].
    pub fn resolve_async(cx: &AsyncApp, host: &str) -> Option<GitHost> {
        cx.update(|cx| GitHost::resolve(cx, host))
    }
}

/// Every host in the registry that Lathe knows how to authenticate against,
/// deduplicated by hostname with the vendor's public instances listed first.
///
/// The set is dynamic: registering a self-hosted provider (through settings or
/// from a repository remote) makes that instance connectable without any change
/// here.
pub fn connectable_hosts(cx: &App) -> Vec<GitHost> {
    let Some(registry) = GitHostingProviderRegistry::try_global(cx) else {
        return Vec::new();
    };
    let mut hosts: Vec<GitHost> = Vec::new();
    for provider in registry.list_hosting_providers() {
        let Some(kind) = provider.auth_kind() else {
            continue;
        };
        let Some(host) = provider.base_url().host_str().map(Arc::<str>::from) else {
            continue;
        };
        if hosts.iter().any(|existing| existing.host == host) {
            continue;
        }
        let name = provider.name();
        // A self-hosted provider configured without a distinguishing name would
        // otherwise render as a second, identical "GitHub" menu entry.
        let display_name: Arc<str> = if &*host == kind.public_host() {
            Arc::from(name.as_str())
        } else {
            Arc::from(format!("{name} ({host})").as_str())
        };
        hosts.push(GitHost {
            kind,
            host,
            display_name,
        });
    }
    hosts.sort_by_key(|host| !host.is_public_instance());
    hosts
}

/// The keychain key a host's original, single credential is stored under.
/// Still used for the account that existing connection becomes, so upgrading
/// does not ask anyone to sign in again.
pub fn host_credential_url(host: &str) -> String {
    format!("https://{host}")
}

/// The id given to a connection made before a host could hold several
/// accounts. Its secret stays under [`host_credential_url`].
const LEGACY_ACCOUNT_ID: &str = "default";

fn account_credential_url(host: &str, account_id: &str) -> String {
    if account_id == LEGACY_ACCOUNT_ID {
        host_credential_url(host)
    } else {
        format!("https://{host}/lathe-git-account/{account_id}")
    }
}

/// What each connected account can do in one repository, keyed by account id.
/// `None` when no account's access could be determined.
type AccountAccess = Option<HashMap<String, RepositoryAccess>>;

/// Detected [`AccountAccess`] per `(host, "owner/repo")`, for this session only
/// since membership changes on the host. Cleared whenever the connected
/// accounts change.
#[derive(Default)]
struct RepositoryAccessCache(HashMap<(String, String), Shared<Task<AccountAccess>>>);

impl Global for RepositoryAccessCache {}

fn repository_key(host: &str, remote: &ParsedGitRemote) -> (String, String) {
    (
        host.to_string(),
        format!("{}/{}", remote.owner, remote.repo),
    )
}

struct GlobalGitHostCredentials(Arc<dyn CredentialsProvider>);

impl Global for GlobalGitHostCredentials {}

/// In-memory copy of the account index, for synchronous use while rendering.
/// Holds NO secrets.
#[derive(Default)]
struct GitHostConnections(AccountIndex);

impl Global for GitHostConnections {}

/// The account each workspace picked for each host, keyed by the workspace
/// entity and then by hostname. A workspace with no entry for a host uses the
/// host's default account.
#[derive(Default)]
pub struct WorkspaceGitHostAccounts(HashMap<EntityId, HashMap<String, String>>);

impl Global for WorkspaceGitHostAccounts {}

impl WorkspaceGitHostAccounts {
    pub fn bindings(workspace: EntityId, cx: &App) -> HashMap<String, String> {
        cx.try_global::<Self>()
            .and_then(|this| this.0.get(&workspace).cloned())
            .unwrap_or_default()
    }

    pub fn set_all(workspace: EntityId, bindings: HashMap<String, String>, cx: &mut App) {
        cx.default_global::<Self>().0.insert(workspace, bindings);
    }

    /// Binds (`Some`) or unbinds (`None`) the workspace's account for `host`
    /// and returns the workspace's full binding map, for persisting. Views
    /// observing connections reload, since the account behind their requests
    /// may have changed.
    pub fn bind(
        workspace: EntityId,
        host: &str,
        account_id: Option<String>,
        cx: &mut App,
    ) -> HashMap<String, String> {
        let bindings = cx.default_global::<Self>().0.entry(workspace).or_default();
        match account_id {
            Some(account_id) => {
                bindings.insert(host.to_string(), account_id);
            }
            None => {
                bindings.remove(host);
            }
        }
        let bindings = bindings.clone();
        cx.update_default_global::<GitHostConnections, _>(|_, _| {});
        cx.refresh_windows();
        bindings
    }
}

/// Which workspace each project belongs to, so code that only has the project
/// (an agent being spawned) can use that workspace's account picks.
#[derive(Default)]
struct ProjectWorkspaces(HashMap<EntityId, EntityId>);

impl Global for ProjectWorkspaces {}

pub fn register_project_workspace(project: EntityId, workspace: EntityId, cx: &mut App) {
    cx.default_global::<ProjectWorkspaces>()
        .0
        .insert(project, workspace);
}

pub fn workspace_for_project(project: EntityId, cx: &App) -> Option<EntityId> {
    cx.try_global::<ProjectWorkspaces>()?
        .0
        .get(&project)
        .copied()
}

/// Installs the credentials provider used for git-host secrets and kicks off an
/// initial refresh of the connection snapshot. Call once at startup.
pub fn init(provider: Arc<dyn CredentialsProvider>, cx: &mut App) {
    cx.set_global(GlobalGitHostCredentials(provider));
    refresh_connections(cx);
}

fn provider(cx: &AsyncApp) -> Result<Arc<dyn CredentialsProvider>> {
    cx.try_read_global::<GlobalGitHostCredentials, _>(|global, _| global.0.clone())
        .context("git host credentials store is not initialized")
}

async fn read_credential(cx: &AsyncApp, url: &str) -> Result<Option<(String, String)>> {
    let provider = provider(cx)?;
    let Some((username, secret)) = provider.read_credentials(url, cx).await? else {
        return Ok(None);
    };
    let secret = String::from_utf8(secret).context("stored credential was not valid UTF-8")?;
    Ok(Some((username, secret)))
}

/// Every account connected for `host`, in the order they were added.
pub fn accounts(cx: &App, host: &str) -> Vec<GitHostAccount> {
    cx.try_global::<GitHostConnections>()
        .and_then(|connections| connections.0.hosts.get(host))
        .map(|host_accounts| host_accounts.accounts.clone())
        .unwrap_or_default()
}

/// The account `workspace` uses for `host`: the workspace's own pick when it
/// still exists, otherwise the host's default. `None` when nothing is
/// connected.
pub fn active_account(cx: &App, workspace: Option<EntityId>, host: &str) -> Option<GitHostAccount> {
    let host_accounts = cx.try_global::<GitHostConnections>()?.0.hosts.get(host)?;
    workspace_pick(cx, workspace, host)
        .and_then(|bound_id| host_accounts.find(bound_id))
        .or_else(|| host_accounts.default_account())
        .cloned()
}

fn workspace_pick<'a>(cx: &'a App, workspace: Option<EntityId>, host: &str) -> Option<&'a str> {
    cx.try_global::<WorkspaceGitHostAccounts>()?
        .0
        .get(&workspace?)?
        .get(host)
        .map(String::as_str)
}

/// The account `workspace` uses for one repository on `host`: whichever
/// connected account can do the most there, once detected, otherwise the
/// workspace's account for the host. Synchronous, for rendering; detection is
/// started by [`auth_for_repository`].
pub fn account_for_repository(
    cx: &App,
    workspace: Option<EntityId>,
    host: &str,
    remote: &ParsedGitRemote,
) -> Option<GitHostAccount> {
    let detected = cx
        .try_global::<RepositoryAccessCache>()
        .and_then(|cache| cache.0.get(&repository_key(host, remote)))
        .and_then(|detection| detection.peek())
        .and_then(Option::as_ref);
    if let Some(access) = detected
        && let Some(host_accounts) = cx
            .try_global::<GitHostConnections>()
            .and_then(|connections| connections.0.hosts.get(host))
        && let Some(account) =
            host_accounts.most_capable_account(access, workspace_pick(cx, workspace, host))
    {
        return Some(account.clone());
    }
    active_account(cx, workspace, host)
}

/// Asks the host what each connected account can do in the repository, once
/// per session. Returns `None` when there is nothing to choose between.
fn detect_repository_access(
    cx: &mut App,
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: &ParsedGitRemote,
    http_client: Arc<dyn HttpClient>,
) -> Option<Shared<Task<AccountAccess>>> {
    let host = provider.base_url().host_str()?.to_string();
    let git_host = GitHost::resolve(cx, &host)?;
    let host_accounts = accounts(cx, &host);
    if host_accounts.len() < 2 {
        return None;
    }
    let key = repository_key(&host, remote);
    if let Some(detection) = cx
        .try_global::<RepositoryAccessCache>()
        .and_then(|cache| cache.0.get(&key))
        // A detection that learned nothing (e.g. it ran offline) is retried.
        .filter(|detection| !matches!(detection.peek(), Some(None)))
    {
        return Some(detection.clone());
    }

    let remote = ParsedGitRemote {
        owner: remote.owner.clone(),
        repo: remote.repo.clone(),
    };
    let detection = cx
        .spawn(async move |cx| {
            let cx = &*cx;
            let checks = host_accounts.into_iter().map(|account| {
                let host = &host;
                let git_host = &git_host;
                let provider = &provider;
                let remote = &remote;
                let http_client = http_client.clone();
                async move {
                    let (username, secret) =
                        read_credential(cx, &account_credential_url(host, &account.id))
                            .await
                            .log_err()
                            .flatten()?;
                    let access = provider
                        .repository_access(
                            remote,
                            Some(git_host.auth(username, secret)),
                            http_client,
                        )
                        .await
                        .log_err()
                        .flatten()?;
                    Some((account.id, access))
                }
            });
            let access: HashMap<String, RepositoryAccess> = futures::future::join_all(checks)
                .await
                .into_iter()
                .flatten()
                .collect();
            (!access.is_empty()).then_some(access)
        })
        .shared();
    cx.default_global::<RepositoryAccessCache>()
        .0
        .insert(key, detection.clone());
    Some(detection)
}

/// The login of the account `workspace` uses for `host`, for synchronous use
/// during rendering. May briefly lag a connect/disconnect until the async
/// refresh completes.
pub fn connected_username(cx: &App, workspace: Option<EntityId>, host: &str) -> Option<String> {
    active_account(cx, workspace, host).map(|account| account.username)
}

/// Reads the credential of the account `workspace` uses for `host` and
/// converts it into a ready-to-use [`GitHostAuth`]. Returns `None` when the
/// host has no registered provider with an auth flow, or when nothing is
/// connected for it.
pub async fn auth_for_host(
    cx: &AsyncApp,
    workspace: Option<EntityId>,
    host: &str,
) -> Result<Option<GitHostAuth>> {
    let Some(git_host) = GitHost::resolve_async(cx, host) else {
        return Ok(None);
    };
    let Some(account) = cx.update(|cx| active_account(cx, workspace, host)) else {
        return Ok(None);
    };
    Ok(
        read_credential(cx, &account_credential_url(host, &account.id))
            .await?
            .map(|(username, secret)| git_host.auth(username, secret)),
    )
}

/// Reads the credential of the account `workspace` uses for one repository,
/// first detecting which connected account can do the most there when the host
/// has several. Requests scoped to a repository should use this rather than
/// [`auth_for_host`], so each repository gets the account that can use it.
pub async fn auth_for_repository(
    cx: &AsyncApp,
    workspace: Option<EntityId>,
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: &ParsedGitRemote,
    http_client: Arc<dyn HttpClient>,
) -> Result<Option<GitHostAuth>> {
    let Some(host) = provider.base_url().host_str().map(str::to_string) else {
        return Ok(None);
    };
    let Some(git_host) = GitHost::resolve_async(cx, &host) else {
        return Ok(None);
    };
    let detection = cx.update(|cx| detect_repository_access(cx, provider, remote, http_client));
    if let Some(detection) = detection {
        detection.await;
    }
    let Some(account) = cx.update(|cx| account_for_repository(cx, workspace, &host, remote)) else {
        return Ok(None);
    };
    Ok(
        read_credential(cx, &account_credential_url(&host, &account.id))
            .await?
            .map(|(username, secret)| git_host.auth(username, secret)),
    )
}

/// The environment variable a host's command-line tool reads its token from:
/// `gh` for GitHub and GitHub Enterprise, `glab` for GitLab. `None` for
/// Bitbucket, which has no standard tool that takes a token this way.
fn cli_token_variable(git_host: &GitHost) -> Option<&'static str> {
    match git_host.kind() {
        // `gh` sends GH_TOKEN to github.com and GHE.com's `*.ghe.com` tenants,
        // and GH_ENTERPRISE_TOKEN to every Enterprise Server host.
        GitHostAuthKind::GitHub
            if git_host.is_public_instance() || git_host.host().ends_with(".ghe.com") =>
        {
            Some("GH_TOKEN")
        }
        GitHostAuthKind::GitHub => Some("GH_ENTERPRISE_TOKEN"),
        GitHostAuthKind::GitLab => Some("GITLAB_TOKEN"),
        GitHostAuthKind::Bitbucket => None,
    }
}

/// The variables that make `gh` and `glab` act as the account the pull-request
/// panel uses for each repository, so an agent working on a pull request from
/// its own shell does so as the same account. Repositories come in priority
/// order: each variable holds one token, so when two repositories need the same
/// variable the earlier one keeps it.
pub async fn cli_env_for_repositories(
    cx: &AsyncApp,
    workspace: Option<EntityId>,
    repositories: Vec<(Arc<dyn GitHostingProvider + Send + Sync>, ParsedGitRemote)>,
    http_client: Arc<dyn HttpClient>,
) -> HashMap<String, String> {
    let mut env = HashMap::default();
    for (provider, remote) in repositories {
        let Some(host) = provider.base_url().host_str().map(str::to_string) else {
            continue;
        };
        let Some(variable) =
            GitHost::resolve_async(cx, &host).and_then(|git_host| cli_token_variable(&git_host))
        else {
            continue;
        };
        if env.contains_key(variable) {
            continue;
        }
        match auth_for_repository(cx, workspace, provider, &remote, http_client.clone()).await {
            // `gh` and `glab` only take a bare token; a Basic credential has no
            // equivalent variable.
            Ok(Some(GitHostAuth::Bearer(token))) => {
                env.insert(variable.to_string(), token);
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!("git host accounts: no credential for {host}: {error:#}");
            }
        }
    }
    env
}

/// Stores a credential as an account on `host`, makes it the host's default,
/// and returns its id. Reconnecting an account that is already there (same
/// non-empty username) replaces its secret rather than adding a duplicate.
pub async fn add_account(
    cx: &AsyncApp,
    host: &str,
    username: &str,
    secret: &str,
) -> Result<String> {
    let provider = provider(cx)?;
    let mut index = cx.background_spawn(async { load_index() }).await;
    let host_accounts = index.hosts.entry(host.to_string()).or_default();
    let existing = (!username.is_empty())
        .then(|| {
            host_accounts
                .accounts
                .iter()
                .find(|account| account.username == username)
        })
        .flatten()
        .map(|account| account.id.clone());
    let account_id = existing.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    provider
        .write_credentials(
            &account_credential_url(host, &account_id),
            username,
            secret.as_bytes(),
            cx,
        )
        .await?;
    if host_accounts.find(&account_id).is_none() {
        host_accounts.accounts.push(GitHostAccount {
            id: account_id.clone(),
            username: username.to_string(),
        });
    }
    host_accounts.default = Some(account_id.clone());
    cx.background_spawn(async move { save_index(&index) })
        .await?;
    cx.update(refresh_connections);
    Ok(account_id)
}

/// Deletes one account's credential and drops it from the host's list.
/// Workspaces that were using it fall back to the host's default.
pub async fn remove_account(cx: &AsyncApp, host: &str, account_id: &str) -> Result<()> {
    let provider = provider(cx)?;
    provider
        .delete_credentials(&account_credential_url(host, account_id), cx)
        .await?;
    let mut index = cx.background_spawn(async { load_index() }).await;
    if let Some(host_accounts) = index.hosts.get_mut(host) {
        host_accounts
            .accounts
            .retain(|account| account.id != account_id);
        if host_accounts.default.as_deref() == Some(account_id) {
            host_accounts.default = host_accounts
                .accounts
                .first()
                .map(|account| account.id.clone());
        }
        if host_accounts.accounts.is_empty() {
            index.hosts.remove(host);
        }
    }
    cx.background_spawn(async move { save_index(&index) })
        .await?;
    cx.update(refresh_connections);
    Ok(())
}

/// Re-reads the account index, adopts any connection made before hosts could
/// hold several accounts, updates the in-memory snapshot, and refreshes open
/// windows so menus reflect the change.
pub fn refresh_connections(cx: &mut App) {
    // Resolved synchronously: the registry lives behind a global that the
    // spawned task cannot borrow across its await points.
    let hosts: Vec<Arc<str>> = connectable_hosts(cx)
        .into_iter()
        .map(|host| host.host)
        .collect();
    cx.spawn(async move |cx| {
        let mut index = cx.background_spawn(async { load_index() }).await;
        let mut adopted = false;
        for host in hosts {
            if index.hosts.contains_key(&*host) {
                continue;
            }
            if let Ok(Some((username, _secret))) =
                read_credential(cx, &host_credential_url(&host)).await
            {
                index.hosts.insert(
                    host.to_string(),
                    HostAccounts {
                        accounts: vec![GitHostAccount {
                            id: LEGACY_ACCOUNT_ID.to_string(),
                            username,
                        }],
                        default: Some(LEGACY_ACCOUNT_ID.to_string()),
                    },
                );
                adopted = true;
            }
        }
        if adopted {
            let snapshot = index.clone();
            cx.background_spawn(async move { save_index(&snapshot) })
                .await
                .log_err();
        }
        cx.update(|cx| {
            cx.set_global(GitHostConnections(index));
            // Which account suits a repository depends on the accounts there are.
            cx.set_global(RepositoryAccessCache::default());
            cx.refresh_windows();
        })
    })
    .detach();
}

/// Registers `on_change` to run whenever the connected accounts change, or a
/// workspace switches which account it uses. Pull-request views use this to
/// reload with the right credentials. The returned [`Subscription`] must be
/// retained for the callback to stay active.
pub fn observe_connections<T: 'static>(
    cx: &mut Context<T>,
    on_change: impl FnMut(&mut T, &mut Context<T>) + 'static,
) -> Subscription {
    cx.observe_global::<GitHostConnections>(on_change)
}

#[cfg(test)]
mod tests;
