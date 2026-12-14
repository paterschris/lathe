//! Finding a workspace's repositories, connecting to their hosts and listing their pull requests.

use super::*;

/// A repository of an open workspace, captured on the main thread for a
/// background load.
pub(super) struct RepoTarget {
    pub(super) repo_id: String,
    pub(super) name: String,
    pub(super) candidates: Vec<String>,
    /// Picks the account among several connected to the same host.
    pub(super) workspace: EntityId,
}

pub(super) fn workspace_repos(workspace_id: &str, cx: &App) -> Result<Vec<RepoTarget>, ErrorBody> {
    let workspace = open_workspace(workspace_id, cx).ok_or_else(|| {
        ErrorBody::new(
            ErrorCode::WorkspaceNotOpen,
            "Open this project in Lathe to see its pull requests.",
        )
    })?;
    let workspace_entity = workspace.entity_id();
    let project = workspace.read(cx).project().read(cx);
    Ok(pull_request_repositories(project, cx)
        .into_iter()
        .map(|entry| {
            let repository = entry.repository.read(cx);
            RepoTarget {
                repo_id: repo_id(entry.identity.as_deref(), &entry.repository, cx),
                name: entry.label.to_string(),
                candidates: remote_candidates(repository),
                workspace: workspace_entity,
            }
        })
        .collect())
}

pub(super) fn find_repo(
    workspace_id: &str,
    repo_id: &str,
    cx: &App,
) -> Result<RepoTarget, ErrorBody> {
    workspace_repos(workspace_id, cx)?
        .into_iter()
        .find(|repo| repo.repo_id == repo_id)
        .ok_or_else(repo_not_found)
}

pub(super) fn repo_not_found() -> ErrorBody {
    ErrorBody::new(
        ErrorCode::RepoNotFound,
        "That repository isn't open in Lathe any more.",
    )
}

/// Stable while the repository stays where it is, so a list loaded before a
/// Lathe restart still opens. Linked worktrees share their checkout's id.
fn repo_id(
    identity: Option<&std::path::Path>,
    repository: &Entity<Repository>,
    cx: &App,
) -> String {
    let path = match identity {
        Some(identity) => identity.to_path_buf(),
        None => repository
            .read(cx)
            .snapshot()
            .work_directory_abs_path
            .to_path_buf(),
    };
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    encode_url_safe(&hasher.finalize()[..12])
}

pub(super) async fn list_repo(
    repo: RepoTarget,
    registry: Option<&Arc<GitHostingProviderRegistry>>,
    filter: PullRequestFilter,
    reviewing: bool,
    page: u32,
    http_client: &Arc<dyn HttpClient>,
    cx: &mut AsyncApp,
) -> PullRequestRepo {
    let states = match filter {
        PullRequestFilter::Open => Some(vec![git::PullRequestState::Open]),
        PullRequestFilter::Closed => Some(vec![git::PullRequestState::Closed]),
        PullRequestFilter::Merged => Some(vec![git::PullRequestState::Merged]),
        PullRequestFilter::All => None,
    };
    let mut listed = PullRequestRepo {
        repo_id: repo.repo_id,
        name: repo.name,
        host: None,
        status: RepoStatus::Loaded,
        message: None,
        authored: Vec::new(),
        others: Vec::new(),
        page,
        may_have_more: false,
    };
    if repo.candidates.is_empty() {
        listed.status = RepoStatus::NoHost;
        listed.message = Some(
            "This repository has no origin or upstream remote, so there is no host to ask.".into(),
        );
        return listed;
    }
    let Some(registry) = registry else {
        listed.status = RepoStatus::Failed;
        listed.message = Some(NO_HOSTS.into());
        return listed;
    };
    let result = load_pull_requests(
        repo.candidates,
        registry.clone(),
        states,
        reviewing,
        page,
        http_client.clone(),
        repo.workspace,
        cx,
    )
    .await;
    match result {
        Ok(LoadOutcome::Loaded {
            provider,
            remote,
            loaded,
        }) => {
            listed.host = Some(provider.name());
            listed.authored = loaded.authored.iter().map(summary).collect();
            listed.others = loaded.others.iter().map(summary).collect();
            listed.may_have_more = loaded.may_have_more;
            let numbers = listed
                .authored
                .iter()
                .chain(&listed.others)
                .map(|pull| pull.number)
                .collect();
            let mut reviewers = fetch_reviewers(
                provider,
                remote,
                repo.workspace,
                numbers,
                http_client.clone(),
                cx,
            )
            .await;
            for pull in listed.authored.iter_mut().chain(listed.others.iter_mut()) {
                pull.reviewers = reviewers.remove(&pull.number);
            }
        }
        Ok(LoadOutcome::NoHost { reason, .. }) => {
            listed.status = RepoStatus::NoHost;
            listed.message = Some(reason.to_string());
        }
        Err(error) => match error.downcast_ref::<git::PullRequestAuthError>() {
            Some(auth_error) => {
                listed.status = RepoStatus::AuthExpired;
                listed.message = Some(expired_message(&auth_error.host));
            }
            None => {
                log::warn!("companion: listing pull requests failed: {error:#}");
                listed.status = RepoStatus::Failed;
                listed.message = Some(failure_summary(&error).to_string());
            }
        },
    }
    listed
}

/// Reviewers for each pull request in a list, like the panel's row badges.
async fn fetch_reviewers(
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: ParsedGitRemote,
    workspace: EntityId,
    numbers: Vec<u32>,
    http_client: Arc<dyn HttpClient>,
    cx: &mut AsyncApp,
) -> HashMap<u32, Vec<PullRequestReviewer>> {
    if numbers.is_empty() {
        return HashMap::default();
    }
    let auth = git::git_host_credentials::auth_for_repository(
        cx,
        Some(workspace),
        provider.clone(),
        &remote,
        http_client.clone(),
    )
    .await
    .ok()
    .flatten();
    collect_reviewers(
        provider,
        remote,
        auth,
        numbers,
        http_client,
        cx.background_executor().clone(),
        REVIEWER_TIME_LIMIT,
    )
    .await
}

/// Best effort under `limit`: requests go out a few at a time, and any pull
/// request the host hasn't answered for by then is left out.
pub(super) async fn collect_reviewers(
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: ParsedGitRemote,
    auth: Option<GitHostAuth>,
    numbers: Vec<u32>,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    limit: Duration,
) -> HashMap<u32, Vec<PullRequestReviewer>> {
    let mut found = HashMap::default();
    let deadline = executor.now() + limit;
    for chunk in numbers.chunks(REVIEWER_BATCH) {
        let now = executor.now();
        if now >= deadline {
            break;
        }
        let requests = futures::future::join_all(chunk.iter().map(|&number| {
            let provider = provider.clone();
            let remote = ParsedGitRemote {
                owner: remote.owner.clone(),
                repo: remote.repo.clone(),
            };
            let auth = auth.clone();
            let http_client = http_client.clone();
            async move {
                let reviewers = provider
                    .pull_request_reviewers(&remote, number, auth, http_client)
                    .await;
                (number, reviewers)
            }
        }));
        let results = futures::select_biased! {
            results = requests.fuse() => results,
            _ = executor.timer(deadline - now).fuse() => break,
        };
        for (number, reviewers) in results {
            if let Some(reviewers) = reviewers.log_err() {
                found.insert(number, reviewers.iter().map(reviewer).collect());
            }
        }
    }
    found
}

pub(super) fn reviewer(reviewer: &git::PullRequestReviewer) -> PullRequestReviewer {
    PullRequestReviewer {
        login: reviewer.login.to_string(),
        verdict: reviewer.verdict.map(verdict),
        is_me: reviewer.is_me,
    }
}

/// Splits a list into parts that each fit in a frame. A repository too large
/// for a frame on its own still goes, alone; a page of summaries never is.
pub(super) fn list_parts(
    workspace_id: &str,
    filter: PullRequestFilter,
    reviewing: bool,
    repos: Vec<PullRequestRepo>,
) -> Vec<DesktopMessage> {
    let budget = frame_budget();
    let mut parts: Vec<Vec<PullRequestRepo>> = vec![Vec::new()];
    let mut used = 0;
    for repo in repos {
        let size = json_size(&repo);
        if used + size > budget && parts.last().is_some_and(|part| !part.is_empty()) {
            parts.push(Vec::new());
            used = 0;
        }
        used += size;
        if let Some(part) = parts.last_mut() {
            part.push(repo);
        }
    }
    let count = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(part, repos)| DesktopMessage::PullRequests {
            workspace_id: workspace_id.to_string(),
            filter,
            reviewing,
            part: part as u32,
            last: part + 1 == count,
            repos,
        })
        .collect()
}

/// The host, remote and account to use for a repository: its first remote on
/// a known host with an account connected in Lathe, like the panel.
pub(super) struct Host {
    pub(super) provider: Arc<dyn GitHostingProvider + Send + Sync>,
    pub(super) remote: ParsedGitRemote,
    pub(super) auth: Option<GitHostAuth>,
}

pub(super) async fn connect(
    repo: &RepoTarget,
    registry: Option<&Arc<GitHostingProviderRegistry>>,
    http_client: &Arc<dyn HttpClient>,
    cx: &mut AsyncApp,
) -> Result<Host, ErrorBody> {
    let Some(registry) = registry else {
        return Err(ErrorBody::new(ErrorCode::HostError, NO_HOSTS));
    };
    let mut unconnected = None;
    for remote_url in &repo.candidates {
        let Some((provider, remote)) = git::parse_git_remote_url(registry.clone(), remote_url)
        else {
            continue;
        };
        let auth = git::git_host_credentials::auth_for_repository(
            cx,
            Some(repo.workspace),
            provider.clone(),
            &remote,
            http_client.clone(),
        )
        .await
        .ok()
        .flatten();
        if auth.is_none() {
            unconnected.get_or_insert(provider.name());
            continue;
        }
        return Ok(Host {
            provider,
            remote,
            auth,
        });
    }
    Err(ErrorBody::new(
        ErrorCode::HostError,
        match unconnected {
            Some(host) => format!("Connect {host} in Lathe's account menu first."),
            None => "This repository's remote doesn't match any host Lathe knows.".to_string(),
        },
    ))
}

pub(super) fn host_error(error: anyhow::Error) -> ErrorBody {
    if let Some(auth_error) = error.downcast_ref::<git::PullRequestAuthError>() {
        return ErrorBody::new(ErrorCode::HostError, expired_message(&auth_error.host));
    }
    log::warn!("companion: pull request request failed: {error:#}");
    let mut message = format!("{error:#}");
    if message.chars().count() > MAX_ERROR_CHARS {
        message = message.chars().take(MAX_ERROR_CHARS).collect::<String>() + "...";
    }
    ErrorBody::new(ErrorCode::HostError, message)
}
