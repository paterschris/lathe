use super::*;

#[path = "bitbucket_lathe/models.rs"]
mod models;
pub(super) use models::*;

/// Matches a Bitbucket `@`-mention token in a comment body, e.g.
/// `@{62f4fec150bd9783f62da8af}`; capture group 1 is the account id.
fn bitbucket_mention_regex() -> &'static Regex {
    static MENTION_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@\{([^}]+)\}").unwrap());
    &MENTION_REGEX
}

/// Reduces a Bitbucket account id / uuid to a comparison key by dropping braces,
/// dashes, and colons and lowercasing, so the differently-formatted ids in a
/// mention token and an account object can be matched.
fn normalize_mention_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Rewrites `@{account_id}` mention tokens to `@DisplayName` using a map built
/// from the thread participants, so comments read the way Bitbucket renders them.
/// Tokens for accounts not in the map are left untouched.
pub(super) fn resolve_bitbucket_mentions(
    body: &str,
    names: &HashMap<String, SharedString>,
) -> String {
    bitbucket_mention_regex()
        .replace_all(body, |captures: &regex::Captures| {
            let key = normalize_mention_key(&captures[1]);
            match names.get(&key) {
                Some(name) => format!("@{name}"),
                None => captures[0].to_string(),
            }
        })
        .into_owned()
}

impl Bitbucket {
    /// Fetch the UUID of the user the supplied credential authenticates as, so
    /// the PR list can be filtered to reviews assigned to them. Requires the
    /// credential to carry the `account` scope.
    /// The display name of the account a credential authenticates as, for
    /// labelling the connected account in menus. Separate from
    /// [`Self::fetch_authenticated_uuid`], which resolves the opaque uuid the
    /// PR-filtering endpoints match on.
    /// Workspace members offered as reviewer choices. Bitbucket reports both a
    /// display name and a nickname, so the picker can lead with the real name.
    pub(super) async fn fetch_workspace_candidates(
        &self,
        remote: &ParsedGitRemote,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Vec<ReviewerCandidate>> {
        let host = self
            .base_url
            .host_str()
            .context("Bitbucket base URL has no host")?;
        let url = format!(
            "https://api.{host}/2.0/workspaces/{workspace}/members?pagelen=100",
            workspace = remote.owner,
        );
        let members: Vec<BitbucketMember> = bitbucket_get_paginated(
            http_client,
            url,
            auth,
            "listing Bitbucket workspace members",
            500,
        )
        .await?;
        let mut candidates: Vec<ReviewerCandidate> = members
            .into_iter()
            .filter_map(|member| {
                let user = member.user?;
                let login = user
                    .nickname
                    .clone()
                    .or_else(|| user.display_name.clone())
                    .unwrap_or_else(|| user.uuid.clone());
                Some(ReviewerCandidate {
                    // Bitbucket addresses accounts by uuid, so hand that back
                    // rather than a name that would need re-resolving.
                    handle: user.uuid.into(),
                    login: login.into(),
                    display_name: user.display_name.map(Into::into),
                })
            })
            .collect();
        candidates.sort_by_key(|candidate| candidate.primary_label().to_lowercase());
        Ok(candidates)
    }

    /// Resolves reviewer logins to Bitbucket account uuids.
    ///
    /// Bitbucket addresses accounts by uuid, not by the nickname a user would
    /// type, and its user lookup endpoint is restricted for privacy. Workspace
    /// membership is the reliable path: list the members and match on nickname,
    /// display name, or a uuid pasted verbatim.
    pub(super) async fn resolve_reviewer_uuids(
        &self,
        remote: &ParsedGitRemote,
        reviewers: &[SharedString],
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Vec<String>> {
        let host = self
            .base_url
            .host_str()
            .context("Bitbucket base URL has no host")?;
        let url = format!(
            "https://api.{host}/2.0/workspaces/{workspace}/members?pagelen=100",
            workspace = remote.owner,
        );
        let members: Vec<BitbucketMember> = bitbucket_get_paginated(
            http_client,
            url,
            auth,
            "listing Bitbucket workspace members",
            500,
        )
        .await?;

        let mut resolved = Vec::new();
        for reviewer in reviewers {
            let wanted = reviewer.trim();
            if wanted.is_empty() {
                continue;
            }
            // A uuid pasted directly needs no lookup, which also gives users an
            // escape hatch when a display name is ambiguous.
            if wanted.starts_with('{') && wanted.ends_with('}') {
                resolved.push(wanted.to_string());
                continue;
            }
            let matched = members.iter().find_map(|member| {
                let user = member.user.as_ref()?;
                let nickname_matches = user
                    .nickname
                    .as_deref()
                    .is_some_and(|nickname| nickname.eq_ignore_ascii_case(wanted));
                let display_matches = user
                    .display_name
                    .as_deref()
                    .is_some_and(|display| display.eq_ignore_ascii_case(wanted));
                (nickname_matches || display_matches).then(|| user.uuid.clone())
            });
            match matched {
                Some(uuid) => resolved.push(uuid),
                None => bail!(
                    "no member of the {} workspace matches '{wanted}'",
                    remote.owner
                ),
            }
        }
        Ok(resolved)
    }

    /// CI results for a commit, from Bitbucket's build-status API. Pipelines and
    /// third-party CI both publish here, so one call covers both.
    pub(super) async fn fetch_checks(
        &self,
        remote: &ParsedGitRemote,
        sha: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<PullRequestChecks>> {
        let api_base = bitbucket_cloud_api_base(&self.base_url, remote)?;
        let url = format!("{api_base}/commit/{sha}/statuses?pagelen=100");
        let statuses: Vec<BitbucketBuildStatus> = bitbucket_get_paginated(
            http_client,
            url,
            auth,
            "fetching Bitbucket build statuses",
            200,
        )
        .await?;
        let mut checks = PullRequestChecks {
            succeeded: 0,
            failed: 0,
            pending: 0,
            neutral: 0,
        };
        for status in statuses {
            match status.state.as_deref() {
                Some("SUCCESSFUL") => checks.succeeded += 1,
                Some("FAILED") => checks.failed += 1,
                Some("INPROGRESS") => checks.pending += 1,
                // `STOPPED` is a cancelled build: not a pass, not a failure.
                _ => checks.neutral += 1,
            }
        }
        Ok((!checks.is_empty()).then_some(checks))
    }

    pub(super) async fn fetch_authenticated_login(
        &self,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        let host = self
            .base_url
            .host_str()
            .context("Bitbucket base URL has no host")?;
        let url = format!("https://api.{host}/2.0/user");
        let request = bitbucket_request(BitbucketMethod::Get, &url, auth, None)?;
        let bytes = bitbucket_send(
            http_client,
            request,
            "fetching authenticated Bitbucket user",
        )
        .await?;
        let user: AuthenticatedBitbucketUser =
            serde_json::from_slice(&bytes).context("parsing authenticated Bitbucket user")?;
        Ok(user.nickname.or(user.display_name).map(SharedString::from))
    }

    pub(super) async fn fetch_authenticated_uuid(
        &self,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        let host = self
            .base_url
            .host_str()
            .context("Bitbucket base URL has no host")?;
        let url = format!("https://api.{host}/2.0/user");
        let request = bitbucket_request(BitbucketMethod::Get, &url, auth, None)?;
        let bytes = bitbucket_send(
            http_client,
            request,
            "fetching authenticated Bitbucket user",
        )
        .await?;
        let user: AuthenticatedBitbucketUser =
            serde_json::from_slice(&bytes).context("parsing authenticated Bitbucket user")?;
        Ok(user.uuid.map(SharedString::from))
    }

    pub(super) async fn remove_review_with_verdict(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        verdict: PullRequestReviewVerdict,
        auth: Option<GitHostAuth>,
        http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        if self.is_self_hosted() {
            bail!("pull request operations are only supported on Bitbucket Cloud");
        }
        let api_base = bitbucket_cloud_api_base(&self.base_url, remote)?;
        // Bitbucket Cloud redacts a verdict with a DELETE on the same endpoint
        // that adds it, mirroring `submit_review`'s POST.
        let url = match verdict {
            PullRequestReviewVerdict::Approve => {
                format!("{api_base}/pullrequests/{number}/approve")
            }
            PullRequestReviewVerdict::RequestChanges => {
                format!("{api_base}/pullrequests/{number}/request-changes")
            }
            PullRequestReviewVerdict::Comment => {
                bail!("Bitbucket has no comment-only review to remove");
            }
        };
        let request = bitbucket_request(BitbucketMethod::Delete, &url, &auth, None)?;
        bitbucket_send(&http_client, request, "removing Bitbucket review").await?;
        Ok(())
    }
}

pub(super) enum BitbucketMethod {
    Get,
    Post,
    Put,
    Delete,
}

pub(super) fn bitbucket_cloud_api_base(base_url: &Url, remote: &ParsedGitRemote) -> Result<String> {
    let host = base_url
        .host_str()
        .context("Bitbucket base URL has no host")?;
    Ok(format!(
        "https://api.{host}/2.0/repositories/{owner}/{repo}",
        owner = remote.owner,
        repo = remote.repo,
    ))
}

/// Builds the `Authorization` header for a Bitbucket Cloud request. App
/// Passwords and Atlassian API tokens both authenticate via HTTP Basic; OAuth
/// access tokens use Bearer.
pub(super) fn bitbucket_auth_header(auth: &Option<GitHostAuth>) -> Option<String> {
    match auth {
        Some(GitHostAuth::Basic { username, secret }) => {
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{username}:{secret}"));
            Some(format!("Basic {encoded}"))
        }
        Some(GitHostAuth::Bearer(token)) => Some(format!("Bearer {token}")),
        None => None,
    }
}

pub(super) fn bitbucket_request(
    method: BitbucketMethod,
    url: &str,
    auth: &Option<GitHostAuth>,
    json_body: Option<Vec<u8>>,
) -> Result<Request<AsyncBody>> {
    let builder = match method {
        BitbucketMethod::Get => Request::get(url),
        BitbucketMethod::Post => Request::post(url),
        BitbucketMethod::Put => Request::put(url),
        BitbucketMethod::Delete => Request::delete(url),
    };
    let mut builder = builder
        .header("Accept", "application/json")
        .header("User-Agent", "Lathe")
        .follow_redirects(http_client::RedirectPolicy::FollowAll);
    if let Some(value) = bitbucket_auth_header(auth) {
        builder = builder.header("Authorization", value);
    }
    let request = match json_body {
        Some(body) => builder
            .header("Content-Type", "application/json")
            .body(AsyncBody::from(body))?,
        None => builder.body(AsyncBody::default())?,
    };
    Ok(request)
}

pub(super) async fn bitbucket_send(
    client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
    context: &str,
) -> Result<Vec<u8>> {
    let mut response = client
        .send(request)
        .await
        .with_context(|| format!("error while {context}"))?;
    let mut bytes = Vec::new();
    response.body_mut().read_to_end(&mut bytes).await?;
    if response.status().as_u16() == 401 {
        return Err(PullRequestAuthError {
            host: "bitbucket.org".into(),
        }
        .into());
    }
    if !response.status().is_success() {
        let text = String::from_utf8_lossy(&bytes);
        bail!(
            "{context} failed ({}): {text:?}",
            response.status().as_u16()
        );
    }
    Ok(bytes)
}

/// Sends a request and returns its status alongside the body, for callers that
/// treat some failure statuses as answers rather than errors.
pub(super) async fn bitbucket_send_with_status(
    client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
    context: &str,
) -> Result<(u16, Vec<u8>)> {
    let mut response = client
        .send(request)
        .await
        .with_context(|| format!("error while {context}"))?;
    let mut bytes = Vec::new();
    response.body_mut().read_to_end(&mut bytes).await?;
    Ok((response.status().as_u16(), bytes))
}

#[derive(Deserialize)]
pub(super) struct BitbucketRepositoryPermissions {
    #[serde(default)]
    values: Vec<BitbucketRepositoryPermission>,
}

#[derive(Deserialize)]
struct BitbucketRepositoryPermission {
    #[serde(default)]
    permission: String,
}

impl BitbucketRepositoryPermissions {
    /// The strongest permission the account holds, or `None` when the
    /// repository has no explicit permission entry for it.
    pub(super) fn access(&self) -> Option<RepositoryAccess> {
        self.values
            .iter()
            .filter_map(|value| match value.permission.as_str() {
                "admin" | "write" => Some(RepositoryAccess::Write),
                "read" => Some(RepositoryAccess::Read),
                _ => None,
            })
            .max()
    }
}

/// Fetches a Bitbucket Cloud paginated collection, following `next` links until
/// `max_items` are collected or the pages run out.
pub(super) async fn bitbucket_get_paginated<T: DeserializeOwned>(
    client: &Arc<dyn HttpClient>,
    first_url: String,
    auth: &Option<GitHostAuth>,
    context: &str,
    max_items: usize,
) -> Result<Vec<T>> {
    #[derive(Deserialize)]
    struct Page<T> {
        #[serde(default = "Vec::new")]
        values: Vec<T>,
        #[serde(default)]
        next: Option<String>,
    }

    let mut items = Vec::new();
    let mut next = Some(first_url);
    while let Some(url) = next {
        let request = bitbucket_request(BitbucketMethod::Get, &url, auth, None)?;
        let bytes = bitbucket_send(client, request, context).await?;
        let page: Page<T> =
            serde_json::from_slice(&bytes).with_context(|| format!("parsing {context}"))?;
        items.extend(page.values);
        if items.len() >= max_items {
            break;
        }
        next = page.next;
    }
    Ok(items)
}

/// Maps a [`PullRequestListFilter`] to Bitbucket's repeatable `state` query
/// values. Bitbucket defaults to OPEN only, so an absent filter must list every
/// state explicitly.
pub(super) fn bitbucket_states(filter: &PullRequestListFilter) -> Vec<&'static str> {
    match &filter.states {
        None => vec!["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
        Some(states) => {
            let mut result = Vec::new();
            for state in states {
                match state {
                    PullRequestState::Open => result.push("OPEN"),
                    PullRequestState::Merged => result.push("MERGED"),
                    PullRequestState::Closed => {
                        result.push("DECLINED");
                        result.push("SUPERSEDED");
                    }
                }
            }
            result
        }
    }
}

#[cfg(test)]
#[path = "bitbucket_lathe/tests.rs"]
mod tests;
