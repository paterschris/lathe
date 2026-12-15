//! Notepad++'s change history marks, for buffers that have no git diff of
//! their own: files outside a git repository and unsaved scratch buffers.
//!
//! Unlike [`crate::local_change_diff`], nothing is compared with the text on
//! disk: each buffer keeps a [`ChangeHistoryDocument`] that follows its edits,
//! so marks stay after a save (turning green) and undoing past a save shows
//! the "reverted" states.

mod editor_integration;

#[cfg(test)]
pub(crate) use editor_integration::ChangeHistoryMarkRegistry;
use editor_integration::unregister_change_history_marks;

use std::{collections::VecDeque, mem, ops::Range, pin::pin, time::Duration};

use change_history::{ChangeHistoryDocument, ChangeState, ContentChange};
use clock::Global;
use futures::{FutureExt as _, select_biased};
use gpui::{App, Context, Entity, Hsla, Subscription, Task, rgb};
use language::{Buffer, BufferEvent, BufferSnapshot, Operation};
use project::project_settings::ProjectSettings;
use settings::Settings as _;
use text::{Anchor, BufferId, Patch, Point};
use util::ResultExt as _;

/// Matches the lower bound the git gutter puts on `git.gutter_debounce`.
const MIN_DEBOUNCE: Duration = Duration::from_millis(50);
/// Recalculate at least this often while the buffer keeps changing, so the
/// marks keep up with continuous typing.
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(1);

/// How many recent buffer versions keep their undo position, for saves that
/// finish after further changes.
const MAX_POSITIONS: usize = 64;

/// Notepad++'s fixed colors for its change history margin.
pub(crate) fn color_for_state(state: ChangeState) -> Hsla {
    let color = match state {
        ChangeState::Modified => 0xff8000,
        ChangeState::Saved => 0x00a000,
        ChangeState::RevertedToChange => 0xa0c000,
        ChangeState::RevertedOriginal => 0x40a0bf,
        ChangeState::Original => 0,
    };

    Hsla::from(rgb(color))
}

/// One block of consecutive lines with the same change state, kept as anchors
/// so it follows edits made before the next recalculation.
#[derive(Clone, Debug)]
pub(crate) struct MarkRun {
    /// The start of the run's first line.
    pub(crate) first_line: Anchor,
    /// The start of the run's last line. Keeping the last line rather than an
    /// exclusive end lets a run cover an empty last line of the buffer.
    pub(crate) last_line: Anchor,
    pub(crate) state: ChangeState,
}

/// One local undo or redo the buffer reported, waiting for its edit event.
struct PendingUndo {
    /// The edits it undid or redid.
    edit_ids: Vec<clock::Lamport>,
    /// Zed's redo is an undo operation too: an even undo count means the edits
    /// are visible again.
    is_redo: bool,
}

#[derive(Clone, Copy)]
enum ReplayStep {
    Undo,
    Redo,
}

/// Follows one buffer's edits in a [`ChangeHistoryDocument`] and keeps the
/// marked line runs that the gutter and the scrollbar paint.
///
/// Every editor showing the buffer shares one of these, so that opening a
/// second editor doesn't reset the history. The history is dropped when the
/// last editor showing the buffer is gone, as closing a file drops it in
/// Notepad++.
pub(crate) struct ChangeHistoryMarks {
    buffer: Entity<Buffer>,
    document: ChangeHistoryDocument,
    /// The buffer version the document mirrors.
    last_version: Global,
    /// The number of applied groups the document had at recent buffer
    /// versions, oldest first, so that a save that finishes after further
    /// changes can put its save point at the version it wrote.
    positions: VecDeque<(Global, usize)>,
    /// Undos and redos reported since the last processed edit event.
    pending_undos: Vec<PendingUndo>,
    /// For every undo group in the document, the range of this replica's
    /// Lamport values its edits were made with, or `None` for a group that
    /// doesn't come from buffer edits (a resync). Undos and redos are matched
    /// to groups through these, so an undo takes back exactly the groups of
    /// the transaction the buffer undid, however Zed grouped its edits.
    groups: Vec<Option<Range<u32>>>,
    /// How many of `groups` are applied; the rest can be redone.
    applied_groups: usize,
    runs: Vec<MarkRun>,
    runs_stale: bool,
    changes_tx: watch::Sender<()>,
    _subscriptions: Vec<Subscription>,
    _recalculate_task: Task<()>,
}

impl ChangeHistoryMarks {
    fn new(buffer: Entity<Buffer>, cx: &mut Context<Self>) -> Self {
        let snapshot = buffer.read(cx).snapshot();
        // The history starts at the buffer's current text: restored unsaved
        // edits are its starting point rather than marks of their own.
        let document = ChangeHistoryDocument::new(snapshot.len());
        let last_version = snapshot.version().clone();

        let (changes_tx, mut changes_rx) = watch::channel(());
        let buffer_subscription = cx.subscribe(&buffer, Self::on_buffer_event);

        let buffer_id = snapshot.remote_id();
        let entity_id = cx.entity_id();
        let release_subscription = cx.on_release(move |_, cx| {
            unregister_change_history_marks(buffer_id, entity_id, cx);
        });

        let recalculate_task = cx.spawn(async move |this, cx| {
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

                if this.update(cx, |this, cx| this.recalculate(cx)).is_err() {
                    return;
                }
            }
        });

        Self {
            buffer,
            document,
            positions: VecDeque::from([(last_version.clone(), 0)]),
            last_version,
            pending_undos: Vec::new(),
            groups: Vec::new(),
            applied_groups: 0,
            runs: Vec::new(),
            runs_stale: false,
            changes_tx,
            _subscriptions: vec![buffer_subscription, release_subscription],
            _recalculate_task: recalculate_task,
        }
    }

    pub(crate) fn runs(&self) -> &[MarkRun] {
        &self.runs
    }

    pub(crate) fn buffer_id(&self, cx: &App) -> BufferId {
        self.buffer.read(cx).remote_id()
    }

    /// Test only: the state of every line in the history, as Scintilla's margin
    /// would show it.
    #[cfg(test)]
    pub(crate) fn line_states(&self, cx: &App) -> Vec<ChangeState> {
        let snapshot = self.buffer.read(cx).snapshot();
        let lines = (0..=snapshot.max_point().row)
            .map(|row| {
                snapshot.point_to_offset(Point::new(row, 0))
                    ..snapshot.point_to_offset(Point::new(row, snapshot.line_len(row)))
            })
            .collect::<Vec<_>>();
        self.document.line_states(&lines)
    }

    /// Recomputes the runs if edits were applied since the last recomputation,
    /// for callers that cannot wait for the debounce (navigation).
    pub(crate) fn ensure_up_to_date(&mut self, cx: &mut Context<Self>) {
        if self.runs_stale {
            self.recalculate(cx);
        }
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            // An undo's operation is reported before its edit event. Remote
            // edits are treated as ordinary edits, since their undo history is
            // the peer's.
            BufferEvent::Operation {
                operation: Operation::Buffer(text::Operation::Undo(undo)),
                is_local: true,
            } => {
                let is_redo = undo.counts.values().all(|count| count % 2 == 0);
                let pending = PendingUndo {
                    edit_ids: undo.counts.keys().copied().collect(),
                    is_redo,
                };

                self.pending_undos.push(pending);

                // When this undo is the buffer's latest change, replay the
                // undos reported so far right away: an undo that leaves the
                // text as it was (typing and deleting the same text, or
                // undoing several transactions that cancel out) has no edit
                // event to wait for. The replay is checked against the
                // buffer's edits, so anything else that happened in between
                // makes it wait for the edit event instead.
                let mut version_after_undo = undo.version.clone();
                version_after_undo.observe(undo.timestamp);
                let buffer = buffer.read(cx);
                if buffer.version() == version_after_undo {
                    let snapshot = buffer.snapshot();
                    let undos = mem::take(&mut self.pending_undos);
                    if self.replay_undos(&undos, buffer.replica_id(), &snapshot) {
                        self.mirrored(version_after_undo);
                        self.mark_stale(cx);
                    } else if snapshot
                        .edits_since::<usize>(&self.last_version)
                        .next()
                        .is_none()
                    {
                        // The undos match no groups but left the text as it
                        // was, so no edit event follows and there is nothing
                        // to apply.
                        self.mirrored(version_after_undo);
                    } else {
                        self.pending_undos = undos;
                    }
                }
            }
            BufferEvent::Edited { .. } => self.process_pending_edits(&buffer, cx),
            BufferEvent::Saved => {
                self.process_pending_edits(&buffer, cx);
                self.set_save_point(&buffer, cx);
                self.mark_stale(cx);
            }
            BufferEvent::Reloaded => {
                self.process_pending_edits(&buffer, cx);
                // A reload that found edits made while it read the file keeps
                // the buffer as it is, and so does the history.
                let buffer = buffer.read(cx);
                if !buffer.has_conflict() && buffer.saved_version() == &buffer.version() {
                    self.document.clear(buffer.len());
                    self.groups.clear();
                    self.applied_groups = 0;
                    self.positions.clear();
                    self.mirrored(buffer.version());
                    self.mark_stale(cx);
                }
            }
            _ => {}
        }
    }

    /// Mirrors the edits the buffer made since the last processed event.
    fn process_pending_edits(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let undos = mem::take(&mut self.pending_undos);

        let buffer = buffer.read(cx);
        let version = buffer.version();
        if version == self.last_version {
            return;
        }
        let snapshot = buffer.snapshot();
        let replica_id = buffer.replica_id();

        if undos.is_empty() || !self.replay_undos(&undos, replica_id, &snapshot) {
            self.apply_edits_since_last_version(&snapshot, replica_id);
        }

        // Applying the buffer's own edits keeps the lengths equal, so this
        // only catches a broken mirror.
        if self.document.len() != snapshot.len() {
            self.resync(snapshot.len());
        }

        self.mirrored(version);
        self.mark_stale(cx);
    }

    /// Takes back or reapplies the groups of the transactions the buffer
    /// undid or redid. Returns false, with the document unchanged, if that
    /// doesn't make the same changes as the buffer's edits since the mirrored
    /// version, for example when an ordinary edit was made in the same update
    /// as the undo.
    fn replay_undos(
        &mut self,
        undos: &[PendingUndo],
        replica_id: clock::ReplicaId,
        snapshot: &BufferSnapshot,
    ) -> bool {
        let made_by = |group: &Option<Range<u32>>, undo: &PendingUndo| {
            group.as_ref().is_some_and(|values| {
                undo.edit_ids
                    .iter()
                    .any(|id| id.replica_id == replica_id && values.contains(&id.value))
            })
        };

        let mut steps = Vec::new();
        let mut changes = Vec::new();
        for undo in undos {
            if undo.is_redo {
                while self.applied_groups < self.groups.len()
                    && made_by(&self.groups[self.applied_groups], undo)
                {
                    let group = self.document.next_redo_group();
                    if !self.document.redo_group() {
                        break;
                    }
                    changes.extend(group);
                    self.applied_groups += 1;
                    steps.push(ReplayStep::Redo);
                }
            } else {
                while self.applied_groups > 0
                    && made_by(&self.groups[self.applied_groups - 1], undo)
                {
                    let group = self.document.next_undo_group();
                    if !self.document.undo_group() {
                        break;
                    }
                    changes.extend(group);
                    self.applied_groups -= 1;
                    steps.push(ReplayStep::Undo);
                }
            }
        }

        // The replayed groups must change the same ranges of the text by the
        // same lengths as the buffer did. The marks depend on nothing else.
        if !steps.is_empty() {
            let buffer_edits = normalize(snapshot.edits_since::<usize>(&self.last_version));
            if replayed_edits(&changes) == buffer_edits {
                return true;
            }
        }

        for step in steps.into_iter().rev() {
            match step {
                ReplayStep::Undo => {
                    self.document.redo_group();
                    self.applied_groups += 1;
                }
                ReplayStep::Redo => {
                    self.document.undo_group();
                    self.applied_groups -= 1;
                }
            }
        }
        false
    }

    /// Applies the buffer's edits since the mirrored version as one undo group.
    fn apply_edits_since_last_version(
        &mut self,
        snapshot: &BufferSnapshot,
        replica_id: clock::ReplicaId,
    ) {
        let mut edits = snapshot
            .edits_since::<usize>(&self.last_version)
            .filter(|edit| !edit.is_empty())
            .collect::<Vec<_>>();
        // Change ranges refer to the document before the change, so apply
        // them from the last one down to keep the earlier offsets valid.
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.old.start));

        let changes = edits
            .iter()
            .map(|edit| ContentChange {
                offset: edit.old.start,
                delete_length: edit.old.len(),
                insert_length: edit.new.len(),
            })
            .collect::<Vec<_>>();

        let values = self.last_version.get(replica_id) + 1..snapshot.version().get(replica_id) + 1;
        let position = self.document.undo_position();
        self.document.apply_content_changes(&changes);
        if self.document.undo_position() != position {
            self.push_group(Some(values));
        }
    }

    /// Brings the document back to the buffer's length after its mirror broke,
    /// as one forward edit that replaces the whole text, and that no undo of
    /// the buffer's matches. Which lines changed is unknown, so all of them
    /// are marked rather than none.
    fn resync(&mut self, length: usize) {
        let position = self.document.undo_position();
        self.document.apply_content_changes(&[ContentChange {
            offset: 0,
            delete_length: self.document.len(),
            insert_length: length,
        }]);
        if self.document.undo_position() != position {
            self.push_group(None);
        }
    }

    fn push_group(&mut self, values: Option<Range<u32>>) {
        // The groups that could be redone are replaced, so a position past
        // this one no longer means the same text.
        let applied_groups = self.applied_groups;
        self.positions
            .retain(|(_, position)| *position <= applied_groups);
        self.groups.truncate(self.applied_groups);
        self.groups.push(values);
        self.applied_groups += 1;
    }

    /// Sets the save point at the text that was written. A save that finishes
    /// after further edits, undos or redos wrote an earlier version: the
    /// document goes to the undo position it had at that version, the save
    /// point is set there, and the document comes back, so those changes stay
    /// unsaved and taking them back returns to the save point. If that
    /// position isn't known any more, the earlier save point stays: marking
    /// edits that weren't written as saved would be worse than leaving
    /// written ones marked as unsaved until the next save.
    fn set_save_point(&mut self, buffer: &Entity<Buffer>, cx: &App) {
        let buffer = buffer.read(cx);
        let saved_version = buffer.saved_version();
        if saved_version == &buffer.version() {
            self.document.set_save_point();
            return;
        }
        let Some(saved_position) = self
            .positions
            .iter()
            .rev()
            .find(|(version, _)| version == saved_version)
            .map(|(_, position)| *position)
        else {
            return;
        };

        let current_position = self.applied_groups;
        self.move_to_position(saved_position);
        if self.applied_groups == saved_position {
            self.document.set_save_point();
        }
        self.move_to_position(current_position);
    }

    /// Undoes or redoes whole groups until `position` groups are applied.
    fn move_to_position(&mut self, position: usize) {
        while self.applied_groups > position && self.document.undo_group() {
            self.applied_groups -= 1;
        }
        while self.applied_groups < position.min(self.groups.len()) && self.document.redo_group() {
            self.applied_groups += 1;
        }
    }

    /// Records that the document now mirrors the buffer at `version`.
    fn mirrored(&mut self, version: Global) {
        if self.positions.len() == MAX_POSITIONS {
            self.positions.pop_front();
        }
        self.positions
            .push_back((version.clone(), self.applied_groups));
        self.last_version = version;
    }

    fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.runs_stale = true;
        self.changes_tx.send(()).log_err();
        cx.notify();
    }

    fn recalculate(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.buffer.read(cx).snapshot();
        // The buffer's line index maps the history's offsets to lines, so the
        // text isn't scanned. It must describe the same text: if the buffer
        // has edits whose events haven't arrived yet, those events recalculate
        // again.
        if snapshot.version() != &self.last_version {
            return;
        }

        self.runs = self
            .document
            .marked_lines(|offset| snapshot.offset_to_point(offset).row)
            .into_iter()
            .map(|(lines, state)| MarkRun {
                first_line: snapshot.anchor_before(Point::new(lines.start, 0)),
                last_line: snapshot.anchor_before(Point::new(lines.end - 1, 0)),
                state,
            })
            .collect();
        self.runs_stale = false;
        cx.notify();
    }
}

/// Edits as one patch on the text before them, with touching edits merged
/// and edits that change nothing dropped, so that the same change to the
/// text always compares equal however it was split up.
fn normalize(edits: impl IntoIterator<Item = text::Edit<usize>>) -> Vec<text::Edit<usize>> {
    let mut patch = Patch::default();
    for edit in edits {
        patch.push(edit);
    }
    patch.into_inner()
}

/// The changes an undo or redo made one after another, each relative to the
/// text the ones before it left, as one normalized patch on the text before
/// all of them.
fn replayed_edits(changes: &[ContentChange]) -> Vec<text::Edit<usize>> {
    let mut patch = Patch::default();
    for change in changes {
        patch = patch.compose([text::Edit {
            old: change.offset..change.offset + change.delete_length,
            new: change.offset..change.offset + change.insert_length,
        }]);
    }
    normalize(patch.into_inner())
}

#[cfg(test)]
mod tests;
