use crate::git_integrations_menu;
use crate::pull_request_loader::{
    LoadOutcome, LoadedPullRequests, failure_summary, load_pull_request_pages, load_pull_requests,
    pull_request_repositories, remote_candidates,
};
use crate::pull_request_panel_settings::PullRequestPanelSettings;
use crate::pull_request_view::PullRequestView;
use crate::review_with_agent;
use anyhow::Result;
use fs::Fs;
use git::{
    GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote, PullRequestReviewVerdict,
    PullRequestReviewer, PullRequestState, PullRequestSummary,
};
use gpui::{
    Action, AppContext as _, AsyncWindowContext, ClipboardItem, DragMoveEvent, Empty, Entity,
    EventEmitter, FocusHandle, Focusable, MouseButton, MouseUpEvent, Pixels, ScrollHandle,
    SharedString, Subscription, Task, WeakEntity, actions,
};
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, Repository, RepositoryId},
};
use settings::{Settings, SettingsStore};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*, right_click_menu};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

mod navigation;
mod refresh;
mod rendering;
mod repo_section;
mod section_rendering;

use navigation::row_context_menu;
use rendering::{render_repo_label, render_section_header};
use repo_section::{RepoSection, SortOrder, StateFilter};

actions!(
    pull_request_panel,
    [
        /// Toggles focus on the pull request panel.
        ToggleFocus,
        /// Reloads the pull request list from the host.
        Refresh,
        /// Opens the selected pull request on the hosting provider's website.
        OpenSelectedInBrowser,
        /// Checks out the selected pull request's source branch locally.
        CheckoutSelectedBranch,
        /// Opens a dialog for creating a new pull request from the current branch.
        CreatePullRequest,
    ]
);

const PR_PANEL_KEY: &str = "PullRequestPanel";
const ROW_HEIGHT_REMS: f32 = 2.4;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<PullRequestPanel>(window, cx);
    });
}

/// Why a reload is happening, which decides whether it is allowed to disturb
/// what is currently on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshMode {
    /// The user asked for it (opening the panel, the Refresh action, changing a
    /// filter). Clearing the list and showing a spinner or an error is correct
    /// feedback here.
    Interactive,
    /// The auto-refresh timer asked for it. The user did not, so the list must
    /// not flicker, shrink, or be replaced by an error page.
    Background,
}

#[derive(Clone)]
enum LoadState {
    Idle,
    Loading,
    Loaded(LoadedPullRequests),
    NoHost {
        reason: SharedString,
        /// Set when an account for this host would make the list load.
        connect_host: Option<String>,
    },
    Failed(FailureMessage),
    /// A pull-request call returned HTTP 401; the stored credential for `host`
    /// is expired or invalid, so the user is offered a targeted reconnect.
    AuthExpired {
        host: SharedString,
    },
}

/// A load failure split into a one-line summary the user can act on and the
/// underlying error text, which is kept behind a disclosure rather than rendered
/// as the primary message. Raw `anyhow` chains are useful for a bug report and
/// actively unhelpful as headline copy.
#[derive(Clone)]
struct FailureMessage {
    summary: SharedString,
    detail: SharedString,
}

impl FailureMessage {
    fn from_error(error: &anyhow::Error) -> FailureMessage {
        let detail: SharedString = format!("{error:#}").into();
        let summary = failure_summary(error);
        FailureMessage { summary, detail }
    }
}

/// A failure from a background refresh.
///
/// Deliberately separate from `LoadState::Failed` / `LoadState::AuthExpired`:
/// those replace the list, which is the right answer when the user asked for a
/// reload and got nothing. A timer-driven failure instead leaves the previous
/// results on screen and raises this as a banner above them, because the list
/// is still real, it is just no longer known to be current.
#[derive(Clone)]
enum BackgroundFailure {
    /// The stored credential for `host` expired. Recoverable by reconnecting,
    /// and worth saying so loudly: every later refresh will fail the same way
    /// until it is fixed.
    AuthExpired {
        host: SharedString,
    },
    Other(FailureMessage),
}

/// One rendered entry in the flattened PR list. Section headers and PR rows
/// share the list so the whole panel scrolls as a single uniform list; headers
/// occupy a full row so every entry keeps the uniform height the list requires.
#[derive(Clone)]
enum PanelRow {
    Header(SharedString),
    PullRequest(PullRequestSummary),
    /// Trailing row that fetches the next page when activated.
    LoadMore,
}

impl PanelRow {
    /// Whether the keyboard cursor can land on this row. Headers are labels and
    /// are skipped when moving through the list.
    fn is_selectable(&self) -> bool {
        !matches!(self, PanelRow::Header(_))
    }

    fn pull_request(&self) -> Option<&PullRequestSummary> {
        match self {
            PanelRow::PullRequest(summary) => Some(summary),
            _ => None,
        }
    }
}

pub struct PullRequestPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    /// One section per workspace repository, ordered by display name.
    sections: Vec<RepoSection>,
    /// Repository sections whose pull request lists are hidden.
    collapsed_sections: HashSet<RepositoryId>,
    /// Heights the user dragged sections to. Sections without one share the
    /// leftover space, and the last expanded section always takes whatever
    /// remains so the panel never ends in a gap.
    section_heights: HashMap<RepositoryId, Pixels>,
    filter: StateFilter,
    sort: SortOrder,
    /// When set, restrict the lists to PRs the connected account is a requested
    /// reviewer of. Combines with `filter` (the state selection).
    reviewing: bool,
    /// Keyboard cursor, as an index into `sections` and an index into that
    /// section's `rows`.
    selected: Option<(usize, usize)>,
    /// The pull request most recently opened from this panel; marked in the list
    /// so the row matching the visible tab stays identifiable after the cursor
    /// moves.
    opened_pr: Option<(RepositoryId, u32)>,
    /// Whether the dock is currently showing this panel. Drives the
    /// auto-refresh timer: polling a panel nobody is looking at spends the
    /// host's rate limit for no benefit.
    active: bool,
    _subscriptions: Vec<Subscription>,
    _auto_refresh_task: Option<Task<()>>,
}

impl PullRequestPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        _window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let fs = project.read(cx).fs().clone();
        let git_store = project.read(cx).git_store().clone();
        let workspace_weak = workspace.weak_handle();
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            let subscriptions = vec![
                cx.subscribe(&git_store, Self::on_git_store_event),
                // Reload when a host is connected or disconnected, so a
                // reconnected account leaves the AuthExpired state without the
                // user reopening the panel.
                git::git_host_credentials::observe_connections(cx, |this, cx| {
                    for section in &mut this.sections {
                        section.host_context = None;
                    }
                    this.refresh_all(cx);
                }),
                cx.observe_global::<SettingsStore>(|this, cx| {
                    this.restart_auto_refresh(cx);
                }),
            ];
            let mut this = Self {
                workspace: workspace_weak,
                project,
                fs,
                focus_handle,
                sections: Vec::new(),
                collapsed_sections: HashSet::default(),
                section_heights: HashMap::new(),
                filter: StateFilter::Open,
                sort: SortOrder::RecentlyUpdated,
                reviewing: false,
                selected: None,
                opened_pr: None,
                active: false,
                _subscriptions: subscriptions,
                _auto_refresh_task: None,
            };
            this.sync_sections(cx);
            this
        })
    }

    fn section_index(&self, id: RepositoryId) -> Option<usize> {
        self.sections.iter().position(|section| section.id == id)
    }

    fn toggle_section_collapsed(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(&id) {
            self.collapsed_sections.insert(id);
            if self.selected.is_some_and(|(section_index, _)| {
                self.sections
                    .get(section_index)
                    .is_some_and(|section| section.id == id)
            }) {
                self.selected = None;
            }
        }
        cx.notify();
    }

    /// Re-sorts every section in place, keeping the cursor on the same pull
    /// request. Used when the sort order changes, which never refetches.
    fn rebuild_all_rows(&mut self) {
        let selected = self.selected_key();
        let sort = self.sort;
        for section in &mut self.sections {
            section.rebuild_rows(sort);
        }
        self.restore_selection(selected);
    }

    /// The repository and pull request the cursor is on, used to put it back
    /// where it was after the rows underneath it are rebuilt.
    fn selected_key(&self) -> Option<(RepositoryId, u32)> {
        let (section_index, row_index) = self.selected?;
        let section = self.sections.get(section_index)?;
        let number = section.rows.get(row_index)?.pull_request()?.number;
        Some((section.id, number))
    }

    fn restore_selection(&mut self, key: Option<(RepositoryId, u32)>) {
        if let Some((id, number)) = key
            && let Some(section_index) = self.section_index(id)
            && let Some(row_index) = self.sections[section_index].rows.iter().position(|row| {
                row.pull_request()
                    .is_some_and(|summary| summary.number == number)
            })
        {
            self.selected = Some((section_index, row_index));
            return;
        }
        self.clamp_selection();
    }

    /// Keeps the cursor on a real, selectable row after sections or rows change.
    fn clamp_selection(&mut self) {
        let Some((section_index, row_index)) = self.selected else {
            return;
        };
        let Some(section) = self.sections.get(section_index) else {
            self.selected = None;
            return;
        };
        if self.collapsed_sections.contains(&section.id) {
            self.selected = None;
            return;
        }
        if section
            .rows
            .get(row_index)
            .is_some_and(PanelRow::is_selectable)
        {
            return;
        }
        // The row moved or went away; land on the nearest selectable row in the
        // same section rather than throwing the cursor back to the top.
        self.selected = section
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.is_selectable())
            .min_by_key(|(index, _)| index.abs_diff(row_index))
            .map(|(index, _)| (section_index, index));
    }

    fn total(&self) -> usize {
        self.sections.iter().map(RepoSection::total).sum()
    }

    fn surface_error(&self, action: &str, error: &anyhow::Error, cx: &mut Context<Self>) {
        let message: SharedString = format!("{action}: {error:#}").into();
        self.workspace
            .update(cx, |workspace, cx| {
                let toast = notifications::status_toast::StatusToast::new(
                    message.clone(),
                    cx,
                    |this, _cx| this.dismiss_button(true),
                );
                workspace.toggle_status_toast(toast, cx);
            })
            .ok();
    }
}

/// Records the `updated_at` of every PR in `loaded`, inserting into `updated`
/// any whose timestamp moved since it was last seen.
///
/// On the first load nothing is flagged: no PR has a prior `updated_at`
/// recorded, so the comparison cannot fire. That is what keeps opening the
/// panel from lighting up every row at once.
///
/// Entries are never pruned for PRs that drop out of the response. A PR leaves
/// the list whenever the state filter changes, and dropping its seen-state
/// would silently clear an unread mark the user has not looked at yet. The map
/// is bounded by the number of PRs in the repository.
fn note_updated_pull_requests(
    last_seen: &mut HashMap<u32, SharedString>,
    updated: &mut HashSet<u32>,
    loaded: &LoadedPullRequests,
) {
    for summary in loaded.authored.iter().chain(loaded.others.iter()) {
        if let Some(previous) = last_seen.get(&summary.number)
            && previous != &summary.updated_at
        {
            updated.insert(summary.number);
        }
        last_seen.insert(summary.number, summary.updated_at.clone());
    }
}

/// Removes from `updated` every PR whose cached reviewer list carries the
/// viewer's own approval or requested changes.
///
/// Submitting a review is itself an update on the host, so a PR the user has
/// just ruled on comes back with a moved `updated_at` and lights up for the
/// user's own action. Having a verdict on record also means the row has been
/// looked at, which is what the indicator is there to say. A comment-only
/// review is left flagged: it settles nothing, so the row is still worth
/// returning to.
fn clear_updated_for_own_verdict(
    updated: &mut HashSet<u32>,
    reviewers: &HashMap<u32, (SharedString, Vec<PullRequestReviewer>)>,
) {
    updated.retain(|number| {
        let verdict = reviewers
            .get(number)
            .and_then(|(_, reviewers)| reviewers.iter().find(|reviewer| reviewer.is_me))
            .and_then(|reviewer| reviewer.verdict);
        !matches!(
            verdict,
            Some(PullRequestReviewVerdict::Approve | PullRequestReviewVerdict::RequestChanges)
        )
    });
}

impl Focusable for PullRequestPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for PullRequestPanel {}

#[cfg(test)]
mod tests;

struct SectionResizeDrag(RepositoryId);

impl Render for PullRequestPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_bg = cx.theme().colors().panel_background;
        let header = self.render_header(window, cx).into_any_element();

        let body = if self.sections.is_empty() {
            Self::render_message(
                "No repositories open",
                Color::Muted,
                Some("Open a folder that is a git repository to see its pull requests.".into()),
            )
            .into_any_element()
        } else {
            let last = self.sections.len() - 1;
            let last_expanded = self
                .sections
                .iter()
                .rposition(|section| !self.collapsed_sections.contains(&section.id));
            let mut children = Vec::with_capacity(self.sections.len() * 2);
            for index in 0..self.sections.len() {
                children.push(self.render_section(index, Some(index) == last_expanded, cx));
                if index == last {
                    continue;
                }
                let id = self.sections[index].id;
                let resizable = !self.collapsed_sections.contains(&id)
                    && last_expanded.is_some_and(|last_expanded| index < last_expanded);
                children.push(if resizable {
                    Self::render_section_resize_handle(id, cx)
                } else {
                    div()
                        .flex_none()
                        .h_px()
                        .w_full()
                        .bg(cx.theme().colors().border)
                        .into_any_element()
                });
            }
            v_flex()
                .flex_1()
                .min_h_0()
                .children(children)
                .into_any_element()
        };

        v_flex()
            .key_context("PullRequestPanel")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_previous))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_secondary_confirm))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_open_selected_in_browser))
            .on_action(cx.listener(Self::on_checkout_selected_branch))
            .size_full()
            .bg(panel_bg)
            .child(header)
            .child(body)
    }
}

impl Panel for PullRequestPanel {
    fn persistent_name() -> &'static str {
        PR_PANEL_KEY
    }

    fn panel_key() -> &'static str {
        PR_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        PullRequestPanelSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.pull_request_panel.get_or_insert_default().dock = Some(position.into());
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        PullRequestPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<ui::IconName> {
        PullRequestPanelSettings::get_global(cx)
            .button
            .then_some(ui::IconName::PullRequest)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Pull Requests")
    }

    fn icon_label(&self, _: &Window, _cx: &App) -> Option<String> {
        match self.total() {
            0 => None,
            total => Some(total.to_string()),
        }
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            // What is on screen was last accurate when the panel was hidden,
            // which may have been hours ago. Reload immediately rather than
            // making the user wait out a full interval for a correct list.
            self.background_refresh_all(cx);
        }
        self.restart_auto_refresh(cx);
    }

    fn activation_priority(&self) -> u32 {
        // Must be unique across all registered panels (dock.rs panics in debug
        // builds otherwise). 5 collides with CollabPanel; 4 is a free slot.
        4
    }
}
