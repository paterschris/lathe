//! Messages exchanged with the companion app inside the encrypted channel.
//!
//! The canonical definition is `src/protocol/messages.ts` and
//! `src/protocol/README.md` in the `lathe-companion-app` repo. These types mirror
//! it, so a change on either side has to be carried to the other and
//! `PROTOCOL_VERSION` bumped when the change is not backward compatible.

use serde::{Deserialize, Serialize};

mod pull_requests;
mod terminals;

pub use pull_requests::{
    PullRequestChecks, PullRequestDetail, PullRequestFile, PullRequestFilter, PullRequestRepo,
    PullRequestReviewer, PullRequestState, PullRequestSummary, RepoStatus, ReviewComment,
    ReviewVerdict,
};
pub use terminals::{
    TerminalColors, TerminalCursor, TerminalKey, TerminalKind, TerminalStyle, TerminalSummary,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// Optional parts of the protocol, listed in `hello.features` so an app can
/// tell what this Lathe supports without a version bump.
pub const FEATURE_PULL_REQUESTS: &str = "pull_requests";
pub const FEATURE_TERMINALS: &str = "terminals";
/// Accepts `close_threads`.
pub const FEATURE_CLOSE_THREADS: &str = "close_threads";
/// Accepts `set_muted_workspaces` and leaves those workspaces out of the
/// phone's pushes.
pub const FEATURE_MUTED_WORKSPACES: &str = "muted_workspaces";
/// Sends a phone whose `subscribe` lists it in `accepts` one `thread_deltas`
/// per flush instead of a `thread_delta` per op, with `append_text` for
/// streamed text.
pub const FEATURE_THREAD_DELTAS: &str = "thread_deltas";
/// Accepts `attachment_chunk`, and `attachments` on `send_message` and
/// `new_thread`.
pub const FEATURE_IMAGE_ATTACHMENTS: &str = "image_attachments";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopMessage {
    Hello {
        protocol_version: u32,
        lathe_version: String,
        channel: String,
        desktop_name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    Workspaces {
        list: Vec<WorkspaceSummary>,
    },
    Threads {
        list: Vec<ThreadSummary>,
    },
    ThreadSnapshot {
        thread_id: String,
        seq: u64,
        start_index: usize,
        entries: Vec<Entry>,
        has_more_before: bool,
        /// The model and effort choices the thread's agent offers. Absent
        /// when it offers none the phone may change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_options: Option<Vec<ConfigOption>>,
        /// Whether the thread's agent takes pictures, so the app can hide
        /// its attach button.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        accepts_images: bool,
    },
    ThreadOlder {
        thread_id: String,
        start_index: usize,
        entries: Vec<Entry>,
        has_more_before: bool,
    },
    ThreadDelta {
        thread_id: String,
        seq: u64,
        op: DeltaOp,
    },
    /// Several deltas at once, for a phone that accepts `thread_deltas`. Each
    /// op takes one seq, and `seq` is the last op's.
    ThreadDeltas {
        thread_id: String,
        seq: u64,
        ops: Vec<DeltaOp>,
    },
    ToolAuthorization {
        thread_id: String,
        request_id: String,
        tool_title: String,
        tool_kind: String,
        options: Vec<PermissionOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_preview: Option<Vec<FileDiff>>,
    },
    /// The thread's model and effort choices changed, from the phone, the desk
    /// or the agent itself. Outside the numbered deltas, so an app that
    /// doesn't know it skips it without seeing a gap.
    ThreadConfig {
        thread_id: String,
        options: Vec<ConfigOption>,
    },
    ToolAuthorizationResolved {
        thread_id: String,
        request_id: String,
    },
    Elicitation {
        thread_id: String,
        elicitation_id: String,
        message: String,
        schema: serde_json::Value,
    },
    ElicitationResolved {
        thread_id: String,
        elicitation_id: String,
    },
    /// Reply to `list_pull_requests`, in parts numbered from 0 so many
    /// repositories fit in frames. The ack follows the `last` one.
    PullRequests {
        workspace_id: String,
        filter: PullRequestFilter,
        reviewing: bool,
        part: u32,
        last: bool,
        repos: Vec<PullRequestRepo>,
    },
    /// Reply to `get_pull_request`.
    PullRequest {
        workspace_id: String,
        repo_id: String,
        detail: PullRequestDetail,
        comments: Vec<ReviewComment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        comments_truncated: bool,
    },
    /// The terminals in open workspaces. Sent after `hello`, on `refresh`,
    /// and when one opens, closes, is renamed or starts or stops waiting.
    Terminals {
        list: Vec<TerminalSummary>,
        /// Whether Lathe accepts typing from the phone, so the app can hide
        /// its keyboard.
        input_enabled: bool,
    },
    /// The visible screen of a terminal a phone follows, whole each time.
    TerminalScreen {
        terminal_id: String,
        seq: u64,
        columns: u16,
        rows: u16,
        lines: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<TerminalCursor>,
        exited: bool,
        /// The lines above the screen, oldest first. On a subscription's
        /// first screen, then only when they changed; absent means unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scrollback: Option<Vec<String>>,
        /// The distinct styles the spans below point into, for this message.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        styles: Vec<TerminalStyle>,
        /// Per line of `lines`, flat `[start, length, style]` triples in
        /// characters. Absent when nothing on the screen is styled.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line_styles: Option<Vec<Vec<u32>>>,
        /// The same for `scrollback`, sent with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scrollback_styles: Option<Vec<Vec<u32>>>,
        /// The terminal's own text and background colors in Lathe's theme.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<TerminalColors>,
    },
    /// Reply to `get_pull_request_diff`, in parts numbered from 0.
    PullRequestDiff {
        workspace_id: String,
        repo_id: String,
        number: u32,
        part: u32,
        last: bool,
        files: Vec<PullRequestFile>,
    },
    Ack {
        client_msg_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
        /// Only on a successful `new_thread`: the thread it started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Error {
        code: ErrorCode,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
}

/// Every phone message carries a `client_msg_id`, which the desktop answers
/// with an `ack`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PhoneEnvelope {
    pub client_msg_id: String,
    #[serde(flatten)]
    pub message: PhoneMessage,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhoneMessage {
    Subscribe {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seq: Option<u64>,
        /// Optional desktop messages this phone understands, such as
        /// `thread_deltas`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accepts: Vec<String>,
    },
    Unsubscribe {
        thread_id: String,
    },
    Refresh {},
    LoadOlder {
        thread_id: String,
        before_index: usize,
    },
    SendMessage {
        thread_id: String,
        text: String,
        /// Ids of pictures this phone finished uploading with
        /// `attachment_chunk`. `text` may be empty when there are any.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    /// One piece of a picture, which is too big for a frame. Pieces arrive
    /// in order from `index` 0, and `index` 0 starts the picture over. Each
    /// `data` is the base64 of that piece's own bytes. They needn't wait for
    /// each other's acks, and the last one acked may be sent again. Uploads
    /// outlive the connection, so a picture can go up when it's picked.
    AttachmentChunk {
        attachment_id: String,
        index: u32,
        total: u32,
        mime_type: String,
        data: String,
    },
    Authorize {
        thread_id: String,
        request_id: String,
        option_id: String,
    },
    RespondElicitation {
        thread_id: String,
        elicitation_id: String,
        value: serde_json::Map<String, serde_json::Value>,
    },
    Cancel {
        thread_id: String,
    },
    SetConfigOption {
        thread_id: String,
        config_id: String,
        /// A select option's `value`, or a boolean for a boolean option.
        value: serde_json::Value,
    },
    RenameThread {
        thread_id: String,
        title: String,
    },
    NewThread {
        workspace_id: String,
        agent_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    Unpair {},
    /// The workspaces this phone wants no pushes for, replacing the last
    /// list. Sent after `hello` and whenever the phone's setting changes.
    SetMutedWorkspaces {
        workspace_ids: Vec<String>,
    },
    /// Archives the threads, as closing them in Lathe's sidebar does: they
    /// leave the thread list and can be reopened from Lathe's archive.
    CloseThreads {
        thread_ids: Vec<String>,
    },
    /// Without `repo_id`, page 1 of every repository in the workspace; with
    /// `repo_id` and `page`, that page of that repository.
    ListPullRequests {
        workspace_id: String,
        filter: PullRequestFilter,
        reviewing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<u32>,
    },
    GetPullRequest {
        workspace_id: String,
        repo_id: String,
        number: u32,
    },
    GetPullRequestDiff {
        workspace_id: String,
        repo_id: String,
        number: u32,
    },
    SubmitReview {
        workspace_id: String,
        repo_id: String,
        number: u32,
        verdict: ReviewVerdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    ReplyReviewComment {
        workspace_id: String,
        repo_id: String,
        number: u32,
        comment_id: String,
        body: String,
    },
    SubscribeTerminal {
        terminal_id: String,
    },
    UnsubscribeTerminal {
        terminal_id: String,
    },
    /// Renames a terminal as renaming it in Lathe does.
    RenameTerminal {
        terminal_id: String,
        title: String,
    },
    /// Exactly one of `text` or `key`.
    TerminalInput {
        terminal_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<TerminalKey>,
    },
    /// A new inline comment on one line of the diff, anchored to the pull
    /// request's current head commit.
    CreateReviewComment {
        workspace_id: String,
        repo_id: String,
        number: u32,
        path: String,
        /// 1-based line in the file on `side`.
        line: u32,
        side: DiffSide,
        body: String,
    },
}

/// Which file a diff line belongs to: the changed file (added and unchanged
/// lines) or the original (removed lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    New,
    Old,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    WorkspaceNotOpen,
    ThreadNotFound,
    RequestNotFound,
    BadMessage,
    UnsupportedVersion,
    AgentNotFound,
    Unsupported,
    /// The repository isn't in that workspace any more.
    RepoNotFound,
    /// The git host refused or failed; the message says how.
    HostError,
    /// The terminal closed, or never existed.
    TerminalNotFound,
    /// Typing into terminals from the phone is turned off in Lathe.
    TerminalInputDisabled,
    /// The picture was never uploaded, or Lathe dropped it since. Upload it
    /// again.
    AttachmentNotFound,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSummary {
    pub workspace_id: String,
    pub name: String,
    pub paths: Vec<String>,
    pub is_open: bool,
    /// Agents a new thread can use here. Only sent for open workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<AgentSummary>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSummary {
    pub agent_id: String,
    pub name: String,
    /// Whether this agent takes pictures, as its threads have shown. Absent
    /// until Lathe has had one: it only learns this from a session, and
    /// refuses the pictures of a `new_thread` if the agent turns out not to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts_images: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub agent_id: String,
    pub title: String,
    pub workspace_id: String,
    /// RFC 3339.
    pub updated_at: String,
    pub status: ThreadStatus,
    pub needs_attention: bool,
    pub is_loaded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    WaitingAuthorization,
    WaitingInput,
    Error,
}

impl ThreadStatus {
    pub fn needs_attention(self) -> bool {
        matches!(
            self,
            ThreadStatus::WaitingAuthorization | ThreadStatus::WaitingInput | ThreadStatus::Error
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeltaOp {
    NewEntry {
        entry: Entry,
    },
    UpdateEntry {
        index: usize,
        entry: Entry,
    },
    /// Adds `text` to the end of the assistant message or thought at
    /// `index`. Only in `thread_deltas`.
    AppendText {
        index: usize,
        text: String,
    },
    RemoveEntries {
        start: usize,
        end: usize,
    },
    Status {
        status: ThreadStatus,
    },
    Title {
        title: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub config_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub category: ConfigCategory,
    #[serde(flatten)]
    pub kind: ConfigKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigCategory {
    Model,
    ThoughtLevel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigKind {
    Select {
        current_value: String,
        options: Vec<ConfigChoice>,
    },
    Boolean {
        current_value: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The group heading this choice is listed under, when the agent groups
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    UserMessage {
        text: String,
    },
    AssistantMessage {
        markdown: String,
    },
    Thought {
        markdown: String,
    },
    ToolCall {
        tool_call_id: String,
        title: String,
        tool_kind: String,
        status: ToolCallStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<Vec<FileDiff>>,
    },
    Plan {
        items: Vec<PlanItem>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub unified_diff: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanItem {
    pub text: String,
    pub status: PlanItemStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub option_id: String,
    pub label: String,
    pub kind: PermissionOptionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[cfg(test)]
mod tests;
