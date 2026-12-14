//! Pull request messages: lists, details, files and review comments.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestFilter {
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoStatus {
    Loaded,
    /// No remote matched a known host, or no account is connected for it.
    NoHost,
    AuthExpired,
    Failed,
}

/// One repository's pull requests. Anything but `Loaded` carries a `message`
/// instead of a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestRepo {
    pub repo_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub status: RepoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub authored: Vec<PullRequestSummary>,
    pub others: Vec<PullRequestSummary>,
    pub page: u32,
    pub may_have_more: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestSummary {
    pub number: u32,
    pub title: String,
    pub author: String,
    pub state: PullRequestState,
    pub source_branch: String,
    pub target_branch: String,
    pub url: String,
    pub updated_at: String,
    pub is_draft: bool,
    /// Who reviewed or was asked to, in lists. Best effort: absent when the
    /// host didn't say in time. Always absent inside a `PullRequestDetail`,
    /// which carries its own `reviewers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<PullRequestReviewer>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestDetail {
    #[serde(flatten)]
    pub summary: PullRequestSummary,
    pub body: String,
    pub created_at: String,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_mergeable: Option<bool>,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_by: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_review: Option<ReviewVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_is_author: Option<bool>,
    pub reviewers: Vec<PullRequestReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<PullRequestChecks>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestReviewer {
    pub login: String,
    /// Absent while a requested review is pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
    pub is_me: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestChecks {
    pub succeeded: u32,
    pub failed: u32,
    pub pending: u32,
    pub neutral: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewComment {
    /// Hosts use 64-bit ids, which JavaScript numbers can't hold exactly.
    pub comment_id: String,
    pub author: String,
    pub body: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Which file `line` is in: `old` for a removed line, `new` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub is_resolved: bool,
    pub created_at: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFile {
    pub path: String,
    /// The file's hunks, from its first `@@` line.
    pub unified_diff: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}
