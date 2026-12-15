use super::*;

#[derive(Deserialize)]
pub(crate) struct GithubUserRef {
    pub(crate) login: String,
}

#[derive(Deserialize)]
pub(super) struct AuthenticatedGithubUser {
    pub(super) login: String,
}

#[derive(Deserialize)]
pub(super) struct GithubBranchRef {
    #[serde(rename = "ref")]
    ref_name: String,
    sha: String,
}

#[derive(Deserialize)]
pub(crate) struct GithubPullRequest {
    pub(crate) number: u32,
    title: String,
    #[serde(default)]
    body: Option<String>,
    pub(super) state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    pub(crate) user: Option<GithubUserRef>,
    /// Users whose review is still pending. GitHub removes a user from this
    /// list once they submit a review, so it represents outstanding requests.
    #[serde(default)]
    pub(crate) requested_reviewers: Vec<GithubUserRef>,
    head: GithubBranchRef,
    base: GithubBranchRef,
    html_url: String,
    updated_at: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    commits: Option<u32>,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    mergeable: Option<bool>,
    #[serde(default)]
    additions: Option<u32>,
    #[serde(default)]
    deletions: Option<u32>,
    #[serde(default)]
    changed_files: Option<u32>,
}

impl GithubPullRequest {
    pub(crate) fn pull_request_state(&self) -> PullRequestState {
        if self.merged_at.is_some() {
            PullRequestState::Merged
        } else if self.state == "closed" {
            PullRequestState::Closed
        } else {
            PullRequestState::Open
        }
    }

    fn author_login(&self) -> SharedString {
        self.user
            .as_ref()
            .map(|user| SharedString::from(user.login.clone()))
            .unwrap_or_default()
    }

    pub(crate) fn into_summary(self, state: PullRequestState) -> Result<PullRequestSummary> {
        let author_login = self.author_login();
        let url = Url::parse(&self.html_url).context("parsing pull request URL")?;
        Ok(PullRequestSummary {
            number: self.number,
            title: self.title.into(),
            author_login,
            state,
            source_branch: self.head.ref_name.into(),
            target_branch: self.base.ref_name.into(),
            url,
            updated_at: self.updated_at.into(),
            is_draft: self.draft,
        })
    }

    pub(crate) fn into_detail(self) -> Result<PullRequestDetail> {
        let state = self.pull_request_state();
        let author_login = self.author_login();
        let url = Url::parse(&self.html_url).context("parsing pull request URL")?;
        Ok(PullRequestDetail {
            number: self.number,
            title: self.title.into(),
            body: self.body.unwrap_or_default().into(),
            state,
            author_login,
            source_branch: self.head.ref_name.into(),
            target_branch: self.base.ref_name.into(),
            head_sha: self.head.sha.into(),
            base_sha: self.base.sha.into(),
            url,
            created_at: self.created_at.into(),
            updated_at: self.updated_at.into(),
            is_draft: self.draft,
            is_mergeable: self.mergeable,
            additions: self.additions.unwrap_or(0),
            deletions: self.deletions.unwrap_or(0),
            changed_files: self.changed_files.unwrap_or(0),
            commits: self.commits,
            // Filled in by `get_pull_request` from a separate compare request.
            behind_by: None,
            // Filled in by `get_pull_request` from a separate reviews request.
            viewer_review: None,
            reviewers: Vec::new(),
            checks: None,
            // Filled in by `get_pull_request` once the viewer is resolved.
            viewer_is_author: None,
        })
    }
}

/// Subset of GitHub's compare response. `behind_by` is the number of commits on
/// the base branch that are not reachable from the head branch, i.e. how far
/// behind the base the pull request has fallen.
#[derive(Deserialize)]
pub(crate) struct GithubComparison {
    #[serde(default)]
    pub(crate) behind_by: u32,
}

/// A submitted review on a pull request. The author and state resolve the
/// authenticated user's current verdict; the id lets us dismiss (retract) it.
#[derive(Deserialize)]
pub(crate) struct GithubSearchResults {
    #[serde(default)]
    pub(super) items: Vec<GithubSearchItem>,
}

#[derive(Deserialize)]
pub(super) struct GithubSearchItem {
    pub(super) number: u32,
}

#[derive(Deserialize)]
pub(crate) struct GithubReview {
    #[serde(default)]
    pub(super) id: u64,
    #[serde(default)]
    pub(super) user: Option<GithubUserRef>,
    #[serde(default)]
    pub(super) state: String,
}

/// One entry from `GET /repos/{owner}/{repo}/pulls/{number}/files`.
#[derive(Deserialize)]
pub(crate) struct GithubPullRequestFile {
    filename: String,
    pub(super) status: String,
    #[serde(default)]
    previous_filename: Option<String>,
    #[serde(default)]
    patch: Option<String>,
    /// Added plus deleted lines. Zero with no `patch` means there is nothing to
    /// show as text (a binary file or a pure rename); nonzero with no `patch`
    /// means GitHub withheld a diff that was too large.
    #[serde(default)]
    changes: u64,
}

impl GithubPullRequestFile {
    /// Appends this file as a `git diff`-shaped section. The files endpoint's
    /// `patch` is only the hunks, so the `diff --git`/`---`/`+++` headers the
    /// parser keys on are synthesized from the file's status, plus
    /// [`PATCH_OMITTED_MARKER`] when GitHub withheld a patch it has.
    pub(crate) fn append_unified_diff(&self, diff: &mut String) {
        let new_path = self.filename.as_str();
        let old_path = self.previous_filename.as_deref().unwrap_or(new_path);
        diff.push_str(&format!("diff --git a/{old_path} b/{new_path}\n"));
        match self.status.as_str() {
            "added" => diff.push_str(&format!("--- /dev/null\n+++ b/{new_path}\n")),
            "removed" => diff.push_str(&format!("--- a/{old_path}\n+++ /dev/null\n")),
            _ => diff.push_str(&format!("--- a/{old_path}\n+++ b/{new_path}\n")),
        }
        match self.patch.as_deref() {
            Some(patch) => {
                diff.push_str(patch);
                if !patch.ends_with('\n') {
                    diff.push('\n');
                }
            }
            None if self.changes > 0 => {
                diff.push_str(PATCH_OMITTED_MARKER);
                diff.push('\n');
            }
            None => {}
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct GithubReviewComment {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) user: Option<GithubUserRef>,
    body: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    line: Option<u32>,
    /// `LEFT` when `line` is in the original file, `RIGHT` in the changed one.
    #[serde(default)]
    side: Option<String>,
    /// Present on replies; references the top-level comment of the thread.
    #[serde(default)]
    in_reply_to_id: Option<u64>,
    created_at: String,
    html_url: String,
}

impl GithubReviewComment {
    pub(crate) fn into_comment(self) -> Result<PullRequestReviewComment> {
        let url = Url::parse(&self.html_url).context("parsing review comment URL")?;
        Ok(PullRequestReviewComment {
            id: self.id,
            author_login: self
                .user
                .map(|user| SharedString::from(user.login))
                .unwrap_or_default(),
            body: self.body.into(),
            path: self.path.unwrap_or_default().into(),
            line: self.line,
            side: self.line.and(match self.side.as_deref() {
                Some("LEFT") => Some(DiffCommentSide::Left),
                Some("RIGHT") => Some(DiffCommentSide::Right),
                _ => None,
            }),
            parent_id: self.in_reply_to_id,
            // GitHub's REST review-comment API does not report thread resolution.
            is_resolved: false,
            created_at: self.created_at.into(),
            url,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct GithubCheckRuns {
    #[serde(default)]
    pub(super) check_runs: Vec<GithubCheckRun>,
}

#[derive(Deserialize)]
pub(super) struct GithubCheckRun {
    #[serde(default)]
    pub(super) status: String,
    #[serde(default)]
    pub(super) conclusion: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct GithubCombinedStatus {
    #[serde(default)]
    pub(super) statuses: Vec<GithubCommitStatus>,
}

#[derive(Deserialize)]
pub(super) struct GithubCommitStatus {
    #[serde(default)]
    pub(super) state: String,
}

#[derive(Deserialize)]
pub(crate) struct GithubRepository {
    #[serde(default)]
    pub(crate) default_branch: Option<String>,
    /// Present only on authenticated requests.
    #[serde(default)]
    pub(crate) permissions: Option<GithubRepositoryPermissions>,
}

#[derive(Deserialize)]
pub(crate) struct GithubRepositoryPermissions {
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    maintain: bool,
    #[serde(default)]
    push: bool,
}

impl GithubRepositoryPermissions {
    pub(crate) fn access(&self) -> RepositoryAccess {
        if self.admin || self.maintain || self.push {
            RepositoryAccess::Write
        } else {
            RepositoryAccess::Read
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct GithubNodeId {
    #[serde(default)]
    pub(crate) node_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct GithubGraphqlResponse {
    #[serde(default)]
    pub(crate) errors: Vec<GithubGraphqlError>,
}

#[derive(Deserialize)]
pub(crate) struct GithubGraphqlError {
    #[serde(default)]
    pub(crate) message: String,
}
