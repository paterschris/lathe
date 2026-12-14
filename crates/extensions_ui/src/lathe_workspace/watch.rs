//! Telling extensions when watched files change: which changes count,
//! and collecting them into deliveries.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use collections::HashSet;
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{LatheFileChange, LatheFileChangeKind};
use extension_host::wasm_host::lathe_workspace::PendingFileChanges;
use gpui::{App, Context, Global, Task, WeakEntity};
use project::{PathChange, Project, UpdatedEntriesSet, Worktree, WorktreeId};
use util::rel_path::RelPath;

use super::paths::{is_eligible_file, location_in};

/// How long file changes must pause before extensions hear about them.
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(300);

/// The longest a change waits while files keep changing.
const CHANGE_MAX_DELAY: Duration = Duration::from_secs(2);

/// The most changes collected between deliveries, before extensions'
/// globs narrow them down. Past it, changes are dropped and every watching
/// extension is told its batch is incomplete.
const MAX_COLLECTED_CHANGES: usize = 50_000;

pub(super) struct LatheWorkspaceState {
    pub(super) projects: Vec<WeakEntity<Project>>,
    /// Each folder's path with symlinks resolved, which is what symlink
    /// targets are compared against. Filled in shortly after a folder is
    /// added; until then a folder's own path stands in.
    canonical_roots: collections::HashMap<WorktreeId, Arc<Path>>,
    changes: PendingFileChanges,
    first_change_at: Option<Instant>,
    pending: Option<Task<()>>,
}

impl Default for LatheWorkspaceState {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            canonical_roots: Default::default(),
            changes: PendingFileChanges::with_limit(MAX_COLLECTED_CHANGES),
            first_change_at: None,
            pending: None,
        }
    }
}

impl Global for LatheWorkspaceState {}

pub fn init(cx: &mut App) {
    cx.set_global(LatheWorkspaceState::default());
    if let Some(store) = ExtensionStore::try_global(cx) {
        cx.observe(&store, |store, cx| {
            if !store.read(cx).has_lathe_files_to_redeliver() {
                return;
            }
            store
                .update(cx, |store, cx| store.redeliver_lathe_files(cx))
                .detach();
        })
        .detach();
    }
    cx.observe_new(|project: &mut Project, _window, cx| {
        if !project.is_local() {
            return;
        }
        let this = cx.weak_entity();
        let state = cx.global_mut::<LatheWorkspaceState>();
        state.projects.retain(|project| project.upgrade().is_some());
        state.projects.push(this);
        cx.on_release(|project, cx| {
            let worktree_ids = project
                .worktrees(cx)
                .map(|worktree| worktree.read(cx).id())
                .collect::<Vec<_>>();
            if cx.has_global::<LatheWorkspaceState>() {
                let roots = &mut cx.global_mut::<LatheWorkspaceState>().canonical_roots;
                for worktree_id in worktree_ids {
                    roots.remove(&worktree_id);
                }
            }
        })
        .detach();
        // Tracked only while some extension watches files; learned afresh
        // from the worktree on the first change after one starts.
        let eligible = Rc::new(RefCell::new(EligibleFiles::default()));
        let worktree_ids = project
            .worktrees(cx)
            .map(|worktree| worktree.read(cx).id())
            .collect::<Vec<_>>();
        for worktree_id in worktree_ids {
            follow_worktree_root(project, worktree_id, eligible.clone(), cx);
        }
        cx.subscribe_self(move |project, event, cx| match event {
            project::Event::WorktreeUpdatedEntries(worktree_id, changes) => {
                // Nobody watching: track nothing, so projects pay nothing
                // for a feature no extension uses.
                let wants = ExtensionStore::try_global(cx)
                    .is_some_and(|store| store.read(cx).wants_lathe_file_changes());
                if !wants {
                    eligible.borrow_mut().clear();
                    return;
                }
                let Some(worktree) = project.worktree_for_id(*worktree_id, cx) else {
                    return;
                };
                let worktree = worktree.read(cx);
                if !worktree.is_visible() {
                    return;
                }
                let root = canonical_root(worktree, cx);
                let found = {
                    let mut eligible = eligible.borrow_mut();
                    if !eligible.has(*worktree_id) {
                        // The first change since an extension started
                        // watching: learn what's there now. A file deleted
                        // in this batch can't be told apart any more, so it
                        // isn't reported; the extension read what it needed
                        // when it started anyway.
                        eligible.resync_before(worktree, &root, changes);
                    }
                    eligible.apply(worktree, &root, changes)
                };
                note_changes(found, cx);
            }
            project::Event::WorktreeAdded(worktree_id) => {
                follow_worktree_root(project, *worktree_id, eligible.clone(), cx);
            }
            project::Event::WorktreeRemoved(worktree_id) => {
                eligible.borrow_mut().forget(*worktree_id);
                cx.global_mut::<LatheWorkspaceState>()
                    .canonical_roots
                    .remove(worktree_id);
            }
            _ => {}
        })
        .detach();
    })
    .detach();
}

/// Learns a folder's real path now and again whenever the folder moves:
/// a moved folder keeps its worktree, and the project doesn't pass the
/// worktree's move on.
fn follow_worktree_root(
    project: &Project,
    worktree_id: WorktreeId,
    eligible: Rc<RefCell<EligibleFiles>>,
    cx: &mut Context<Project>,
) {
    let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
        return;
    };
    cx.subscribe(&worktree, {
        let eligible = eligible.clone();
        move |project, _, event, cx| {
            if let worktree::Event::UpdatedRootAbsPath { .. } = event {
                // The old real path is wrong now; the folder's own path
                // stands in until the new one is known.
                cx.global_mut::<LatheWorkspaceState>()
                    .canonical_roots
                    .remove(&worktree_id);
                learn_canonical_root(project, worktree_id, eligible.clone(), cx);
            }
        }
    })
    .detach();
    learn_canonical_root(project, worktree_id, eligible, cx);
}

/// Looks up a folder's path with symlinks resolved, then re-checks its
/// files against it: symlinks among them were judged against the folder's
/// own path until now.
fn learn_canonical_root(
    project: &Project,
    worktree_id: WorktreeId,
    eligible: Rc<RefCell<EligibleFiles>>,
    cx: &mut Context<Project>,
) {
    let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
        return;
    };
    let abs_path = worktree.read(cx).abs_path();
    let fs = project.fs().clone();
    cx.spawn(async move |project, cx| {
        let Ok(root) = fs.canonicalize(&abs_path).await else {
            return;
        };
        let root: Arc<Path> = root.into();
        project
            .update(cx, |project, cx| {
                let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
                    return;
                };
                // Moved again meanwhile: a later lookup has the right path.
                if worktree.read(cx).abs_path() != abs_path {
                    return;
                }
                cx.global_mut::<LatheWorkspaceState>()
                    .canonical_roots
                    .insert(worktree_id, root.clone());
                // Nothing to re-check while nobody watches: tracking starts
                // over with the real path once someone does.
                let mut eligible = eligible.borrow_mut();
                if eligible.has(worktree_id) {
                    eligible.resync(worktree.read(cx), &root);
                }
            })
            .ok();
    })
    .detach();
}

/// A folder's path with symlinks resolved, or its own path until that's
/// known.
pub(super) fn canonical_root(worktree: &Worktree, cx: &App) -> Arc<Path> {
    cx.try_global::<LatheWorkspaceState>()
        .and_then(|state| state.canonical_roots.get(&worktree.id()).cloned())
        .unwrap_or_else(|| worktree.abs_path())
}

/// The files in a project that extensions may hear about, by path, kept
/// only while some extension watches files. A deleted entry is gone from the worktree by the time its event arrives,
/// so this is how a deletion is told apart from that of a folder, or of an
/// ignored, external or private file, none of which are reported. Keyed by
/// path, not entry: a renamed file keeps its entry, and its removal and
/// addition arrive in path order, either one first.
#[derive(Default)]
pub(super) struct EligibleFiles(collections::HashMap<WorktreeId, HashSet<Arc<RelPath>>>);

impl EligibleFiles {
    pub(super) fn forget(&mut self, worktree_id: WorktreeId) {
        self.0.remove(&worktree_id);
    }

    /// Stops tracking every folder.
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether a folder's files are being tracked.
    pub(super) fn has(&self, worktree_id: WorktreeId) -> bool {
        self.0.contains_key(&worktree_id)
    }

    /// Starts tracking from what's in the worktree now, just before
    /// [`Self::apply`] is given `changes`, which the worktree already
    /// reflects: files those added are left for it to report as created.
    pub(super) fn resync_before(
        &mut self,
        worktree: &Worktree,
        root: &Path,
        changes: &UpdatedEntriesSet,
    ) {
        self.resync(worktree, root);
        let eligible = self.0.entry(worktree.id()).or_default();
        for (path, _, change) in changes.iter() {
            if *change == PathChange::Added {
                eligible.remove(path);
            }
        }
    }

    /// Starts over from what's in the worktree now, reporting nothing.
    pub(super) fn resync(&mut self, worktree: &Worktree, root: &Path) {
        let eligible = worktree
            .files(false, 0)
            .filter(|entry| is_eligible_file(worktree, root, entry))
            .map(|entry| entry.path.clone())
            .collect();
        self.0.insert(worktree.id(), eligible);
    }

    /// Records `changes` and returns what to tell extensions about them.
    pub(super) fn apply(
        &mut self,
        worktree: &Worktree,
        root: &Path,
        changes: &UpdatedEntriesSet,
    ) -> Vec<LatheFileChange> {
        let eligible = self.0.entry(worktree.id()).or_default();
        let mut found = Vec::new();
        for (path, entry_id, change) in changes.iter() {
            let was_eligible = eligible.remove(path);
            if *change == PathChange::Removed {
                if was_eligible {
                    found.push(LatheFileChange {
                        location: location_in(worktree, path),
                        kind: LatheFileChangeKind::Deleted,
                    });
                }
                continue;
            }
            let is_eligible = worktree.entry_for_path(path).is_some_and(|entry| {
                entry.id == *entry_id && is_eligible_file(worktree, root, entry)
            });
            if !is_eligible {
                // A file that became ignored or private is gone as far as
                // extensions can tell.
                if was_eligible {
                    found.push(LatheFileChange {
                        location: location_in(worktree, path),
                        kind: LatheFileChangeKind::Deleted,
                    });
                }
                continue;
            }
            eligible.insert(path.clone());
            let kind = match change {
                // The initial scan finds what was already there.
                PathChange::Loaded => continue,
                PathChange::Added => LatheFileChangeKind::Created,
                PathChange::Updated | PathChange::AddedOrUpdated if was_eligible => {
                    LatheFileChangeKind::Changed
                }
                PathChange::Updated | PathChange::AddedOrUpdated => LatheFileChangeKind::Created,
                PathChange::Removed => unreachable!("handled above"),
            };
            found.push(LatheFileChange {
                location: location_in(worktree, path),
                kind,
            });
        }
        found
    }
}

fn note_changes(changes: Vec<LatheFileChange>, cx: &mut App) {
    if changes.is_empty() {
        return;
    }
    let now = cx.background_executor().now();
    let state = cx.global_mut::<LatheWorkspaceState>();
    for change in changes {
        state.changes.push(change);
    }
    let first_change_at = *state.first_change_at.get_or_insert(now);
    let since_first = now.saturating_duration_since(first_change_at);
    let delay = CHANGE_DEBOUNCE.min(CHANGE_MAX_DELAY.saturating_sub(since_first));
    let pending = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(deliver_changes);
    });
    cx.global_mut::<LatheWorkspaceState>().pending = Some(pending);
}

fn deliver_changes(cx: &mut App) {
    let state = cx.global_mut::<LatheWorkspaceState>();
    let changes = std::mem::replace(
        &mut state.changes,
        PendingFileChanges::with_limit(MAX_COLLECTED_CHANGES),
    );
    state.first_change_at = None;
    state.pending = None;
    if changes.is_empty() {
        return;
    }
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let (changes, truncated) = changes.into_batch();
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(changes, truncated, cx)
        })
        .detach();
}
