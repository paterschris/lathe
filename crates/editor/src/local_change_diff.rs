//! Change marks for buffers that have no git diff of their own: files outside
//! a git repository and unsaved scratch buffers.

use std::{pin::pin, sync::Arc, time::Duration};

use buffer_diff::{BufferDiff, RestoreDiffOperations};
use clock::Global;
use collections::HashMap;
use futures::{FutureExt as _, select_biased};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Subscription, Task, WeakEntity,
};
use language::{Buffer, BufferEvent};
use project::project_settings::ProjectSettings;
use settings::{GitGutterSetting, Settings};
use text::BufferId;
use util::ResultExt as _;

use crate::Editor;

const RECALCULATE_DIFF_DEBOUNCE: Duration = Duration::from_millis(250);

/// Compares a buffer against a baseline text that isn't stored in git.
///
/// Every editor showing the buffer shares one of these, so that opening a
/// second editor doesn't reset the baseline to the buffer's current contents.
pub(crate) struct LocalChangeDiff {
    buffer: Entity<Buffer>,
    diff: Entity<BufferDiff>,
    baseline: String,
    _subscriptions: Vec<Subscription>,
    _recalculate_task: Task<()>,
}

impl LocalChangeDiff {
    fn new(
        buffer: Entity<Buffer>,
        diff: Entity<BufferDiff>,
        baseline: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mut changes_tx, mut changes_rx) = watch::channel(());
        let subscription = cx.subscribe(&buffer, move |this, buffer, event, cx| match event {
            BufferEvent::Edited { .. } => {
                changes_tx.send(()).log_err();
            }
            BufferEvent::Saved | BufferEvent::Reloaded => {
                this.baseline = saved_text(buffer.read(cx));
                changes_tx.send(()).log_err();
            }
            _ => {}
        });

        let recalculate_task = cx.spawn(async move |this, cx| {
            let Ok(task) = this.update(cx, |this, cx| this.recalculate(cx)) else {
                return;
            };
            task.await;

            while changes_rx.recv().await.is_ok() {
                loop {
                    let mut timer = cx
                        .background_executor()
                        .timer(RECALCULATE_DIFF_DEBOUNCE)
                        .fuse();
                    let mut recv = pin!(changes_rx.recv().fuse());
                    select_biased! {
                        _ = timer => break,
                        _ = recv => continue,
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
            _subscriptions: vec![subscription],
            _recalculate_task: recalculate_task,
        }
    }

    fn recalculate(&self, cx: &mut Context<Self>) -> Task<()> {
        let snapshot = self.buffer.read(cx).snapshot();
        let baseline: Arc<str> = self.baseline.clone().into();
        self.diff.update(cx, |diff, cx| {
            diff.set_base_text(Some(baseline), snapshot.text.clone(), cx)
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

impl Editor {
    /// Attaches shared change diffs for buffers that are compared against their
    /// last saved (or initial) contents instead of git.
    pub(super) fn update_local_change_diffs(
        &mut self,
        buffers: impl IntoIterator<Item = Entity<Buffer>>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let mut tasks = Vec::new();

        for buffer in buffers {
            if self.diff_hunk_renderer.is_some() {
                continue;
            }

            let buffer_id = buffer.read(cx).remote_id();

            // Another editor may already be showing this buffer; reuse its diff
            // rather than reloading the file and resetting the baseline.
            if let Some(local_change_diff) = Self::live_local_change_diff(buffer_id, cx) {
                self.attach_local_change_diff(buffer_id, local_change_diff, cx);
                continue;
            }

            let disk_load = buffer.read_with(cx, |buffer, cx| {
                if !buffer.is_dirty() {
                    return None;
                }
                let saved_version = buffer.saved_version().clone();
                let encoding = buffer.encoding();
                buffer
                    .file()
                    .filter(|file| file.disk_state().exists())
                    .and_then(|file| file.as_local())
                    .map(|file| {
                        let load = file.load_bytes(cx);
                        let load = cx.background_spawn(async move {
                            let bytes = load.await?;
                            let (text, _, _) = encoding.decode(&bytes);
                            anyhow::Ok(text.into_owned())
                        });
                        (load, saved_version)
                    })
            });

            match disk_load {
                // A dirty buffer may hold restored unsaved contents, so the
                // baseline has to come from disk.
                Some((load, saved_version)) => {
                    let editor = cx.entity().downgrade();
                    tasks.push(cx.spawn(async move |_, cx| {
                        let loaded = load.await;
                        editor
                            .update(cx, |editor, cx| {
                                editor.attach_loaded_local_change_diff(
                                    buffer,
                                    saved_version,
                                    loaded,
                                    cx,
                                )
                            })
                            .ok();
                    }));
                }
                // Scratch buffers and clean files: the current text is the
                // baseline, so capture it now rather than after any edits that
                // happen before the task gets to run.
                None => {
                    let baseline = buffer.read(cx).text();
                    let local_change_diff = Self::local_change_diff_for(buffer, baseline, cx);
                    self.attach_local_change_diff(buffer_id, local_change_diff, cx);
                }
            }
        }

        cx.spawn(async move |_, _| {
            for task in tasks {
                task.await;
            }
        })
    }

    fn attach_loaded_local_change_diff(
        &mut self,
        buffer: Entity<Buffer>,
        saved_version: Global,
        loaded: anyhow::Result<String>,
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

        // Another editor may have attached a local diff while the file was
        // loading. Any other diff still attached is a git diff left over from
        // before the buffer moved out of its repository, so it gets replaced.
        if let Some(local_change_diff) = Self::live_local_change_diff(buffer_id, cx) {
            self.attach_local_change_diff(buffer_id, local_change_diff, cx);
            return;
        }

        let baseline = if buffer.read(cx).saved_version() != &saved_version {
            // Saved or reloaded while loading: the disk contents are newer.
            saved_text(buffer.read(cx))
        } else {
            match loaded {
                Ok(text) => text,
                Err(error) => {
                    log::error!("failed to load saved contents for change marks: {error:#}");
                    buffer.read(cx).text()
                }
            }
        };

        let local_change_diff = Self::local_change_diff_for(buffer, baseline, cx);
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
        baseline: String,
        cx: &mut Context<Self>,
    ) -> Entity<LocalChangeDiff> {
        let buffer_id = buffer.read(cx).remote_id();
        cx.update_default_global(|registry: &mut LocalChangeDiffRegistry, cx| {
            registry.diffs.retain(|_, weak| weak.upgrade().is_some());
            if let Some(existing) = registry.diffs.get(&buffer_id).and_then(WeakEntity::upgrade) {
                return existing;
            }

            let snapshot = buffer.read(cx).snapshot();
            let language = snapshot.language().cloned();
            let language_registry = buffer.read(cx).language_registry();
            let diff = cx.new(|cx| {
                let mut diff = BufferDiff::new(&snapshot, language, language_registry, cx);
                diff.set_operations(Arc::new(RestoreDiffOperations));
                diff
            });
            let local_change_diff = cx.new(|cx| LocalChangeDiff::new(buffer, diff, baseline, cx));
            registry
                .diffs
                .insert(buffer_id, local_change_diff.downgrade());
            local_change_diff
        })
    }
}
