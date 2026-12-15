use std::{ops::Range, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;
use derive_more::{Deref, DerefMut};
use gpui::{App, Global, SharedString};
use http_client::HttpClient;
use itertools::Itertools;
use parking_lot::RwLock;
use url::Url;

use crate::repository::RepoPath;

// Lathe pull-request data types live in a sibling module; re-exported here so the
// GitHostingProvider trait methods below and cross-crate callers keep their
// existing `git::hosting_provider::...` / `git::...` paths.
pub use crate::pull_requests::*;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct PullRequest {
    pub number: u32,
    pub url: Url,
}

#[derive(Clone)]
pub struct GitRemote {
    pub host: Arc<dyn GitHostingProvider + Send + Sync + 'static>,
    pub owner: SharedString,
    pub repo: SharedString,
}

impl std::fmt::Debug for GitRemote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitRemote")
            .field("host", &self.host.name())
            .field("owner", &self.owner)
            .field("repo", &self.repo)
            .finish()
    }
}

impl GitRemote {
    pub fn host_supports_avatars(&self) -> bool {
        self.host.supports_avatars()
    }

    pub async fn avatar_url(
        &self,
        commit: SharedString,
        author_email: Option<SharedString>,
        client: Arc<dyn HttpClient>,
    ) -> Option<Url> {
        self.host
            .commit_author_avatar_url(&self.owner, &self.repo, commit, author_email, client)
            .await
            .ok()
            .flatten()
    }
}

pub struct BuildCommitPermalinkParams<'a> {
    pub sha: &'a str,
}

pub struct BuildPermalinkParams<'a> {
    pub sha: &'a str,
    /// URL-escaped path using unescaped `/` as the directory separator.
    pub path: String,
    pub selection: Option<Range<u32>>,
}

impl<'a> BuildPermalinkParams<'a> {
    pub fn new(sha: &'a str, path: &RepoPath, selection: Option<Range<u32>>) -> Self {
        Self {
            sha,
            path: path.components().map(urlencoding::encode).join("/"),
            selection,
        }
    }
}

/// Header line in a pull request's unified diff for a file whose patch the host
/// withheld (GitHub omits it when a single file's diff is too large). Git never
/// emits this line, so it can't collide with a real diff header.
pub const PATCH_OMITTED_MARKER: &str = "Patch omitted by host";

/// A Git hosting provider.
#[async_trait]
pub trait GitHostingProvider {
    /// Returns the name of the provider.
    fn name(&self) -> String;

    /// Returns the base URL of the provider.
    fn base_url(&self) -> Url;

    /// Returns a permalink to a Git commit on this hosting provider.
    fn build_commit_permalink(
        &self,
        remote: &ParsedGitRemote,
        params: BuildCommitPermalinkParams,
    ) -> Url;

    /// Returns a permalink to a file and/or selection on this hosting provider.
    fn build_permalink(&self, remote: ParsedGitRemote, params: BuildPermalinkParams) -> Url;

    /// Returns a URL to create a pull request on this hosting provider.
    fn build_create_pull_request_url(
        &self,
        _remote: &ParsedGitRemote,
        _source_branch: &str,
    ) -> Option<Url> {
        None
    }

    /// Returns whether this provider supports avatars.
    fn supports_avatars(&self) -> bool;

    /// Returns a URL fragment to the given line selection.
    fn line_fragment(&self, selection: &Range<u32>) -> String {
        if selection.start == selection.end {
            let line = selection.start + 1;

            self.format_line_number(line)
        } else {
            let start_line = selection.start + 1;
            let end_line = selection.end + 1;

            self.format_line_numbers(start_line, end_line)
        }
    }

    /// Returns a formatted line number to be placed in a permalink URL.
    fn format_line_number(&self, line: u32) -> String;

    /// Returns a formatted range of line numbers to be placed in a permalink URL.
    fn format_line_numbers(&self, start_line: u32, end_line: u32) -> String;

    fn parse_remote_url(&self, url: &str) -> Option<ParsedGitRemote>;

    fn extract_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _message: &str,
    ) -> Option<PullRequest> {
        None
    }

    async fn commit_author_avatar_url(
        &self,
        _repo_owner: &str,
        _repo: &str,
        _commit: SharedString,
        _author_email: Option<SharedString>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<Url>> {
        Ok(None)
    }

    /// The authentication protocol this provider speaks for pull-request
    /// operations, or `None` when Lathe has no connect flow for it.
    ///
    /// Providers carry their own `base_url`, so returning `Some` here is what
    /// makes an enterprise or self-hosted instance connectable rather than only
    /// the vendor's public host.
    fn auth_kind(&self) -> Option<GitHostAuthKind> {
        None
    }

    /// The login of the account a credential authenticates as on this host,
    /// used to label the connected account in menus. `None` when the host cannot
    /// report it.
    ///
    /// Providers resolve this against their own `base_url`, so an enterprise
    /// instance reports the account on that instance rather than on the vendor's
    /// public host.
    async fn fetch_authenticated_user(
        &self,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        Ok(None)
    }

    /// List pull requests on the host for the given remote. The default
    /// implementation returns an empty list — providers that support the
    /// concept (GitHub, GitLab, Bitbucket, etc.) override it with the relevant
    /// HTTP call. Errors surface as `Err`; callers typically render them
    /// inline in the PR panel.
    async fn list_pull_requests(
        &self,
        _remote: &ParsedGitRemote,
        _filter: PullRequestListFilter,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Vec<PullRequestSummary>> {
        Ok(Vec::new())
    }

    /// Open a new pull request, returning a summary of what was created so the
    /// caller can navigate straight to it.
    async fn create_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _request: NewPullRequest,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<PullRequestSummary> {
        anyhow::bail!("creating pull requests is not supported by this hosting provider")
    }

    /// What the account behind `auth` can do in the repository, used to pick
    /// which of several connected accounts serves it. `None` when the host
    /// cannot report it, in which case the account choice falls back to the
    /// workspace's pick.
    async fn repository_access(
        &self,
        _remote: &ParsedGitRemote,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<RepositoryAccess>> {
        Ok(None)
    }

    /// The repository's default branch, used to prefill the target of a new pull
    /// request. `None` when the host cannot report it, in which case the caller
    /// falls back to its own guess rather than blocking.
    async fn default_branch(
        &self,
        _remote: &ParsedGitRemote,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        Ok(None)
    }

    /// Fetch the full detail for a single pull request by number. Default
    /// implementation reports "not supported" so the PR panel can fall back to
    /// just opening the host URL.
    async fn get_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<PullRequestDetail> {
        anyhow::bail!("pull request detail not supported by this hosting provider")
    }

    /// Fetch the unified-diff representation of a pull request. Returned as a
    /// raw string so callers can hand it to the existing diff plumbing without
    /// imposing a structured shape here. A file whose changes the host lists but
    /// whose patch it withholds carries a [`PATCH_OMITTED_MARKER`] header line
    /// and no hunks, so callers know to load it from full content.
    async fn get_pull_request_diff(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<String> {
        anyhow::bail!("pull request diff not supported by this hosting provider")
    }

    /// Fetch every inline review comment on a pull request.
    async fn get_pull_request_comments(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Vec<PullRequestReviewComment>> {
        Ok(Vec::new())
    }

    /// The merge base of `base` and `head`, which is what a pull request's diff
    /// is computed against. `None` when the host can't report it, in which case
    /// callers fall back to `base` itself.
    async fn merge_base(
        &self,
        _remote: &ParsedGitRemote,
        _base: &str,
        _head: &str,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Fetch the full UTF-8 content of a file at a given revision (commit SHA or
    /// ref). The PR view uses this to anchor review comments to their exact line
    /// even when that line is unchanged and so absent from the diff.
    async fn get_file_content(
        &self,
        _remote: &ParsedGitRemote,
        _path: &str,
        _revision: &str,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<String> {
        anyhow::bail!("fetching file content is not supported by this hosting provider")
    }

    /// Whether this host models draft pull requests at all.
    ///
    /// Bitbucket Cloud does not, so the UI hides the promote-to-ready control
    /// rather than offering an action that can only ever fail.
    fn supports_draft_pull_requests(&self) -> bool {
        false
    }

    /// The host's own word for closing a pull request without merging.
    /// Bitbucket calls it declining, and matching the host's vocabulary matters
    /// when the button is destructive.
    fn close_verb(&self) -> &'static str {
        "Close"
    }

    /// Close a pull request without merging it.
    async fn close_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("closing pull requests is not supported by this hosting provider")
    }

    /// Reopen a previously closed pull request.
    async fn reopen_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("reopening pull requests is not supported by this hosting provider")
    }

    /// Accounts the host will accept as reviewers on this repository, for
    /// offering a choice rather than making the user recall a handle. Hosts
    /// that cannot enumerate them return an empty list, and the UI falls back
    /// to free text.
    async fn list_reviewer_candidates(
        &self,
        _remote: &ParsedGitRemote,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Vec<ReviewerCandidate>> {
        Ok(Vec::new())
    }

    /// Request review from the named accounts, in addition to any already
    /// requested. `reviewers` are the logins a user would type; providers that
    /// address accounts by an opaque id resolve them internally.
    async fn request_reviewers(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _reviewers: Vec<SharedString>,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("requesting reviewers is not supported by this hosting provider")
    }

    /// Move a pull request between draft and ready-for-review. Only meaningful
    /// where [`Self::supports_draft_pull_requests`] is true.
    async fn set_pull_request_draft(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _draft: bool,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("draft pull requests are not supported by this hosting provider")
    }

    /// Combine the pull request into its target branch using the host's API.
    async fn merge_pull_request(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _method: PullRequestMergeMethod,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("merging pull requests is not supported by this hosting provider")
    }

    /// Submit a review with the given verdict, optionally accompanied by a
    /// summary body. Hosts that don't model reviews (e.g. unauthenticated
    /// clients) return an error here so the UI can render a clear toast.
    async fn submit_review(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _verdict: PullRequestReviewVerdict,
        _body: Option<SharedString>,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("submitting reviews is not supported by this hosting provider")
    }

    /// Retract the authenticated user's own review of `verdict` on a PR: remove an
    /// approval or a changes-requested review so it no longer counts. Called when
    /// the user clicks the button for a verdict they've already submitted, to make
    /// those buttons toggle. Hosts that don't model this report "not supported".
    async fn remove_review(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _verdict: PullRequestReviewVerdict,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("removing reviews is not supported by this hosting provider")
    }

    /// Post a reply to an existing inline review comment. `in_reply_to` is the
    /// id of the parent `PullRequestReviewComment`. Hosts that don't model
    /// threaded review replies report "not supported".
    async fn post_review_comment(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _in_reply_to: u64,
        _body: SharedString,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("posting review comments is not supported by this hosting provider")
    }

    /// Create a NEW top-level inline review comment on a diff line (as opposed to
    /// `post_review_comment`, which replies to an existing thread). Hosts without
    /// inline review comments report "not supported".
    async fn create_review_comment(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _comment: NewReviewComment,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        anyhow::bail!("creating review comments is not supported by this hosting provider")
    }

    /// The authenticated user's own latest review verdict on a single PR, or
    /// `None` if they haven't reviewed it. Lighter than `get_pull_request`: used
    /// to tint already-reviewed rows in the PR list. Hosts that can't report it
    /// return `Ok(None)`.
    async fn pull_request_review_state(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<PullRequestReviewVerdict>> {
        Ok(None)
    }

    /// All reviewers on a single PR and their latest verdicts. Lighter than
    /// `get_pull_request`: used to decorate PR list rows. `verdict: None` is a
    /// requested reviewer who has not reviewed yet. Hosts that cannot report
    /// reviewers return an empty vec; without auth, `is_me` is false everywhere.
    async fn pull_request_reviewers(
        &self,
        _remote: &ParsedGitRemote,
        _number: u32,
        _auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Vec<PullRequestReviewer>> {
        Ok(Vec::new())
    }
}

/// Which side of a diff an inline review comment anchors to. `Right` is the
/// post-image (added / context lines); `Left` is the pre-image (deleted lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffCommentSide {
    Right,
    Left,
}

/// A new top-level inline review comment, as passed to
/// [`GitHostingProvider::create_review_comment`].
#[derive(Debug, Clone)]
pub struct NewReviewComment {
    /// The head commit the comment anchors to. Required by GitHub, ignored by
    /// hosts that anchor by line alone.
    pub commit_id: SharedString,
    pub path: SharedString,
    /// 1-based line number on `side` of the diff for `path`.
    pub line: u32,
    pub side: DiffCommentSide,
    pub body: SharedString,
}

#[derive(Default, Deref, DerefMut)]
struct GlobalGitHostingProviderRegistry(Arc<GitHostingProviderRegistry>);

impl Global for GlobalGitHostingProviderRegistry {}

#[derive(Default)]
struct GitHostingProviderRegistryState {
    default_providers: Vec<Arc<dyn GitHostingProvider + Send + Sync + 'static>>,
    setting_providers: Vec<Arc<dyn GitHostingProvider + Send + Sync + 'static>>,
}

#[derive(Default)]
pub struct GitHostingProviderRegistry {
    state: RwLock<GitHostingProviderRegistryState>,
}

impl GitHostingProviderRegistry {
    /// Returns the global [`GitHostingProviderRegistry`].
    #[track_caller]
    pub fn global(cx: &App) -> Arc<Self> {
        cx.global::<GlobalGitHostingProviderRegistry>().0.clone()
    }

    /// Returns the global [`GitHostingProviderRegistry`], if one is set.
    pub fn try_global(cx: &App) -> Option<Arc<Self>> {
        cx.try_global::<GlobalGitHostingProviderRegistry>()
            .map(|registry| registry.0.clone())
    }

    /// Returns the global [`GitHostingProviderRegistry`].
    ///
    /// Inserts a default [`GitHostingProviderRegistry`] if one does not yet exist.
    pub fn default_global(cx: &mut App) -> Arc<Self> {
        cx.default_global::<GlobalGitHostingProviderRegistry>()
            .0
            .clone()
    }

    /// Sets the global [`GitHostingProviderRegistry`].
    pub fn set_global(registry: Arc<GitHostingProviderRegistry>, cx: &mut App) {
        cx.set_global(GlobalGitHostingProviderRegistry(registry));
    }

    /// Returns a new [`GitHostingProviderRegistry`].
    pub fn new() -> Self {
        Self {
            state: RwLock::new(GitHostingProviderRegistryState {
                setting_providers: Vec::default(),
                default_providers: Vec::default(),
            }),
        }
    }

    /// Returns the list of all [`GitHostingProvider`]s in the registry.
    pub fn list_hosting_providers(
        &self,
    ) -> Vec<Arc<dyn GitHostingProvider + Send + Sync + 'static>> {
        let state = self.state.read();
        state
            .default_providers
            .iter()
            .cloned()
            .chain(state.setting_providers.iter().cloned())
            .collect()
    }

    pub fn set_setting_providers(
        &self,
        providers: impl IntoIterator<Item = Arc<dyn GitHostingProvider + Send + Sync + 'static>>,
    ) {
        let mut state = self.state.write();
        state.setting_providers.clear();
        state.setting_providers.extend(providers);
    }

    /// Adds the provided [`GitHostingProvider`] to the registry.
    pub fn register_hosting_provider(
        &self,
        provider: Arc<dyn GitHostingProvider + Send + Sync + 'static>,
    ) {
        self.state.write().default_providers.push(provider);
    }
}

#[derive(Debug, PartialEq)]
pub struct ParsedGitRemote {
    pub owner: Arc<str>,
    pub repo: Arc<str>,
}

pub fn parse_git_remote_url(
    provider_registry: Arc<GitHostingProviderRegistry>,
    url: &str,
) -> Option<(
    Arc<dyn GitHostingProvider + Send + Sync + 'static>,
    ParsedGitRemote,
)> {
    provider_registry
        .list_hosting_providers()
        .into_iter()
        .find_map(|provider| {
            provider
                .parse_remote_url(url)
                .map(|parsed_remote| (provider, parsed_remote))
        })
}
