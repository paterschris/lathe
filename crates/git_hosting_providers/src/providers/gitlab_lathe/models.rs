use super::*;

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabUser {
    pub(crate) username: String,
    /// Numeric account id. GitLab's write endpoints address reviewers by id,
    /// never by username.
    #[serde(default)]
    pub(crate) id: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct GitlabApprovals {
    #[serde(default)]
    pub(crate) approved_by: Vec<GitlabApprovedBy>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabApprovedBy {
    #[serde(default)]
    pub(crate) user: Option<GitlabUser>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabPipeline {
    #[serde(default)]
    pub(crate) status: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabMergeRequest {
    pub(crate) iid: u32,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) author: Option<GitlabUser>,
    #[serde(default)]
    pub(crate) reviewers: Vec<GitlabUser>,
    #[serde(default)]
    pub(crate) source_branch: String,
    #[serde(default)]
    pub(crate) target_branch: String,
    #[serde(default)]
    pub(crate) web_url: String,
    #[serde(default)]
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) updated_at: String,
    #[serde(default)]
    pub(crate) draft: bool,
    /// `can_be_merged`, `cannot_be_merged`, or `checking` while GitLab works it
    /// out. Absent on the list endpoint.
    #[serde(default)]
    pub(crate) merge_status: Option<String>,
    #[serde(default)]
    pub(crate) sha: Option<String>,
    #[serde(default)]
    pub(crate) diff_refs: Option<GitlabDiffRefs>,
    #[serde(default)]
    pub(crate) changes_count: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GitlabDiffRefs {
    #[serde(default)]
    pub(crate) base_sha: Option<String>,
    #[serde(default)]
    pub(crate) head_sha: Option<String>,
    #[serde(default)]
    pub(crate) start_sha: Option<String>,
}

/// Strips GitLab's `Draft:` / `WIP:` title prefix, which is how it encodes
/// draft state, so a title can be round-tripped without stacking prefixes.
pub(crate) fn strip_draft_prefix(title: &str) -> &str {
    let trimmed = title.trim_start();
    for prefix in ["Draft:", "draft:", "WIP:", "wip:"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    trimmed
}

impl GitlabMergeRequest {
    /// Ids of the accounts currently assigned as reviewers.
    pub(crate) fn reviewer_ids(&self) -> Vec<u64> {
        self.reviewers.iter().filter_map(|user| user.id).collect()
    }

    pub(crate) fn pull_request_state(&self) -> PullRequestState {
        match self.state.as_str() {
            "merged" => PullRequestState::Merged,
            "closed" | "locked" => PullRequestState::Closed,
            _ => PullRequestState::Open,
        }
    }

    pub(crate) fn author_login(&self) -> SharedString {
        self.author
            .as_ref()
            .map(|user| SharedString::from(user.username.clone()))
            .unwrap_or_default()
    }

    pub(crate) fn into_summary(self, state: PullRequestState) -> Result<PullRequestSummary> {
        let url = Url::parse(&self.web_url).context("parsing merge request URL")?;
        let author_login = self.author_login();
        Ok(PullRequestSummary {
            number: self.iid,
            title: self.title.into(),
            author_login,
            state,
            source_branch: self.source_branch.into(),
            target_branch: self.target_branch.into(),
            url,
            updated_at: self.updated_at.into(),
            is_draft: self.draft,
        })
    }

    pub(crate) fn into_detail(self) -> Result<PullRequestDetail> {
        let state = self.pull_request_state();
        let url = Url::parse(&self.web_url).context("parsing merge request URL")?;
        let author_login = self.author_login();
        let is_mergeable = match self.merge_status.as_deref() {
            Some("can_be_merged") => Some(true),
            Some("cannot_be_merged") => Some(false),
            // "checking" and "unchecked" mean GitLab has not decided yet.
            _ => None,
        };
        let diff_refs = self.diff_refs.clone().unwrap_or(GitlabDiffRefs {
            base_sha: None,
            head_sha: None,
            start_sha: None,
        });
        let head_sha = diff_refs
            .head_sha
            .clone()
            .or_else(|| self.sha.clone())
            .unwrap_or_default();
        let base_sha = diff_refs
            .base_sha
            .clone()
            .or_else(|| diff_refs.start_sha.clone())
            .unwrap_or_default();
        // GitLab reports the changed-file count as a string that may be
        // approximate ("1000+"), so take the leading digits and treat anything
        // else as unknown.
        let changed_files = self
            .changes_count
            .as_deref()
            .map(|count| {
                count
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|digits| digits.parse::<u32>().ok())
            .unwrap_or(0);
        Ok(PullRequestDetail {
            number: self.iid,
            title: self.title.into(),
            body: self.description.unwrap_or_default().into(),
            state,
            author_login,
            source_branch: self.source_branch.into(),
            target_branch: self.target_branch.into(),
            head_sha: head_sha.into(),
            base_sha: base_sha.into(),
            url,
            created_at: self.created_at.into(),
            updated_at: self.updated_at.into(),
            is_draft: self.draft,
            is_mergeable,
            // GitLab reports line counts only on the diff endpoint, which the
            // detail view fetches separately; leaving them zero keeps the header
            // honest rather than inventing numbers.
            additions: 0,
            deletions: 0,
            changed_files,
            commits: None,
            behind_by: None,
            viewer_review: None,
            reviewers: Vec::new(),
            checks: None,
            // Filled in by `get_pull_request` once the viewer is resolved.
            viewer_is_author: None,
        })
    }
}

/// One file's diff as GitLab returns it. GitLab has no "download the whole patch"
/// endpoint, so a unified diff is reassembled from these.
#[derive(Debug, Deserialize)]
pub(crate) struct GitlabDiffFile {
    #[serde(default)]
    pub(crate) old_path: String,
    #[serde(default)]
    pub(crate) new_path: String,
    #[serde(default)]
    pub(crate) diff: String,
    #[serde(default)]
    pub(crate) new_file: bool,
    #[serde(default)]
    pub(crate) deleted_file: bool,
}

/// Reassembles GitLab's per-file diff objects into the single unified-diff text
/// the pull-request view parses, matching what `git diff` and GitHub's `.diff`
/// endpoint produce.
pub(crate) fn gitlab_unified_diff(files: &[GitlabDiffFile]) -> String {
    let mut out = String::new();
    for file in files {
        // GitLab omits the headers and gives only the hunks, so synthesize the
        // `diff --git` / `---` / `+++` preamble the parser keys off.
        out.push_str(&format!(
            "diff --git a/{} b/{}\n",
            file.old_path, file.new_path
        ));
        if file.new_file {
            out.push_str("--- /dev/null\n");
        } else {
            out.push_str(&format!("--- a/{}\n", file.old_path));
        }
        if file.deleted_file {
            out.push_str("+++ /dev/null\n");
        } else {
            out.push_str(&format!("+++ b/{}\n", file.new_path));
        }
        out.push_str(&file.diff);
        if !file.diff.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// A discussion note. GitLab groups inline review comments into discussions;
/// the first note carries the diff position and the rest are replies.
#[derive(Debug, Deserialize)]
pub(crate) struct GitlabDiscussion {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) notes: Vec<GitlabNote>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabNote {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) body: String,
    #[serde(default)]
    pub(crate) author: Option<GitlabUser>,
    #[serde(default)]
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) system: bool,
    #[serde(default)]
    pub(crate) resolved: bool,
    #[serde(default)]
    pub(crate) position: Option<GitlabNotePosition>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabNotePosition {
    #[serde(default)]
    pub(crate) new_path: Option<String>,
    #[serde(default)]
    pub(crate) old_path: Option<String>,
    #[serde(default)]
    pub(crate) new_line: Option<u32>,
    #[serde(default)]
    pub(crate) old_line: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitlabProject {
    #[serde(default)]
    pub(crate) default_branch: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct GitlabProjectPermissions {
    #[serde(default)]
    permissions: Option<GitlabPermissions>,
}

#[derive(Deserialize)]
pub(super) struct GitlabPermissions {
    #[serde(default)]
    project_access: Option<GitlabAccessLevel>,
    #[serde(default)]
    group_access: Option<GitlabAccessLevel>,
}

#[derive(Deserialize)]
pub(super) struct GitlabAccessLevel {
    access_level: u32,
}

/// GitLab's Developer role, the lowest that can push.
pub(super) const GITLAB_DEVELOPER_ACCESS_LEVEL: u32 = 30;

impl GitlabProjectPermissions {
    /// A project that loaded at all is at least readable; membership through the
    /// project or its group decides whether the account can push.
    pub(crate) fn access(&self) -> RepositoryAccess {
        let level = self
            .permissions
            .as_ref()
            .map(|permissions| {
                [&permissions.project_access, &permissions.group_access]
                    .into_iter()
                    .flatten()
                    .map(|access| access.access_level)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        if level >= GITLAB_DEVELOPER_ACCESS_LEVEL {
            RepositoryAccess::Write
        } else {
            RepositoryAccess::Read
        }
    }
}
