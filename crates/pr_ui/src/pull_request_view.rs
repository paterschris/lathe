use anyhow::{Context as _, Result};
use buffer_diff::BufferDiff;
use collections::{HashMap, HashSet};
use editor::{
    Anchor, Editor, EditorEvent, MultiBuffer, SelectionEffects,
    display_map::{BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
    multibuffer_context_lines,
    scroll::Autoscroll,
};
use git::{
    DiffCommentSide, GitHostAuth, GitHostingProvider, PATCH_OMITTED_MARKER, ParsedGitRemote,
    PullRequestDetail, PullRequestMergeMethod, PullRequestReviewComment, PullRequestReviewVerdict,
    PullRequestReviewer, PullRequestState,
};
use gpui::{
    AsyncApp, ClickEvent, DragMoveEvent, Empty, Entity, EventEmitter, FocusHandle, Focusable,
    Pixels, SharedString, Subscription, Task, WeakEntity, http_client::HttpClient,
};
use language::{
    Buffer, Capability, DiskState, File, LanguageRegistry, LineEnding, Point, ReplicaId, Rope,
    TextBuffer,
};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use multi_buffer::{PathKey, ToPoint as _};
use notifications::status_toast::StatusToast;
use project::{Project, WorktreeId};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use ui::{
    Button, ButtonCommon, ButtonStyle, Clickable, ContextMenu, ContextMenuEntry, Disclosure,
    Divider, PopoverMenu, TintColor, prelude::*,
};
use util::{ResultExt as _, paths::PathStyle, rel_path::RelPath};
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

mod comment_rendering;
mod comment_threads;
mod comments;
mod diff_buffers;
mod diff_multibuffer;
mod diff_parsing;
mod header;
mod layout;
mod review_actions;

use comment_rendering::{
    DescriptionResizeDrag, pr_markdown_style, render_comment_thread, render_new_comment_composer,
    render_reviewer_chip,
};
use comment_threads::{
    CommentThread, DiffFileMap, ThreadComment, base_from_patch, find_reveal_file, line_end_anchor,
    paths_match, resolve_comment_threads, reveal_row,
};
use diff_buffers::{PrDiffFile, build_buffer, build_buffer_diff};
use diff_multibuffer::{
    BuiltDiff, SkippedDiffFile, build_diff_multibuffer, unpatched_base_revision,
};
use diff_parsing::{
    DiffBuildContext, FILE_NAMESPACE_SORT_PREFIX, ParsedDiffFile, ParsedDiffHunk, ParsedDiffLine,
    ReconstructedFile, parse_unified_diff, reconstruct_file_texts,
};

/// Read-only workspace item that presents a single pull request: metadata and
/// inline-review comments in a header strip, with the diff rendered in the same
/// multibuffer diff editor the git panel uses for staged changes.
pub struct PullRequestView {
    focus_handle: FocusHandle,
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: ParsedGitRemote,
    number: u32,
    workspace: WeakEntity<Workspace>,
    detail: Option<PullRequestDetail>,
    /// Rendered PR description (markdown). Built in `refresh` when the detail
    /// loads so the entity persists across frames.
    description_md: Option<Entity<Markdown>>,
    diff_files: Vec<ParsedDiffFile>,
    /// Why the diff could not be fetched, shown in place of the file list so a
    /// failed load never reads as a pull request with no changes.
    diff_error: Option<SharedString>,
    /// Changed files the diff editor couldn't show, listed above it.
    skipped_diff_files: Vec<SkippedDiffFile>,
    /// Multibuffer of synthesized per-file diffs, built off the unified patch in
    /// `refresh`. The editor over it is created lazily in `render`, which has the
    /// `Window` that `Editor::for_multibuffer` requires.
    diff_multibuffer: Option<Entity<MultiBuffer>>,
    diff_editor: Option<Entity<Editor>>,
    /// Inline review threads resolved to multibuffer anchors; each thread is
    /// inserted into the diff editor as one block decoration (replies indented)
    /// when the editor is (re)built.
    comment_threads: Vec<CommentThread>,
    /// Root ids of resolved threads the user has manually expanded. Resolved
    /// threads render collapsed by default; expanding one adds it here.
    expanded_threads: HashSet<u64>,
    /// Whether the description section is expanded (collapse hides its body but
    /// keeps the action buttons).
    description_expanded: bool,
    /// Custom description body height once the user drags the resize handle;
    /// `None` uses the default max height.
    description_height: Option<Pixels>,
    /// Markdown render entities for the inline comments, kept alive and observed
    /// so the diff editor re-measures (and grows) its comment blocks once their
    /// async parsing finishes. Without this, freshly-parsed comments overflow
    /// the single row a block is initially given.
    _comment_markdowns: Vec<Entity<Markdown>>,
    _comment_md_subscriptions: Vec<Subscription>,
    /// Reloads the view when a git host is (re)connected, so an expired account
    /// the user reconnects refreshes without reopening the pull request.
    _connection_subscription: Subscription,
    error: Option<SharedString>,
    /// Set instead of `error` when a load fails with HTTP 401, so the view can
    /// offer a targeted reconnect for this host rather than a generic failure.
    auth_error_host: Option<SharedString>,
    loading: bool,
    /// True while an approve / request-changes / merge call is in flight; the
    /// header buttons disable themselves to prevent double-fires.
    in_flight_action: bool,
    /// Root comment id of the thread whose inline reply composer is open.
    reply_target: Option<u64>,
    /// Composer for the open reply; created on `start_reply`, cleared on send or
    /// cancel. Rendered inside the target thread's diff-editor block.
    reply_editor: Option<Entity<Editor>>,
    reply_in_flight: bool,
    _load_task: Option<Task<()>>,
    _action_task: Option<Task<()>>,
    _reply_task: Option<Task<()>>,
    /// Per-file maps (path, buffer, line<->row) retained from the last diff build
    /// so a gutter "+" click can be resolved back to (path, new-file line).
    diff_file_maps: Vec<DiffFileMap>,
    /// State for an open "new inline comment" composer, opened from the diff
    /// gutter "+"; distinct from the reply composer above.
    new_comment: Option<NewComment>,
    new_comment_editor: Option<Entity<Editor>>,
    new_comment_in_flight: bool,
    _new_comment_task: Option<Task<()>>,
    /// Subscription to the current diff editor for its `AddPrCommentRequested`
    /// gutter events; re-created whenever the diff editor is (re)built.
    _diff_editor_subscription: Option<Subscription>,
    /// Where to scroll the diff once it has loaded, from `reveal`.
    pending_reveal: Option<RevealTarget>,
}

/// A changed file, and optionally a line in its new version, to scroll to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevealTarget {
    pub path: String,
    pub line: Option<u32>,
}

/// An open composer for a brand-new inline review comment anchored at a diff
/// line (as opposed to a reply). `block_id` is the composer's decoration in the
/// diff editor, removed on cancel or successful submit.
struct NewComment {
    path: String,
    line: u32,
    /// Which side of the diff `line` numbers into: RIGHT for added and context
    /// lines, LEFT for deleted ones.
    side: DiffCommentSide,
    block_id: Option<CustomBlockId>,
}

impl PullRequestView {
    pub fn new(
        provider: Arc<dyn GitHostingProvider + Send + Sync>,
        remote: ParsedGitRemote,
        number: u32,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let connection_subscription =
            git::git_host_credentials::observe_connections(cx, |this, cx| this.refresh(cx));
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            provider,
            remote,
            number,
            workspace,
            detail: None,
            description_md: None,
            diff_files: Vec::new(),
            diff_error: None,
            skipped_diff_files: Vec::new(),
            diff_multibuffer: None,
            diff_editor: None,
            comment_threads: Vec::new(),
            expanded_threads: HashSet::default(),
            description_expanded: true,
            description_height: None,
            _comment_markdowns: Vec::new(),
            _comment_md_subscriptions: Vec::new(),
            _connection_subscription: connection_subscription,
            error: None,
            auth_error_host: None,
            loading: true,
            in_flight_action: false,
            reply_target: None,
            reply_editor: None,
            reply_in_flight: false,
            _load_task: None,
            _action_task: None,
            _reply_task: None,
            diff_file_maps: Vec::new(),
            new_comment: None,
            new_comment_editor: None,
            new_comment_in_flight: false,
            _new_comment_task: None,
            _diff_editor_subscription: None,
            pending_reveal: None,
        };
        this.refresh(cx);
        this
    }

    /// Whether the last load failed outright, leaving nothing to show.
    fn load_failed(&self) -> bool {
        !self.loading && (self.error.is_some() || self.auth_error_host.is_some())
    }

    /// Scrolls the diff to `target`, once it has loaded if it hasn't yet.
    pub fn reveal(&mut self, target: RevealTarget, cx: &mut Context<Self>) {
        self.pending_reveal = Some(target);
        cx.notify();
    }

    /// Opens a pull request in the active pane, or, when this workspace already
    /// has a tab for it, focuses that tab and reloads it instead of opening a
    /// duplicate.
    pub fn open_or_refresh(
        workspace: &mut Workspace,
        provider: Arc<dyn GitHostingProvider + Send + Sync>,
        remote: ParsedGitRemote,
        number: u32,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        if let Some(existing) = Self::find_open(workspace, provider.as_ref(), &remote, number, cx) {
            workspace.activate_item(&existing, true, true, window, cx);
            existing.update(cx, |view, cx| view.refresh(cx));
            return existing;
        }
        let view = cx.new(|cx| Self::new(provider, remote, number, workspace.weak_handle(), cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    }

    /// This workspace's tab for pull request `number` of `remote`, if any.
    fn find_open(
        workspace: &Workspace,
        provider: &(dyn GitHostingProvider + Send + Sync),
        remote: &ParsedGitRemote,
        number: u32,
        cx: &App,
    ) -> Option<Entity<Self>> {
        let base_url = provider.base_url();
        workspace.items_of_type::<Self>(cx).find(|view| {
            let view = view.read(cx);
            view.number == number
                && view.remote.owner == remote.owner
                && view.remote.repo == remote.repo
                && view.provider.base_url() == base_url
        })
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn remote(&self) -> &ParsedGitRemote {
        &self.remote
    }
}

/// The host and remote of the innermost repository open in `project` whose
/// working directory holds `folder`, so a nested checkout gets its own
/// remote rather than its parent's.
pub fn pull_request_host(
    project: &Project,
    folder: &std::path::Path,
    cx: &App,
) -> Result<(Arc<dyn GitHostingProvider + Send + Sync>, ParsedGitRemote)> {
    let repository = project
        .git_store()
        .read(cx)
        .repositories()
        .values()
        .filter(|repository| {
            folder.starts_with(&repository.read(cx).snapshot().work_directory_abs_path)
        })
        .max_by_key(|repository| {
            repository
                .read(cx)
                .snapshot()
                .work_directory_abs_path
                .components()
                .count()
        })
        .cloned()
        .with_context(|| {
            format!(
                "{} isn't in a git repository open in this window",
                folder.display()
            )
        })?;
    let registry = git::GitHostingProviderRegistry::try_global(cx)
        .context("no git hosting providers are available")?;
    crate::pull_request_loader::remote_candidates(repository.read(cx))
        .into_iter()
        .find_map(|url| git::parse_git_remote_url(registry.clone(), &url))
        .context("the repository's remotes aren't on a git host Lathe knows")
}

/// Opens pull request `number` of the repository holding `folder` and, when
/// `target` is set, scrolls its diff there once it loads. Fails without
/// opening anything when the repository or its host can't be found, so the
/// caller (an extension) hears why.
pub fn open_pull_request_at(
    workspace: &mut Workspace,
    folder: &std::path::Path,
    number: u32,
    target: Option<RevealTarget>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<()> {
    let (provider, remote) = pull_request_host(workspace.project().read(cx), folder, cx)?;
    // A tab that's already open (or still loading) is reused as it is, so
    // stepping through a pull request's issues scrolls straight there instead
    // of fetching the whole pull request again each time. One whose load
    // failed is retried.
    let reusable = PullRequestView::find_open(workspace, provider.as_ref(), &remote, number, cx)
        .filter(|view| !view.read(cx).load_failed());
    let view = match reusable {
        Some(view) => {
            workspace.activate_item(&view, true, true, window, cx);
            view
        }
        None => PullRequestView::open_or_refresh(workspace, provider, remote, number, window, cx),
    };
    if let Some(target) = target {
        view.update(cx, |view, cx| view.reveal(target, cx));
    }
    Ok(())
}

fn clone_remote(remote: &ParsedGitRemote) -> ParsedGitRemote {
    ParsedGitRemote {
        owner: remote.owner.clone(),
        repo: remote.repo.clone(),
    }
}

/// Fire a small status toast through the workspace if it's still alive.
/// Builds the toast message for a failed PR action, turning an HTTP 401 into a
/// clear reconnect instruction instead of a raw error string. The action's
/// surface (panel / picker) is where the reconnect button lives, so the toast
/// points there rather than carrying its own button.
/// Human-readable name for a host in error copy and reconnect prompts. Resolves
/// through the provider registry so enterprise instances get their configured
/// name, and falls back to the bare hostname, which is still more useful to the
/// reader than a generic placeholder.
pub(crate) fn host_display_name(cx: &App, host: &str) -> SharedString {
    git::git_host_credentials::GitHost::resolve(cx, host)
        .map(|resolved| SharedString::from(resolved.display_name().to_string()))
        .unwrap_or_else(|| SharedString::from(host.to_string()))
}

fn action_error_message(action: &str, error: &anyhow::Error, cx: &App) -> SharedString {
    match error.downcast_ref::<git::PullRequestAuthError>() {
        Some(auth_error) => {
            let display = host_display_name(cx, &auth_error.host);
            format!(
                "{action} failed: your {display} sign-in has expired. \
                 Reconnect from the pull request panel."
            )
            .into()
        }
        None => format!("{action} failed: {error}").into(),
    }
}

fn surface_toast<C>(workspace: &WeakEntity<Workspace>, message: SharedString, cx: &mut C)
where
    C: gpui::AppContext,
{
    workspace
        .update(cx, |workspace, cx| {
            let toast =
                StatusToast::new(message.clone(), cx, |this, _cx| this.dismiss_button(true));
            workspace.toggle_status_toast(toast, cx);
        })
        .ok();
}

#[derive(Copy, Clone, Debug)]
pub enum PullRequestViewEvent {}

impl EventEmitter<PullRequestViewEvent> for PullRequestView {}
impl EventEmitter<ItemEvent> for PullRequestView {}

impl Focusable for PullRequestView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for PullRequestView {
    type Event = PullRequestViewEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitBranch).color(Color::Muted))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match self.detail.as_ref() {
            Some(d) => format!("PR #{} — {}", d.number, d.title).into(),
            None => format!("PR #{}", self.number).into(),
        }
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Pull Request View Opened")
    }

    fn to_item_events(_event: &Self::Event, _f: &mut dyn FnMut(ItemEvent)) {}

    fn show_toolbar(&self) -> bool {
        false
    }
}

/// Extracts the `YYYY-MM-DD` calendar date from an ISO-8601 timestamp such as
/// `2026-05-19T12:34:56+00:00`, matching how the host's own UI labels PR dates.
/// Returns `None` for empty or malformed input so the header omits the chip
/// rather than rendering a partial timestamp.
fn iso_calendar_date(timestamp: &str) -> Option<SharedString> {
    let date = timestamp.split('T').next().unwrap_or_default();
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let well_formed = year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && [year, month, day]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()));
    well_formed.then(|| SharedString::from(date.to_owned()))
}

#[cfg(test)]
mod tests;
