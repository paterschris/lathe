use super::*;

#[path = "github_lathe/api.rs"]
mod api;
#[path = "github_lathe/models.rs"]
mod models;
pub(super) use api::*;
pub(super) use models::*;

impl Github {
    /// Base URL for REST API calls, which differs between deployments:
    /// github.com serves its API from the dedicated `api.github.com` host, while
    /// GitHub Enterprise Server serves it from `/api/v3` on the instance itself.
    pub(super) fn api_base(&self) -> Result<String> {
        let origin = crate::api_origin(&self.base_url).context("GitHub base URL has no host")?;
        Ok(if self.base_url.host_str() == Some("github.com") {
            "https://api.github.com".to_string()
        } else {
            format!("{origin}/api/v3")
        })
    }

    /// Fetch the login of the user the supplied credential authenticates as, so
    /// the PR list can be filtered down to review requests addressed to them.
    pub(super) async fn fetch_authenticated_login(
        &self,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<SharedString>> {
        let api = self.api_base()?;
        let url = format!("{api}/user");
        let request = github_request(
            GithubMethod::Get,
            &url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "fetching authenticated GitHub user").await?;
        let user: AuthenticatedGithubUser =
            serde_json::from_slice(&bytes).context("parsing authenticated GitHub user")?;
        Ok(Some(user.login.into()))
    }

    /// Numbers of the PRs among `candidates` where `login`'s latest review
    /// approved or requested changes. GitHub removes a reviewer from
    /// `requested_reviewers` once they submit, and someone who reviews without
    /// being asked is never there, so the "my reviews" list needs this to keep
    /// showing PRs the viewer has already voted on.
    ///
    /// The search API narrows the candidates to PRs `login` has reviewed at all,
    /// and each hit's reviews are then read to drop comment-only reviews and
    /// verdicts that were dismissed.
    pub(super) async fn fetch_numbers_with_my_verdict(
        &self,
        remote: &ParsedGitRemote,
        login: &str,
        candidates: &HashSet<u32>,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<HashSet<u32>> {
        if candidates.is_empty() {
            return Ok(HashSet::default());
        }
        let api = self.api_base()?;
        let query = format!(
            "repo:{owner}/{repo} is:pr reviewed-by:{login}",
            owner = remote.owner,
            repo = remote.repo,
        );
        let url = format!(
            "{api}/search/issues?q={}&sort=updated&order=desc&per_page=100",
            encode(&query)
        );
        let request = github_request(
            GithubMethod::Get,
            &url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "searching GitHub pull requests").await?;
        let results: GithubSearchResults =
            serde_json::from_slice(&bytes).context("parsing GitHub search results")?;
        let reviewed: Vec<u32> = results
            .items
            .iter()
            .map(|item| item.number)
            .filter(|number| candidates.contains(number))
            .collect();

        let mut numbers = HashSet::default();
        for chunk in reviewed.chunks(8) {
            let fetches = chunk.iter().map(|&number| async move {
                let reviews = self
                    .fetch_reviews(remote, number, auth, http_client)
                    .await?;
                let has_verdict = build_github_reviewers(&reviews, &[], Some(login))
                    .iter()
                    .any(|reviewer| {
                        reviewer.is_me
                            && matches!(
                                reviewer.verdict,
                                Some(
                                    PullRequestReviewVerdict::Approve
                                        | PullRequestReviewVerdict::RequestChanges
                                )
                            )
                    });
                anyhow::Ok((number, has_verdict))
            });
            for (number, has_verdict) in futures::future::join_all(fetches)
                .await
                .into_iter()
                .filter_map(|result| result.log_err())
            {
                if has_verdict {
                    numbers.insert(number);
                }
            }
        }
        Ok(numbers)
    }

    /// Best-effort lookup of the authenticated user's current review verdict on a
    /// PR, so the detail view can reflect what they've already done. Returns
    /// `Ok(None)` when they have no approving or blocking review; the caller logs
    /// and ignores any error, leaving the buttons in their default state.
    /// Sets a pull request's `state`, which is how GitHub models both closing
    /// and reopening.
    pub(super) async fn set_pull_request_state(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        state: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<()> {
        let api = self.api_base()?;
        let url = format!(
            "{api}/repos/{owner}/{repo}/pulls/{number}",
            owner = remote.owner,
            repo = remote.repo,
        );
        let body = serde_json::json!({ "state": state });
        let request = github_request(
            GithubMethod::Patch,
            &url,
            "application/vnd.github+json",
            auth,
            Some(serde_json::to_vec(&body)?),
        )?;
        github_send(http_client, request, "updating GitHub pull request state").await?;
        Ok(())
    }

    /// GraphQL endpoint for this deployment. github.com serves it from
    /// `api.github.com/graphql`; Enterprise Server serves it from `/api/graphql`
    /// on the instance, which is a different path from the `/api/v3` REST base.
    pub(super) fn graphql_url(&self) -> Result<String> {
        let origin = crate::api_origin(&self.base_url).context("GitHub base URL has no host")?;
        Ok(if self.base_url.host_str() == Some("github.com") {
            "https://api.github.com/graphql".to_string()
        } else {
            format!("{origin}/api/graphql")
        })
    }

    /// The pull request's GraphQL node id, which mutations address it by.
    pub(super) async fn fetch_pull_request_node_id(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<String> {
        let api = self.api_base()?;
        let url = format!(
            "{api}/repos/{owner}/{repo}/pulls/{number}",
            owner = remote.owner,
            repo = remote.repo,
        );
        let request = github_request(
            GithubMethod::Get,
            &url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "fetching GitHub pull request").await?;
        let pull_request: GithubNodeId =
            serde_json::from_slice(&bytes).context("parsing GitHub pull request node id")?;
        pull_request
            .node_id
            .context("GitHub pull request did not report a node id")
    }

    /// Runs a GraphQL mutation. Draft transitions have no REST equivalent, so
    /// this is the only path for them.
    pub(super) async fn run_graphql_mutation(
        &self,
        query: &str,
        node_id: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
        context: &str,
    ) -> Result<()> {
        let body = serde_json::json!({
            "query": query,
            "variables": { "id": node_id },
        });
        let request = github_request(
            GithubMethod::Post,
            &self.graphql_url()?,
            "application/json",
            auth,
            Some(serde_json::to_vec(&body)?),
        )?;
        let bytes = github_send(http_client, request, context).await?;
        // GraphQL answers 200 even when the mutation fails, so the errors array
        // is the only signal that anything went wrong.
        let response: GithubGraphqlResponse =
            serde_json::from_slice(&bytes).context("parsing GitHub GraphQL response")?;
        if let Some(error) = response.errors.first() {
            bail!("{context} failed: {}", error.message);
        }
        Ok(())
    }

    /// CI results for a commit, combining the two systems GitHub exposes:
    /// modern check runs (GitHub Actions and most apps) and the legacy commit
    /// status API that older integrations still write to. A repository can use
    /// either or both, so both are counted.
    pub(super) async fn fetch_checks(
        &self,
        remote: &ParsedGitRemote,
        sha: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<PullRequestChecks>> {
        let api = self.api_base()?;
        let mut checks = PullRequestChecks {
            succeeded: 0,
            failed: 0,
            pending: 0,
            neutral: 0,
        };

        let check_runs_url = format!(
            "{api}/repos/{owner}/{repo}/commits/{sha}/check-runs?per_page=100",
            owner = remote.owner,
            repo = remote.repo,
        );
        let request = github_request(
            GithubMethod::Get,
            &check_runs_url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "fetching GitHub check runs").await?;
        let response: GithubCheckRuns =
            serde_json::from_slice(&bytes).context("parsing GitHub check runs")?;
        for run in response.check_runs {
            // A run only has a conclusion once it finishes; until then it is
            // still in flight regardless of what the conclusion field says.
            if run.status != "completed" {
                checks.pending += 1;
                continue;
            }
            match run.conclusion.as_deref() {
                Some("success") => checks.succeeded += 1,
                Some("failure") | Some("timed_out") | Some("startup_failure") => checks.failed += 1,
                // `action_required` is a human gate, not a failure, but it is
                // not a pass either.
                _ => checks.neutral += 1,
            }
        }

        let status_url = format!(
            "{api}/repos/{owner}/{repo}/commits/{sha}/status",
            owner = remote.owner,
            repo = remote.repo,
        );
        let request = github_request(
            GithubMethod::Get,
            &status_url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "fetching GitHub commit status").await?;
        let response: GithubCombinedStatus =
            serde_json::from_slice(&bytes).context("parsing GitHub commit status")?;
        for status in response.statuses {
            match status.state.as_str() {
                "success" => checks.succeeded += 1,
                "failure" | "error" => checks.failed += 1,
                "pending" => checks.pending += 1,
                _ => checks.neutral += 1,
            }
        }

        Ok((!checks.is_empty()).then_some(checks))
    }

    /// Fetch all submitted reviews on a PR. Used to derive both the viewer's own
    /// verdict (list tint) and the full reviewer list (detail panel). Paginated to
    /// 100, which comfortably covers a PR's reviewers.
    pub(super) async fn fetch_reviews(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Vec<GithubReview>> {
        let api = self.api_base()?;
        let url = format!(
            "{api}/repos/{owner}/{repo}/pulls/{number}/reviews?per_page=100",
            owner = remote.owner,
            repo = remote.repo,
        );
        let request = github_request(
            GithubMethod::Get,
            &url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "fetching GitHub reviews").await?;
        serde_json::from_slice(&bytes).context("parsing GitHub reviews")
    }

    /// The merge base of two commits, from the compare endpoint. `per_page=1`
    /// keeps the commit list short; the merge base is reported regardless.
    pub(super) async fn fetch_merge_base(
        &self,
        remote: &ParsedGitRemote,
        base: &str,
        head: &str,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct GithubComparison {
            merge_base_commit: Option<GithubCommitRef>,
        }
        #[derive(Deserialize)]
        struct GithubCommitRef {
            sha: String,
        }
        let api = self.api_base()?;
        let url = format!(
            "{api}/repos/{owner}/{repo}/compare/{base}...{head}?per_page=1",
            owner = remote.owner,
            repo = remote.repo,
        );
        let request = github_request(
            GithubMethod::Get,
            &url,
            "application/vnd.github+json",
            auth,
            None,
        )?;
        let bytes = github_send(http_client, request, "comparing GitHub commits").await?;
        let comparison: GithubComparison =
            serde_json::from_slice(&bytes).context("parsing GitHub commit comparison")?;
        Ok(comparison.merge_base_commit.map(|commit| commit.sha))
    }

    /// Rebuilds a pull request's unified diff from the paginated files endpoint,
    /// for pull requests too large for the `.diff` media type. GitHub lists at
    /// most 3,000 files there and omits `patch` for files whose own diff is too
    /// large (or binary); those still get a header so the caller can load them
    /// from full content.
    pub(super) async fn fetch_pull_request_files_diff(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        auth: &Option<GitHostAuth>,
        http_client: &Arc<dyn HttpClient>,
    ) -> Result<String> {
        const PER_PAGE: usize = 100;
        const MAX_PAGES: usize = 30;
        let api = self.api_base()?;
        let mut diff = String::new();
        for page in 1..=MAX_PAGES {
            let url = format!(
                "{api}/repos/{owner}/{repo}/pulls/{number}/files?per_page={PER_PAGE}&page={page}",
                owner = remote.owner,
                repo = remote.repo,
            );
            let request = github_request(
                GithubMethod::Get,
                &url,
                "application/vnd.github+json",
                auth,
                None,
            )?;
            let bytes =
                github_send(http_client, request, "fetching GitHub pull request files").await?;
            let files: Vec<GithubPullRequestFile> =
                serde_json::from_slice(&bytes).context("parsing GitHub pull request files")?;
            for file in &files {
                file.append_unified_diff(&mut diff);
            }
            if files.len() < PER_PAGE {
                break;
            }
        }
        Ok(diff)
    }

    pub(super) async fn remove_review_with_verdict(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        verdict: PullRequestReviewVerdict,
        auth: Option<GitHostAuth>,
        http_client: Arc<dyn HttpClient>,
    ) -> Result<()> {
        let api = self.api_base()?;
        let login = self
            .fetch_authenticated_login(&auth, &http_client)
            .await?
            .context("could not determine the authenticated GitHub user")?;
        let reviews = self
            .fetch_reviews(remote, number, &auth, &http_client)
            .await?;
        let review_id = viewer_review_id_to_dismiss(&reviews, login.as_ref(), verdict)
            .context("no matching review to remove")?;
        // GitHub has no "un-review" endpoint; retracting a verdict is done by
        // dismissing the review, which requires a message.
        let url = format!(
            "{api}/repos/{owner}/{repo}/pulls/{number}/reviews/{review_id}/dismissals",
            owner = remote.owner,
            repo = remote.repo,
        );
        let body = serde_json::to_vec(
            &serde_json::json!({ "message": "Dismissed via Lathe", "event": "DISMISS" }),
        )?;
        let request = github_request(
            GithubMethod::Put,
            &url,
            "application/vnd.github+json",
            &auth,
            Some(body),
        )?;
        github_send(&http_client, request, "dismissing GitHub review").await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "github_lathe/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "github_lathe/list_tests.rs"]
mod list_tests;
