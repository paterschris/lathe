//! Repository sections, and the state filters and sort orders they list pull requests by.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StateFilter {
    Open,
    Closed,
    Merged,
    All,
}

impl StateFilter {
    pub(super) fn label(&self) -> &'static str {
        match self {
            StateFilter::Open => "Open",
            StateFilter::Closed => "Closed",
            StateFilter::Merged => "Merged",
            StateFilter::All => "All",
        }
    }

    pub(super) fn states(&self) -> Option<Vec<PullRequestState>> {
        match self {
            StateFilter::Open => Some(vec![PullRequestState::Open]),
            StateFilter::Closed => Some(vec![PullRequestState::Closed]),
            StateFilter::Merged => Some(vec![PullRequestState::Merged]),
            StateFilter::All => None,
        }
    }
}

/// How the list is ordered. The host returns rows in its own order, which is
/// only ever "recently updated"; sorting client-side keeps every option cheap
/// because the whole loaded page is already in memory.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SortOrder {
    RecentlyUpdated,
    Newest,
    Oldest,
    Title,
}

impl SortOrder {
    pub(super) const ALL: [SortOrder; 4] = [
        SortOrder::RecentlyUpdated,
        SortOrder::Newest,
        SortOrder::Oldest,
        SortOrder::Title,
    ];

    pub(super) fn label(&self) -> &'static str {
        match self {
            SortOrder::RecentlyUpdated => "Recently updated",
            SortOrder::Newest => "Newest",
            SortOrder::Oldest => "Oldest",
            SortOrder::Title => "Title",
        }
    }

    fn apply(&self, summaries: &mut [PullRequestSummary]) {
        match self {
            // The host already returns updated-descending; keep that order so
            // the default costs nothing and matches the host's own list.
            SortOrder::RecentlyUpdated => {}
            SortOrder::Newest => summaries.sort_by_key(|summary| std::cmp::Reverse(summary.number)),
            SortOrder::Oldest => summaries.sort_by_key(|summary| summary.number),
            SortOrder::Title => {
                summaries.sort_by_key(|summary| summary.title.to_lowercase());
            }
        }
    }
}

/// One repository's slice of the panel. Every repository open in the workspace
/// gets a section of its own, each with an independent host, load state, paging
/// cursor and scroll position, so all of them are visible at once instead of the
/// panel following whichever repository happens to be active.
pub(super) struct RepoSection {
    pub(super) id: RepositoryId,
    pub(super) display_name: SharedString,
    pub(super) repository: Entity<Repository>,
    pub(super) state: LoadState,
    pub(super) host_context: Option<(Arc<dyn GitHostingProvider + Send + Sync>, ParsedGitRemote)>,
    /// The flattened list this section renders, rebuilt whenever its loaded set
    /// changes. Held in state rather than computed in `render` so the keyboard
    /// cursor has a stable set of indices to move through.
    pub(super) rows: Vec<PanelRow>,
    pub(super) scroll_handle: ScrollHandle,
    /// Highest page fetched so far. "Load more" asks for the next one.
    pub(super) loaded_pages: u32,
    pub(super) loading_more: bool,
    /// Cached reviewer lists, keyed by PR number and validated against the
    /// `updated_at` the list reported. Surviving a refresh is the point: without
    /// it every reload re-fetches one request per PR, which is the panel's
    /// heaviest source of API traffic.
    pub(super) reviewers: HashMap<u32, (SharedString, Vec<PullRequestReviewer>)>,
    /// True until the repository has reported at least one remote. A repository
    /// exists in the git store before its remote URLs are scanned, so the first
    /// resolve can legitimately find nothing; this is what makes the panel retry
    /// on repository updates, and what makes it stop once there is something to
    /// query.
    pub(super) awaiting_remotes: bool,
    /// The `updated_at` this panel last observed for each PR number. Seeded on
    /// the first successful load and updated on every load after it, so a
    /// background refresh can tell a genuinely changed PR from one that merely
    /// came back in the response again.
    /// Set when a background refresh fails, cleared by the next success. Shown
    /// as a banner over the retained list rather than replacing it.
    pub(super) background_failure: Option<BackgroundFailure>,
    last_seen_updated_at: HashMap<u32, SharedString>,
    /// PRs whose `updated_at` moved since this panel last saw them, and which
    /// the user has not opened yet. Purely a display hint; it never affects
    /// which PRs are fetched or shown.
    pub(super) updated_since_seen: HashSet<u32>,
    pub(super) _load_task: Option<Task<()>>,
    pub(super) _enrich_task: Option<Task<()>>,
}

impl RepoSection {
    pub(super) fn new(
        id: RepositoryId,
        display_name: SharedString,
        repository: Entity<Repository>,
    ) -> Self {
        Self {
            id,
            display_name,
            repository,
            state: LoadState::Idle,
            host_context: None,
            rows: Vec::new(),
            scroll_handle: ScrollHandle::default(),
            loaded_pages: 0,
            loading_more: false,
            reviewers: HashMap::new(),
            awaiting_remotes: true,
            background_failure: None,
            last_seen_updated_at: HashMap::new(),
            updated_since_seen: HashSet::default(),
            _load_task: None,
            _enrich_task: None,
        }
    }

    pub(super) fn total(&self) -> usize {
        match &self.state {
            LoadState::Loaded(loaded) => loaded.total(),
            _ => 0,
        }
    }

    pub(super) fn is_authored(&self, number: u32) -> bool {
        match &self.state {
            LoadState::Loaded(loaded) => loaded
                .authored
                .iter()
                .any(|summary| summary.number == number),
            _ => false,
        }
    }

    pub(super) fn reviewers_for(&self, number: u32) -> Option<&Vec<PullRequestReviewer>> {
        self.reviewers.get(&number).map(|(_, reviewers)| reviewers)
    }

    /// The connected account's own latest verdict on a PR, derived from the
    /// cached reviewer list (the `is_me` entry). `None` while reviewers are
    /// still loading, when the viewer has not reviewed, or when the host does
    /// not report reviewers.
    pub(super) fn my_verdict(&self, number: u32) -> Option<PullRequestReviewVerdict> {
        self.reviewers_for(number)?
            .iter()
            .find(|reviewer| reviewer.is_me)
            .and_then(|reviewer| reviewer.verdict)
    }

    /// Rebuilds the flattened row list from this section's load state, applying
    /// the panel-wide sort. Returns the pull request the cursor was on before
    /// the rebuild so the caller can restore it.
    /// Folds a freshly loaded set into this section's seen-state, flagging any
    /// PR whose `updated_at` moved since the last observation.
    pub(super) fn note_loaded(&mut self, loaded: &LoadedPullRequests) {
        note_updated_pull_requests(
            &mut self.last_seen_updated_at,
            &mut self.updated_since_seen,
            loaded,
        );
    }

    pub(super) fn is_updated_since_seen(&self, number: u32) -> bool {
        self.updated_since_seen.contains(&number)
    }

    /// Drops the updated indicator from every flagged PR the viewer has already
    /// ruled on, using the reviewer lists cached so far.
    pub(super) fn clear_updated_for_own_verdict(&mut self) {
        clear_updated_for_own_verdict(&mut self.updated_since_seen, &self.reviewers);
    }

    pub(super) fn rebuild_rows(&mut self, sort: SortOrder) {
        let mut rows = Vec::new();
        if let LoadState::Loaded(loaded) = &self.state {
            let mut others = loaded.others.clone();
            let mut authored = loaded.authored.clone();
            sort.apply(&mut others);
            sort.apply(&mut authored);

            if !authored.is_empty() && !others.is_empty() {
                rows.push(PanelRow::Header("Other pull requests".into()));
            }
            rows.extend(others.into_iter().map(PanelRow::PullRequest));
            if loaded.may_have_more {
                rows.push(PanelRow::LoadMore);
            }
            if !authored.is_empty() {
                rows.push(PanelRow::Header("Created by you".into()));
                rows.extend(authored.into_iter().map(PanelRow::PullRequest));
            }
        }
        self.rows = rows;
    }

    pub(super) fn remote_candidates(&self, cx: &App) -> Vec<String> {
        remote_candidates(self.repository.read(cx))
    }
}
