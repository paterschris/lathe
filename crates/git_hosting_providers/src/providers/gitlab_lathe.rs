//! GitLab merge-request support for the pull-request panel.
//!
//! GitLab calls them merge requests and addresses them by `iid` (the per-project
//! number users see) rather than the global `id`; every endpoint here uses the
//! `iid`, which is what [`git::PullRequestSummary::number`] carries.

use super::*;
#[path = "gitlab_lathe/models.rs"]
mod models;
pub(super) use models::*;

/// GitLab's REST API lives under `/api/v4` on the instance itself, for both
/// gitlab.com and self-managed deployments, so one shape covers every host.
pub(super) fn gitlab_api_base(base_url: &Url) -> Result<String> {
    let origin = crate::api_origin(base_url).context("GitLab base URL has no host")?;
    Ok(format!("{origin}/api/v4"))
}

/// GitLab addresses a repository by a single URL-encoded `owner/repo` path.
pub(super) fn gitlab_project_id(remote: &ParsedGitRemote) -> String {
    encode(&format!("{}/{}", remote.owner, remote.repo)).into_owned()
}

#[derive(Clone, Copy)]
pub(super) enum GitlabMethod {
    Get,
    Post,
    Put,
}

pub(super) fn gitlab_auth_header(auth: &Option<GitHostAuth>) -> Option<String> {
    match auth {
        Some(GitHostAuth::Bearer(token)) => Some(format!("Bearer {token}")),
        // GitLab has no Basic-auth API path; a Basic credential cannot be used.
        Some(GitHostAuth::Basic { .. }) => None,
        None => None,
    }
}

pub(super) fn gitlab_request(
    method: GitlabMethod,
    url: &str,
    auth: &Option<GitHostAuth>,
    json_body: Option<Vec<u8>>,
) -> Result<Request<AsyncBody>> {
    let builder = match method {
        GitlabMethod::Get => Request::get(url),
        GitlabMethod::Post => Request::post(url),
        GitlabMethod::Put => Request::put(url),
    };
    let mut builder = builder
        .header("Accept", "application/json")
        .header("User-Agent", "Lathe")
        .follow_redirects(http_client::RedirectPolicy::FollowAll);
    if let Some(value) = gitlab_auth_header(auth) {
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

pub(super) async fn gitlab_send(
    client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
    host: &str,
    context: &str,
) -> Result<Vec<u8>> {
    let mut response = client
        .send(request)
        .await
        .with_context(|| format!("error while {context}"))?;
    let mut bytes = Vec::new();
    response.body_mut().read_to_end(&mut bytes).await?;
    // A revoked or expired token is reported as 401 both directly and, for some
    // endpoints, as 403 with an explicit message; surface the recoverable case
    // so the UI can offer a targeted reconnect.
    let status = response.status().as_u16();
    if status == 401 {
        return Err(PullRequestAuthError {
            host: host.to_string().into(),
        }
        .into());
    }
    if !response.status().is_success() {
        let text = String::from_utf8_lossy(&bytes);
        bail!("{context} failed ({status}): {text:?}");
    }
    Ok(bytes)
}

/// Fetches a paginated GitLab collection, following the `X-Next-Page` header
/// until `max_items` are collected or the pages run out.
pub(super) async fn gitlab_get_paginated<T: serde::de::DeserializeOwned>(
    client: &Arc<dyn HttpClient>,
    base_url: &str,
    auth: &Option<GitHostAuth>,
    host: &str,
    context: &str,
    max_items: usize,
) -> Result<Vec<T>> {
    let mut collected: Vec<T> = Vec::new();
    let mut page = 1u32;
    loop {
        let separator = if base_url.contains('?') { '&' } else { '?' };
        let url = format!("{base_url}{separator}per_page=100&page={page}");
        let request = gitlab_request(GitlabMethod::Get, &url, auth, None)?;
        let bytes = gitlab_send(client, request, host, context).await?;
        let batch: Vec<T> = serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing response while {context}"))?;
        let batch_len = batch.len();
        collected.extend(batch);
        if batch_len < 100 || collected.len() >= max_items {
            break;
        }
        page += 1;
    }
    collected.truncate(max_items);
    Ok(collected)
}

impl Gitlab {
    pub(super) fn api_base(&self) -> Result<String> {
        gitlab_api_base(&self.base_url)
    }

    pub(super) fn api_host(&self) -> String {
        self.base_url.host_str().unwrap_or("gitlab.com").to_string()
    }

    /// The username the supplied credential authenticates as, used both to
    /// resolve the "mine" filters and to label the connected account.
    pub(super) async fn fetch_authenticated_username(
        &self,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        if gitlab_auth_header(auth).is_none() {
            return Ok(None);
        }
        let api = self.api_base()?;
        let request = gitlab_request(GitlabMethod::Get, &format!("{api}/user"), auth, None)?;
        let bytes = gitlab_send(
            http_client,
            request,
            &self.api_host(),
            "fetching authenticated GitLab user",
        )
        .await?;
        let user: GitlabUser =
            serde_json::from_slice(&bytes).context("parsing authenticated GitLab user")?;
        Ok(Some(user.username.into()))
    }

    /// The approval state of a merge request, which GitLab models separately
    /// from its notes rather than as a review object.
    pub(super) async fn fetch_approvals(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<GitlabApprovals> {
        let api = self.api_base()?;
        let project = gitlab_project_id(remote);
        let url = format!("{api}/projects/{project}/merge_requests/{number}/approvals");
        let request = gitlab_request(GitlabMethod::Get, &url, auth, None)?;
        let bytes = gitlab_send(
            http_client,
            request,
            &self.api_host(),
            "fetching GitLab merge request approvals",
        )
        .await?;
        serde_json::from_slice(&bytes).context("parsing GitLab merge request approvals")
    }

    /// Builds the reviewer roll-up from GitLab's two separate sources: the
    /// assigned `reviewers` on the merge request, and the `approved_by` list on
    /// the approvals endpoint. A reviewer who has approved gets an `Approve`
    /// verdict; one who is merely assigned is pending.
    pub(super) async fn fetch_reviewers(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Vec<PullRequestReviewer>> {
        let api = self.api_base()?;
        let project = gitlab_project_id(remote);
        let url = format!("{api}/projects/{project}/merge_requests/{number}");
        let request = gitlab_request(GitlabMethod::Get, &url, auth, None)?;
        let bytes = gitlab_send(
            http_client,
            request,
            &self.api_host(),
            "fetching GitLab merge request",
        )
        .await?;
        let merge_request: GitlabMergeRequest =
            serde_json::from_slice(&bytes).context("parsing GitLab merge request")?;
        let approvals = self
            .fetch_approvals(remote, number, auth, http_client)
            .await
            .unwrap_or_default();
        let viewer = self
            .fetch_authenticated_username(auth, http_client)
            .await
            .unwrap_or_default();

        let approved: Vec<String> = approvals
            .approved_by
            .iter()
            .filter_map(|entry| entry.user.as_ref().map(|user| user.username.clone()))
            .collect();

        let mut reviewers: Vec<PullRequestReviewer> = Vec::new();
        let mut push = |username: &str, verdict: Option<PullRequestReviewVerdict>| {
            if reviewers
                .iter()
                .any(|existing| existing.login.as_ref() == username)
            {
                return;
            }
            reviewers.push(PullRequestReviewer {
                login: username.to_string().into(),
                verdict,
                is_me: viewer
                    .as_ref()
                    .is_some_and(|me| me.as_ref().eq_ignore_ascii_case(username)),
            });
        };
        for username in &approved {
            push(username, Some(PullRequestReviewVerdict::Approve));
        }
        for reviewer in &merge_request.reviewers {
            push(&reviewer.username, None);
        }
        Ok(reviewers)
    }

    /// Sets a merge request's `state_event`, which is how GitLab models both
    /// closing and reopening.
    pub(super) async fn set_merge_request_state_event(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        state_event: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<()> {
        let api = self.api_base()?;
        let project = gitlab_project_id(remote);
        let url = format!("{api}/projects/{project}/merge_requests/{number}");
        let payload = serde_json::json!({ "state_event": state_event });
        let request = gitlab_request(
            GitlabMethod::Put,
            &url,
            auth,
            Some(serde_json::to_vec(&payload)?),
        )?;
        gitlab_send(
            http_client,
            request,
            &self.api_host(),
            "updating GitLab merge request state",
        )
        .await?;
        Ok(())
    }

    /// Resolves reviewer usernames to GitLab account ids.
    pub(super) async fn resolve_reviewer_ids(
        &self,
        reviewers: &[SharedString],
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Vec<u64>> {
        let api = self.api_base()?;
        let mut ids = Vec::new();
        for reviewer in reviewers {
            let wanted = reviewer.trim();
            if wanted.is_empty() {
                continue;
            }
            let url = format!("{api}/users?username={}", encode(wanted));
            let request = gitlab_request(GitlabMethod::Get, &url, auth, None)?;
            let bytes = gitlab_send(
                http_client,
                request,
                &self.api_host(),
                "looking up GitLab user",
            )
            .await?;
            let users: Vec<GitlabUser> =
                serde_json::from_slice(&bytes).context("parsing GitLab user lookup")?;
            match users.into_iter().find_map(|user| user.id) {
                Some(id) => ids.push(id),
                None => bail!("no GitLab user named '{wanted}'"),
            }
        }
        Ok(ids)
    }

    /// The id of the discussion containing `note_id`. GitLab replies target a
    /// discussion rather than a note, and the review-comment type only carries
    /// note ids, so the mapping is resolved on demand.
    pub(super) async fn find_discussion_for_note(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        note_id: u64,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<String> {
        let api = self.api_base()?;
        let project = gitlab_project_id(remote);
        let url = format!("{api}/projects/{project}/merge_requests/{number}/discussions");
        let discussions: Vec<GitlabDiscussion> = gitlab_get_paginated(
            http_client,
            &url,
            auth,
            &self.api_host(),
            "fetching GitLab merge request discussions",
            500,
        )
        .await?;
        discussions
            .into_iter()
            .find(|discussion| discussion.notes.iter().any(|note| note.id == note_id))
            .map(|discussion| discussion.id)
            .context("could not find the GitLab discussion this comment belongs to")
    }

    /// CI results for a merge request's head commit, from GitLab's pipeline API.
    pub(super) async fn fetch_checks(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<PullRequestChecks>> {
        let api = self.api_base()?;
        let project = gitlab_project_id(remote);
        let url = format!("{api}/projects/{project}/merge_requests/{number}/pipelines");
        let pipelines: Vec<GitlabPipeline> = gitlab_get_paginated(
            http_client,
            &url,
            auth,
            &self.api_host(),
            "fetching GitLab merge request pipelines",
            100,
        )
        .await?;
        // Pipelines come back newest first, and only the latest one describes the
        // current head; older entries are previous pushes.
        let Some(latest) = pipelines.first() else {
            return Ok(None);
        };
        let mut checks = PullRequestChecks {
            succeeded: 0,
            failed: 0,
            pending: 0,
            neutral: 0,
        };
        match latest.status.as_str() {
            "success" => checks.succeeded += 1,
            "failed" => checks.failed += 1,
            "running"
            | "pending"
            | "created"
            | "waiting_for_resource"
            | "preparing"
            | "scheduled" => checks.pending += 1,
            _ => checks.neutral += 1,
        }
        Ok(Some(checks))
    }
}

#[cfg(test)]
#[path = "gitlab_lathe/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "gitlab_lathe/draft_prefix_tests.rs"]
mod draft_prefix_tests;

#[derive(Debug, Deserialize)]
pub(super) struct GitlabMember {
    pub(super) username: String,
    #[serde(default)]
    pub(super) name: Option<String>,
}
