//! Change marks for buffers that have no git diff of their own: files outside
//! a git repository and unsaved scratch buffers.

use std::{mem, pin::pin, sync::Arc, time::Duration};

use buffer_diff::{BufferDiff, RestoreDiffOperations};
use clock::Global;
use collections::HashMap;
use futures::{FutureExt as _, select_biased};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EntityId, Subscription, Task,
    WeakEntity,
};
use language::{Buffer, BufferEvent};
use project::project_settings::ProjectSettings;
use settings::{GitGutterSetting, Settings};
use text::BufferId;
use util::ResultExt as _;

use crate::Editor;

/// Matches the lower bound the git gutter puts on `git.gutter_debounce`.
const MIN_DEBOUNCE: Duration = Duration::from_millis(50);
/// Recalculate at least this often while the buffer keeps changing, so the
/// marks keep up with continuous typing.
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(1);

/// Compares a buffer against a baseline text that isn't stored in git.
///
/// Every editor showing the buffer shares one of these, so that opening a
/// second editor doesn't reset the baseline to the buffer's current contents.
pub(crate) struct LocalChangeDiff {
    buffer: Entity<Buffer>,
    diff: Entity<BufferDiff>,
    baseline: Arc<str>,
    /// Whether the diff's base text buffer is out of date with `baseline` (or
    /// with the buffer's language), as opposed to only the buffer having been
    /// edited.
    base_text_changed: bool,
    _subscriptions: Vec<Subscription>,
    _recalculate_task: Task<()>,
}

impl LocalChangeDiff {
    fn new(
        buffer: Entity<Buffer>,
        baseline: Arc<str>,
        baseline_matches_buffer: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = buffer.read(cx).snapshot();
        let language = snapshot.language().cloned();
        let language_registry = buffer.read(cx).language_registry();
        let diff = cx.new(|cx| {
            // A clean buffer has no hunks, so there's nothing to compute yet.
            let mut diff = if baseline_matches_buffer {
                BufferDiff::new_unchanged(&snapshot.text, language, language_registry, cx)
            } else {
                BufferDiff::new(&snapshot.text, language, language_registry, cx)
            };
            diff.set_operations(Arc::new(RestoreDiffOperations));
            diff
        });

        let (mut changes_tx, mut changes_rx) = watch::channel(());
        let buffer_subscription =
            cx.subscribe(&buffer, move |this, buffer, event, cx| match event {
                BufferEvent::Edited { .. } => {
                    changes_tx.send(()).log_err();
                }
                BufferEvent::Saved | BufferEvent::Reloaded => {
                    this.baseline = saved_text(buffer.read(cx)).into();
                    this.base_text_changed = true;
                    changes_tx.send(()).log_err();
                }
                BufferEvent::LanguageChanged(_) => {
                    let language = buffer.read(cx).language().cloned();
                    let base_text_buffer = this.diff.read(cx).base_text_buffer().clone();
                    base_text_buffer.update(cx, |base_text_buffer, cx| {
                        base_text_buffer.set_language_async(language, cx)
                    });
                    this.base_text_changed = true;
                    changes_tx.send(()).log_err();
                }
                _ => {}
            });

        let buffer_id = snapshot.remote_id();
        let entity_id = cx.entity_id();
        let release_subscription = cx.on_release(move |_, cx| {
            unregister_local_change_diff(buffer_id, entity_id, cx);
        });

        let recalculate_task = cx.spawn(async move |this, cx| {
            if !baseline_matches_buffer {
                let Ok(task) = this.update(cx, |this, cx| this.recalculate(cx)) else {
                    return;
                };
                task.await;
            }

            while changes_rx.recv().await.is_ok() {
                let debounce = cx.update(|cx| ProjectSettings::get_global(cx).git.gutter_debounce);
                if debounce > 0 {
                    let debounce = Duration::from_millis(debounce).max(MIN_DEBOUNCE);
                    let mut deadline = cx
                        .background_executor()
                        .timer(debounce.max(MAX_DEBOUNCE_WAIT))
                        .fuse();
                    loop {
                        let mut timer = cx.background_executor().timer(debounce).fuse();
                        let mut recv = pin!(changes_rx.recv().fuse());
                        select_biased! {
                            _ = deadline => break,
                            _ = timer => break,
                            result = recv => {
                                if result.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }

                let Ok(task) = this.update(cx, |this, cx| this.recalculate(cx)) else {
                    return;
                };
                task.await;
            }
        });

        Self {
            buffer,
            diff,
            baseline,
            base_text_changed: !baseline_matches_buffer,
            _subscriptions: vec![buffer_subscription, release_subscription],
            _recalculate_task: recalculate_task,
        }
    }

    fn recalculate(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let snapshot = self.buffer.read(cx).text_snapshot();
        let baseline = self.baseline.clone();
        if mem::take(&mut self.base_text_changed) {
            return self.diff.update(cx, |diff, cx| {
                diff.set_base_text(Some(baseline), snapshot, cx)
            });
        }

        // Only the buffer changed, so the base text buffer can be reused as is.
        let update = self.diff.update(cx, |diff, cx| {
            let base_text = diff.base_text(cx);
            diff.update_diff(snapshot, &base_text, Some(baseline), cx)
        });
        let diff = self.diff.downgrade();
        cx.spawn(async move |_, cx| {
            let update = update.await;
            diff.update(cx, |diff, cx| {
                diff.set_snapshot(update, cx);
            })
            .log_err();
        })
    }

    pub(crate) fn diff(&self) -> &Entity<BufferDiff> {
        &self.diff
    }
}

/// The buffer's contents as of its last save or reload. Edits made while a
/// save was in flight are already in the buffer but not on disk.
fn saved_text(buffer: &Buffer) -> String {
    buffer.rope_for_version(buffer.saved_version()).to_string()
}

#[derive(Default)]
pub(crate) struct LocalChangeDiffRegistry {
    pub(crate) diffs: HashMap<BufferId, WeakEntity<LocalChangeDiff>>,
}

impl gpui::Global for LocalChangeDiffRegistry {}

fn unregister_local_change_diff(buffer_id: BufferId, entity_id: EntityId, cx: &mut App) {
    if !cx.has_global::<LocalChangeDiffRegistry>() {
        return;
    }
    let registry = cx.global_mut::<LocalChangeDiffRegistry>();
    if registry
        .diffs
        .get(&buffer_id)
        .is_some_and(|weak| weak.entity_id() == entity_id)
    {
        registry.diffs.remove(&buffer_id);
    }
}

/// Where a buffer's local change diff will come from once its editor attaches
/// it.
enum PendingLocalChangeDiff {
    /// Another editor already shows the buffer; share its diff.
    Live(Entity<LocalChangeDiff>),
    Load {
        text: Task<anyhow::Result<String>>,
        saved_version: Global,
        /// The buffer version `text` was taken from, when it came from the
        /// buffer rather than from disk.
        captured_version: Option<Global>,
    },
}

impl Editor {
    /// Attaches shared change diffs for buffers that are compared against their
    /// last saved (or initial) contents instead of git.
    ///
    /// The baselines are captured right away, but the diffs are only attached
    /// from the returned task: views like the file diff view add their own
    /// diff and set a hunk renderer right after creating the editor, and that
    /// diff must not be replaced.
    pub(super) fn update_local_change_diffs(
        &mut self,
        buffers: impl IntoIterator<Item = Entity<Buffer>>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.diff_hunk_renderer.is_some() {
            return Task::ready(());
        }

        let mut tasks = Vec::new();
        for buffer in buffers {
            let buffer_id = buffer.read(cx).remote_id();
            let pending = match Self::live_local_change_diff(buffer_id, cx) {
                // Reuse the shared diff rather than reloading the file and
                // resetting the baseline.
                Some(local_change_diff) => PendingLocalChangeDiff::Live(local_change_diff),
                None => Self::load_local_change_baseline(&buffer, cx),
            };

            tasks.push(cx.spawn(async move |editor, cx| {
                let pending = match pending {
                    PendingLocalChangeDiff::Live(local_change_diff) => {
                        LoadedLocalChangeDiff::Live(local_change_diff)
                    }
                    PendingLocalChangeDiff::Load {
                        text,
                        saved_version,
                        captured_version,
                    } => LoadedLocalChangeDiff::Loaded {
                        text: text.await,
                        saved_version,
                        captured_version,
                    },
                };
                editor
                    .update(cx, |editor, cx| {
                        editor.attach_loaded_local_change_diff(buffer, pending, cx)
                    })
                    .log_err();
            }));
        }

        cx.spawn(async move |_, _| {
            for task in tasks {
                task.await;
            }
        })
    }

    /// Switches a buffer between git and local change marks when it moves
    /// into or out of a repository, e.g. through Save As. File handles also
    /// change on every save, so this only does work when the kind of diff
    /// the buffer needs differs from the one it has.
    pub(super) fn refresh_local_change_diff_for_moved_buffer(
        &mut self,
        buffer: Entity<Buffer>,
        cx: &mut Context<Self>,
    ) {
        if self.diff_hunk_renderer.is_some()
            || !matches!(
                ProjectSettings::get_global(cx).git.git_gutter,
                GitGutterSetting::AllFiles | GitGutterSetting::AllFilesWithHistory
            )
        {
            return;
        }
        let Some(project) = self.project.clone() else {
            return;
        };

        let buffer_id = buffer.read(cx).remote_id();
        let is_in_repository = project
            .read(cx)
            .git_store()
            .read(cx)
            .repository_and_path_for_buffer_id(buffer_id, cx)
            .is_some();
        let has_local_marks = self.local_change_diffs.contains_key(&buffer_id)
            || self.change_history_marks.contains_key(&buffer_id);
        let needs_update = if is_in_repository {
            has_local_marks || self.buffer.read(cx).diff_for(buffer_id).is_none()
        } else {
            !has_local_marks && project.read(cx).is_local()
        };
        if needs_update {
            self.update_uncommitted_diff_for_buffer(&project, [buffer], cx)
                .detach();
        }
    }

    fn load_local_change_baseline(buffer: &Entity<Buffer>, cx: &App) -> PendingLocalChangeDiff {
        let buffer = buffer.read(cx);
        let saved_version = buffer.saved_version().clone();

        // A dirty buffer may hold restored unsaved contents, so the baseline
        // has to come from disk.
        if buffer.is_dirty()
            && let Some(file) = buffer
                .file()
                .filter(|file| file.disk_state().exists())
                .and_then(|file| file.as_local())
        {
            let encoding = buffer.encoding();
            let load = file.load_bytes(cx);
            let text = cx.background_spawn(async move {
                let bytes = load.await?;
                let (text, _, _) = encoding.decode(&bytes);
                anyhow::Ok(text.into_owned())
            });
            return PendingLocalChangeDiff::Load {
                text,
                saved_version,
                captured_version: None,
            };
        }

        // Scratch buffers and clean files: the current text is the baseline,
        // so capture it now rather than after any edits that happen before the
        // task gets to run.
        PendingLocalChangeDiff::Load {
            text: Task::ready(Ok(buffer.text())),
            saved_version,
            captured_version: Some(buffer.version()),
        }
    }

    fn attach_loaded_local_change_diff(
        &mut self,
        buffer: Entity<Buffer>,
        loaded: LoadedLocalChangeDiff,
        cx: &mut Context<Self>,
    ) {
        if self.diff_hunk_renderer.is_some() {
            return;
        }
        if !matches!(
            ProjectSettings::get_global(cx).git.git_gutter,
            GitGutterSetting::AllFiles
        ) {
            return;
        }

        let buffer_id = buffer.read(cx).remote_id();
        if self.buffer.read(cx).buffer(buffer_id).is_none() {
            return;
        }

        let Some(project) = self.project.clone() else {
            return;
        };
        let is_in_repository = project
            .read(cx)
            .git_store()
            .read(cx)
            .repository_and_path_for_buffer_id(buffer_id, cx)
            .is_some();
        if is_in_repository {
            return;
        }

        let (text, saved_version, captured_version) = match loaded {
            LoadedLocalChangeDiff::Live(local_change_diff) => {
                self.attach_local_change_diff(buffer_id, local_change_diff, cx);
                return;
            }
            LoadedLocalChangeDiff::Loaded {
                text,
                saved_version,
                captured_version,
            } => (text, saved_version, captured_version),
        };

        // Another editor may have attached a local diff while the baseline was
        // loading. Any other diff still attached is a git diff left over from
        // before the buffer moved out of its repository, so it gets replaced.
        if let Some(local_change_diff) = Self::live_local_change_diff(buffer_id, cx) {
            self.attach_local_change_diff(buffer_id, local_change_diff, cx);
            return;
        }

        let (baseline, captured_version) = if buffer.read(cx).saved_version() != &saved_version {
            // Saved or reloaded while loading: the disk contents are newer.
            let buffer = buffer.read(cx);
            (saved_text(buffer), Some(buffer.saved_version().clone()))
        } else {
            match text {
                Ok(text) => (text, captured_version),
                Err(error) => {
                    log::error!("failed to load saved contents for change marks: {error:#}");
                    let buffer = buffer.read(cx);
                    (buffer.text(), Some(buffer.version()))
                }
            }
        };
        let baseline_matches_buffer = captured_version.as_ref() == Some(&buffer.read(cx).version());

        let local_change_diff =
            Self::local_change_diff_for(buffer, baseline.into(), baseline_matches_buffer, cx);
        self.attach_local_change_diff(buffer_id, local_change_diff, cx);
    }

    fn attach_local_change_diff(
        &mut self,
        buffer_id: BufferId,
        local_change_diff: Entity<LocalChangeDiff>,
        cx: &mut Context<Self>,
    ) {
        let diff = local_change_diff.read(cx).diff().clone();
        self.local_change_diffs.insert(buffer_id, local_change_diff);
        self.buffer
            .update(cx, |multibuffer, cx| multibuffer.add_diff(diff, cx));
    }

    pub(super) fn remove_local_change_diff(&mut self, buffer_id: BufferId, cx: &mut Context<Self>) {
        let Some(local_change_diff) = self.local_change_diffs.remove(&buffer_id) else {
            return;
        };
        let local_diff = local_change_diff.read(cx).diff().clone();
        self.buffer.update(cx, |multibuffer, cx| {
            let has_local_diff = multibuffer
                .diff_for(buffer_id)
                .is_some_and(|diff| diff.entity_id() == local_diff.entity_id());
            if has_local_diff {
                multibuffer.remove_diff(buffer_id, cx);
            }
        });
    }

    fn live_local_change_diff(buffer_id: BufferId, cx: &App) -> Option<Entity<LocalChangeDiff>> {
        cx.try_global::<LocalChangeDiffRegistry>()?
            .diffs
            .get(&buffer_id)
            .and_then(WeakEntity::upgrade)
    }

    fn local_change_diff_for(
        buffer: Entity<Buffer>,
        baseline: Arc<str>,
        baseline_matches_buffer: bool,
        cx: &mut Context<Self>,
    ) -> Entity<LocalChangeDiff> {
        let buffer_id = buffer.read(cx).remote_id();
        cx.update_default_global(|registry: &mut LocalChangeDiffRegistry, cx| {
            if let Some(existing) = registry.diffs.get(&buffer_id).and_then(WeakEntity::upgrade) {
                return existing;
            }

            let local_change_diff =
                cx.new(|cx| LocalChangeDiff::new(buffer, baseline, baseline_matches_buffer, cx));
            registry
                .diffs
                .insert(buffer_id, local_change_diff.downgrade());
            local_change_diff
        })
    }
}

enum LoadedLocalChangeDiff {
    Live(Entity<LocalChangeDiff>),
    Loaded {
        text: anyhow::Result<String>,
        saved_version: Global,
        captured_version: Option<Global>,
    },
}
