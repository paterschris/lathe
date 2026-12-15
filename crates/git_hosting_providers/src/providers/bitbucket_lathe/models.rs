use super::*;

/// A pull request commit. Only the number of these is used (for the header's
/// commit count), so no fields are deserialized.
#[derive(Deserialize)]
pub(crate) struct BitbucketCommitId {}

#[derive(Deserialize)]
pub(super) struct AuthenticatedBitbucketUser {
    #[serde(default)]
    pub(super) uuid: Option<String>,
    #[serde(default)]
    pub(super) nickname: Option<String>,
    #[serde(default)]
    pub(super) display_name: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketAccount {
    #[serde(default)]
    pub(super) nickname: Option<String>,
    #[serde(default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    pub(super) uuid: Option<String>,
}

impl BitbucketAccount {
    pub(crate) fn login(&self) -> SharedString {
        self.nickname
            .clone()
            .or_else(|| self.display_name.clone())
            .map(SharedString::from)
            .unwrap_or_default()
    }

    /// The name Bitbucket shows for an `@`-mention (full display name preferred).
    pub(crate) fn mention_name(&self) -> Option<SharedString> {
        self.display_name
            .clone()
            .or_else(|| self.nickname.clone())
            .map(SharedString::from)
    }

    /// Normalized ids this account can be mentioned by, for matching the
    /// `@{...}` token in comment bodies against the thread participants.
    pub(crate) fn mention_keys(&self) -> Vec<String> {
        [self.account_id.as_deref(), self.uuid.as_deref()]
            .into_iter()
            .flatten()
            .map(normalize_mention_key)
            .filter(|key| !key.is_empty())
            .collect()
    }
}

#[derive(Deserialize)]
pub(super) struct BitbucketNamed {
    name: String,
}

#[derive(Deserialize)]
pub(super) struct BitbucketCommitRef {
    hash: String,
}

#[derive(Deserialize)]
pub(super) struct BitbucketEndpoint {
    #[serde(default)]
    branch: Option<BitbucketNamed>,
    #[serde(default)]
    commit: Option<BitbucketCommitRef>,
}

#[derive(Deserialize)]
pub(super) struct BitbucketLink {
    href: String,
}

#[derive(Deserialize)]
pub(super) struct BitbucketLinks {
    #[serde(default)]
    html: Option<BitbucketLink>,
}

#[derive(Deserialize)]
pub(super) struct BitbucketContent {
    #[serde(default)]
    raw: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketPullRequest {
    pub(crate) id: u32,
    pub(crate) title: String,
    pub(super) state: String,
    #[serde(default)]
    pub(crate) author: Option<BitbucketAccount>,
    #[serde(default)]
    source: Option<BitbucketEndpoint>,
    #[serde(default)]
    destination: Option<BitbucketEndpoint>,
    #[serde(default)]
    links: Option<BitbucketLinks>,
    #[serde(default)]
    updated_on: Option<String>,
    #[serde(default)]
    created_on: Option<String>,
    #[serde(default)]
    summary: Option<BitbucketContent>,
    #[serde(default)]
    draft: bool,
    /// Reviewers and other participants, each carrying their own approval state.
    /// Present on the single-PR detail response; absent from list summaries.
    #[serde(default)]
    pub(crate) participants: Vec<BitbucketParticipant>,
}

/// A participant on a Bitbucket pull request. `approved` and `state` together
/// describe a reviewer's verdict: `state` is `"approved"`, `"changes_requested"`,
/// or absent when they have not weighed in.
#[derive(Deserialize)]
pub(crate) struct BitbucketParticipant {
    #[serde(default)]
    pub(super) user: Option<BitbucketAccount>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    pub(super) state: Option<String>,
}

/// Maps a Bitbucket participant's approval flags to a review verdict: a blocking
/// review is `state == "changes_requested"`; an approval is `approved == true`
/// (Bitbucket also sets `state == "approved"`).
pub(super) fn participant_verdict(
    participant: &BitbucketParticipant,
) -> Option<PullRequestReviewVerdict> {
    if participant.state.as_deref() == Some("changes_requested") {
        Some(PullRequestReviewVerdict::RequestChanges)
    } else if participant.approved || participant.state.as_deref() == Some("approved") {
        Some(PullRequestReviewVerdict::Approve)
    } else {
        None
    }
}

impl BitbucketPullRequest {
    /// The authenticated user's current review verdict, resolved by matching
    /// their account uuid against the PR participants. Bitbucket reports a
    /// blocking review as `state == "changes_requested"` and an approval as
    /// `approved == true` (alongside `state == "approved"`).
    pub(crate) fn viewer_review(&self, viewer_uuid: &str) -> Option<PullRequestReviewVerdict> {
        let participant = self.participants.iter().find(|participant| {
            participant
                .user
                .as_ref()
                .and_then(|user| user.uuid.as_deref())
                .is_some_and(|uuid| uuid == viewer_uuid)
        })?;
        participant_verdict(participant)
    }

    /// Whether the authenticated user opened this PR, matched by account uuid.
    /// Display names are not unique on Bitbucket and `author_login` carries the
    /// display name, so the uuid is the only sound comparison here.
    pub(crate) fn is_author(&self, viewer_uuid: &str) -> bool {
        self.author
            .as_ref()
            .and_then(|author| author.uuid.as_deref())
            == Some(viewer_uuid)
    }

    /// Whether the authenticated user (matched by account uuid) is a designated
    /// reviewer on this PR, whether or not they have already approved or
    /// requested changes. Reviewers added via a default-reviewer group are
    /// materialized as participants with role REVIEWER, so this catches them even
    /// when the top-level `reviewers` array omits them. Callers distinguish an
    /// outstanding review from a completed one via the per-reviewer verdict.
    pub(crate) fn is_reviewer(&self, viewer_uuid: &str) -> bool {
        self.participants
            .iter()
            .find(|participant| {
                participant
                    .user
                    .as_ref()
                    .and_then(|user| user.uuid.as_deref())
                    == Some(viewer_uuid)
            })
            .is_some_and(|participant| {
                participant
                    .role
                    .as_deref()
                    .is_some_and(|role| role.eq_ignore_ascii_case("REVIEWER"))
            })
    }

    /// Uuids of the accounts currently in the REVIEWER role, so a reviewer
    /// update can extend the list rather than replace it.
    pub(crate) fn reviewer_uuids(&self) -> Vec<String> {
        self.participants
            .iter()
            .filter(|participant| {
                participant
                    .role
                    .as_deref()
                    .is_some_and(|role| role.eq_ignore_ascii_case("REVIEWER"))
            })
            .filter_map(|participant| participant.user.as_ref().and_then(|user| user.uuid.clone()))
            .collect()
    }

    /// All reviewers (participants with the REVIEWER role) and their verdicts, in
    /// the order Bitbucket returns them. `viewer_uuid` marks the authenticated
    /// user's own entry. The viewer is also included when they approved or
    /// requested changes without being a reviewer (Bitbucket records them as a
    /// plain PARTICIPANT), so the PR list can show their verdict.
    pub(crate) fn reviewers(&self, viewer_uuid: Option<&str>) -> Vec<PullRequestReviewer> {
        self.participants
            .iter()
            .filter(|participant| {
                let is_reviewer = participant
                    .role
                    .as_deref()
                    .is_some_and(|role| role.eq_ignore_ascii_case("REVIEWER"));
                let is_viewer = viewer_uuid.is_some()
                    && participant
                        .user
                        .as_ref()
                        .and_then(|user| user.uuid.as_deref())
                        == viewer_uuid;
                is_reviewer || (is_viewer && participant_verdict(participant).is_some())
            })
            .map(|participant| {
                let user = participant.user.as_ref();
                let uuid = user.and_then(|user| user.uuid.as_deref());
                let login = user
                    .and_then(|user| user.display_name.as_deref().or(user.nickname.as_deref()))
                    .unwrap_or("Reviewer");
                PullRequestReviewer {
                    login: SharedString::from(login.to_string()),
                    verdict: participant_verdict(participant),
                    is_me: matches!((uuid, viewer_uuid), (Some(a), Some(b)) if a == b),
                }
            })
            .collect()
    }

    pub(crate) fn pull_request_state(&self) -> PullRequestState {
        match self.state.as_str() {
            "MERGED" => PullRequestState::Merged,
            "DECLINED" | "SUPERSEDED" => PullRequestState::Closed,
            _ => PullRequestState::Open,
        }
    }

    fn branch_name(endpoint: &Option<BitbucketEndpoint>) -> SharedString {
        endpoint
            .as_ref()
            .and_then(|endpoint| endpoint.branch.as_ref())
            .map(|branch| SharedString::from(branch.name.clone()))
            .unwrap_or_default()
    }

    fn commit_hash(endpoint: &Option<BitbucketEndpoint>) -> SharedString {
        endpoint
            .as_ref()
            .and_then(|endpoint| endpoint.commit.as_ref())
            .map(|commit| SharedString::from(commit.hash.clone()))
            .unwrap_or_default()
    }

    fn html_url(&self) -> Result<Url> {
        let href = self
            .links
            .as_ref()
            .and_then(|links| links.html.as_ref())
            .map(|link| link.href.as_str())
            .context("Bitbucket pull request had no HTML link")?;
        Url::parse(href).context("parsing Bitbucket pull request URL")
    }

    pub(crate) fn into_summary(self, state: PullRequestState) -> Result<PullRequestSummary> {
        let author_login = self.author.as_ref().map(|a| a.login()).unwrap_or_default();
        let source_branch = Self::branch_name(&self.source);
        let target_branch = Self::branch_name(&self.destination);
        let url = self.html_url()?;
        let updated_at: SharedString = self.updated_on.clone().unwrap_or_default().into();
        Ok(PullRequestSummary {
            number: self.id,
            title: self.title.into(),
            author_login,
            state,
            source_branch,
            target_branch,
            url,
            updated_at,
            is_draft: self.draft,
        })
    }

    pub(crate) fn into_detail(self) -> Result<PullRequestDetail> {
        let state = self.pull_request_state();
        let author_login = self.author.as_ref().map(|a| a.login()).unwrap_or_default();
        let source_branch = Self::branch_name(&self.source);
        let target_branch = Self::branch_name(&self.destination);
        let head_sha = Self::commit_hash(&self.source);
        let base_sha = Self::commit_hash(&self.destination);
        let url = self.html_url()?;
        let updated_at: SharedString = self.updated_on.clone().unwrap_or_default().into();
        let created_at: SharedString = self.created_on.clone().unwrap_or_default().into();
        let body: SharedString = self
            .summary
            .as_ref()
            .and_then(|summary| summary.raw.clone())
            .unwrap_or_default()
            .into();
        Ok(PullRequestDetail {
            number: self.id,
            title: self.title.into(),
            body,
            state,
            author_login,
            source_branch,
            target_branch,
            head_sha,
            base_sha,
            url,
            created_at,
            updated_at,
            is_draft: self.draft,
            // Bitbucket does not expose mergeability or line-change stats on the
            // pull request object.
            is_mergeable: None,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            // Filled in by `get_pull_request` via a separate commits request; the
            // PR object itself carries no commit count.
            commits: None,
            // Filled in by `get_pull_request` via a separate compare request.
            behind_by: None,
            // Resolved by `get_pull_request` from the PR's participants once the
            // authenticated account's uuid is known.
            viewer_review: None,
            reviewers: Vec::new(),
            checks: None,
            // Filled in by `get_pull_request` once the viewer is resolved.
            viewer_is_author: None,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct BitbucketInline {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    to: Option<u32>,
    #[serde(default)]
    from: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct BitbucketParent {
    pub(super) id: u64,
}

/// Present on a thread's root comment once the thread has been resolved. Only
/// its presence matters here, so the body is intentionally empty (unknown JSON
/// fields are ignored).
#[derive(Deserialize)]
pub(super) struct BitbucketResolution {}

#[derive(Deserialize)]
pub(crate) struct BitbucketComment {
    pub(super) id: u64,
    #[serde(default)]
    pub(crate) user: Option<BitbucketAccount>,
    #[serde(default)]
    content: Option<BitbucketContent>,
    #[serde(default)]
    created_on: Option<String>,
    #[serde(default)]
    inline: Option<BitbucketInline>,
    /// Present on replies; references the comment this one replies to.
    #[serde(default)]
    parent: Option<BitbucketParent>,
    /// Present (on the thread root) once the thread is resolved.
    #[serde(default)]
    resolution: Option<BitbucketResolution>,
    #[serde(default)]
    links: Option<BitbucketLinks>,
    #[serde(default)]
    pub(crate) deleted: bool,
}

impl BitbucketComment {
    pub(crate) fn into_comment(self) -> Result<PullRequestReviewComment> {
        let author_login = self
            .user
            .as_ref()
            .map(|user| user.login())
            .unwrap_or_default();
        let body: SharedString = self
            .content
            .as_ref()
            .and_then(|content| content.raw.clone())
            .unwrap_or_default()
            .into();
        let path: SharedString = self
            .inline
            .as_ref()
            .and_then(|inline| inline.path.clone())
            .unwrap_or_default()
            .into();
        // `to` is a line in the changed file, `from` in the original; an
        // unchanged line has both.
        let (line, side) = match self.inline.as_ref() {
            Some(BitbucketInline { to: Some(to), .. }) => (Some(*to), Some(DiffCommentSide::Right)),
            Some(BitbucketInline {
                from: Some(from), ..
            }) => (Some(*from), Some(DiffCommentSide::Left)),
            _ => (None, None),
        };
        let created_at: SharedString = self.created_on.clone().unwrap_or_default().into();
        let url = match self
            .links
            .as_ref()
            .and_then(|links| links.html.as_ref())
            .map(|link| link.href.clone())
        {
            Some(href) => Url::parse(&href).context("parsing Bitbucket comment URL")?,
            None => Url::parse("https://bitbucket.org").context("constructing Bitbucket URL")?,
        };
        Ok(PullRequestReviewComment {
            id: self.id,
            author_login,
            body,
            path,
            line,
            side,
            parent_id: self.parent.as_ref().map(|parent| parent.id),
            is_resolved: self.resolution.is_some(),
            created_at,
            url,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct BitbucketBuildStatus {
    #[serde(default)]
    pub(super) state: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketRepository {
    #[serde(default)]
    pub(crate) mainbranch: Option<BitbucketBranchName>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketBranchName {
    #[serde(default)]
    pub(crate) name: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketMember {
    #[serde(default)]
    pub(crate) user: Option<BitbucketMemberUser>,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketMemberUser {
    pub(crate) uuid: String,
    #[serde(default)]
    pub(crate) nickname: Option<String>,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
}
