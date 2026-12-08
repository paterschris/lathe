//! Notepad++'s change history marks, for buffers that have no git diff of
//! their own: files outside a git repository and unsaved scratch buffers.
//!
//! Unlike [`crate::local_change_diff`], nothing is compared with the text on
//! disk: each buffer keeps a [`ChangeHistoryDocument`] that follows its edits,
//! so marks stay after a save (turning green) and undoing past a save shows
//! the "reverted" states.

use std::{collections::VecDeque, mem, ops::Range, pin::pin, time::Duration};

use change_history::{ChangeHistoryDocument, ChangeState, ContentChange};
use clock::Global;
use collections::HashMap;
use futures::{FutureExt as _, select_biased};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EntityId, Hsla, Subscription,
    Task, WeakEntity, rgb,
};
use language::{Buffer, BufferEvent, BufferSnapshot, Operation};
use multi_buffer::{MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use project::project_settings::ProjectSettings;
use settings::{GitGutterSetting, Settings as _};
use text::{Anchor, Bias, BufferId, Patch, Point, ToPoint as _};
use util::ResultExt as _;

use crate::{DisplayRow, Editor, EditorSnapshot, display_map::ToDisplayPoint as _};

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

#[derive(Default)]
pub(crate) struct ChangeHistoryMarkRegistry {
    pub(crate) marks: HashMap<BufferId, WeakEntity<ChangeHistoryMarks>>,
}

impl gpui::Global for ChangeHistoryMarkRegistry {}

fn unregister_change_history_marks(buffer_id: BufferId, entity_id: EntityId, cx: &mut App) {
    if !cx.has_global::<ChangeHistoryMarkRegistry>() {
        return;
    }

    let registry = cx.global_mut::<ChangeHistoryMarkRegistry>();
    if registry
        .marks
        .get(&buffer_id)
        .is_some_and(|weak| weak.entity_id() == entity_id)
    {
        registry.marks.remove(&buffer_id);
    }
}

/// The multibuffer rows a run of marked lines covers, with an exclusive end:
/// one range for each excerpt of the buffer that shows part of the run, so a
/// run never spans an excerpt boundary.
fn run_multibuffer_rows(
    snapshot: &MultiBufferSnapshot,
    buffer_id: BufferId,
    run: &MarkRun,
) -> Vec<Range<MultiBufferRow>> {
    let Some(buffer) = snapshot.buffer_for_id(buffer_id) else {
        return Vec::new();
    };
    let first_row = run.first_line.to_point(buffer).row;
    let last_row = run.last_line.to_point(buffer).row;
    if last_row < first_row {
        return Vec::new();
    }

    let mut ranges = Vec::new();
    for excerpt in snapshot.excerpts_for_buffer(buffer_id) {
        let context_start = excerpt.context.start.to_point(buffer);
        let context_end = excerpt.context.end.to_point(buffer);
        let start_row = first_row.max(context_start.row);
        let end_row = last_row.min(context_end.row);
        if start_row > end_row {
            continue;
        }

        // A point at the excerpt's start or end takes the excerpt's own anchor,
        // which is inside the excerpt whatever its bias.
        let anchor = |row: u32| {
            let point = Point::new(row, 0).max(context_start);
            if point == context_start {
                excerpt.context.start
            } else if point == context_end {
                excerpt.context.end
            } else {
                buffer.anchor_before(point)
            }
        };
        let (Some(start), Some(end)) = (
            snapshot.anchor_in_excerpt(anchor(start_row)),
            snapshot.anchor_in_excerpt(anchor(end_row)),
        ) else {
            continue;
        };
        let start = start.to_point(snapshot).row;
        let end = end.to_point(snapshot).row;
        if end >= start {
            ranges.push(MultiBufferRow(start)..MultiBufferRow(end + 1));
        }
    }
    ranges
}

/// The display rows of a range of multibuffer rows, with an exclusive end.
/// The end is taken from the end of the last row, so a soft-wrapped last line
/// is covered in full and an empty last line of the buffer still counts.
fn display_rows(snapshot: &EditorSnapshot, rows: &Range<MultiBufferRow>) -> Range<DisplayRow> {
    let buffer_snapshot = snapshot.buffer_snapshot();
    let last_row = MultiBufferRow(rows.end.0 - 1);
    let start = Point::new(rows.start.0, 0)
        .to_display_point(&snapshot.display_snapshot)
        .row();
    // Biased right, as for git hunks, so an inlay at the end of the line
    // that wraps is covered too.
    let end = snapshot
        .display_snapshot
        .point_to_display_point(
            Point::new(last_row.0, buffer_snapshot.line_len(last_row)),
            Bias::Right,
        )
        .row();
    start..DisplayRow(end.0 + 1)
}

/// Splits display row ranges that overlap, as lines folded into one display
/// row do, into ranges that don't, sorted by row. Each row gets the highest
/// ranked of the states covering it, as Notepad++ ranks a line's states.
fn disjoint_display_ranges(
    ranges: Vec<(Range<DisplayRow>, ChangeState)>,
) -> Vec<(Range<DisplayRow>, ChangeState)> {
    // (row, +1 or -1, state): a range of rows starts or stops carrying state.
    let mut events = Vec::with_capacity(ranges.len() * 2);
    for (rows, state) in ranges {
        if rows.start < rows.end {
            events.push((rows.start, 1i32, state));
            events.push((rows.end, -1i32, state));
        }
    }
    events.sort_by_key(|(row, _, _)| *row);

    let mut open = [0i32; 5];
    let mut disjoint: Vec<(Range<DisplayRow>, ChangeState)> = Vec::new();
    let mut index = 0;
    while index < events.len() {
        let row = events[index].0;
        while index < events.len() && events[index].0 == row {
            let (_, delta, state) = events[index];
            open[state as usize] += delta;
            index += 1;
        }

        let Some(&(next_row, _, _)) = events.get(index) else {
            break;
        };
        let Some(state) = [
            ChangeState::RevertedToChange,
            ChangeState::Modified,
            ChangeState::Saved,
            ChangeState::RevertedOriginal,
        ]
        .into_iter()
        .find(|state| open[*state as usize] > 0) else {
            continue;
        };
        match disjoint.last_mut() {
            Some((last, last_state)) if last.end == row && *last_state == state => {
                last.end = next_row;
            }
            _ => disjoint.push((row..next_row, state)),
        }
    }
    disjoint
}

impl Editor {
    /// Attaches a shared change history for a buffer that is tracked with
    /// Notepad++'s change history instead of git.
    ///
    /// This runs from a task, so everything that decided to attach the marks
    /// is checked again: the setting, the buffer still being in this editor,
    /// and the buffer still being outside a repository.
    pub(super) fn attach_change_history_marks(
        &mut self,
        buffer: Entity<Buffer>,
        cx: &mut Context<Self>,
    ) {
        // Views like the file diff view add their own diff and set a hunk
        // renderer right after creating the editor; that diff must not be
        // replaced by change marks.
        if self.diff_hunk_renderer.is_some() {
            return;
        }
        if !matches!(
            ProjectSettings::get_global(cx).git.git_gutter,
            GitGutterSetting::AllFilesWithHistory
        ) {
            return;
        }

        let buffer_id = buffer.read(cx).remote_id();
        if self.change_history_marks.contains_key(&buffer_id)
            || self.buffer.read(cx).buffer(buffer_id).is_none()
        {
            return;
        }

        let Some(project) = self.project.clone() else {
            return;
        };
        if !project.read(cx).is_local() {
            return;
        }
        let is_in_repository = project
            .read(cx)
            .git_store()
            .read(cx)
            .repository_and_path_for_buffer_id(buffer_id, cx)
            .is_some();
        if is_in_repository {
            return;
        }

        // The buffer can't have last-save marks and change history at once,
        // and a diff left over from its time in a git repository would keep
        // showing its hunks next to the marks.
        self.remove_local_change_diff(buffer_id, cx);
        self.buffer.update(cx, |multibuffer, cx| {
            if multibuffer.diff_for(buffer_id).is_some() {
                multibuffer.remove_diff(buffer_id, cx);
            }
        });

        let marks = Self::change_history_marks_for(buffer, cx);
        let subscription = cx.observe(&marks, |editor, _, cx| {
            editor.scrollbar_marker_state.dirty = true;
            cx.notify();
        });
        self.change_history_marks
            .insert(buffer_id, (marks, subscription));
        self.scrollbar_marker_state.dirty = true;
        cx.notify();
    }

    /// Drops this editor's share of a buffer's change history. The history
    /// itself lives until the last editor showing the buffer lets go of it.
    pub(super) fn remove_change_history_marks(
        &mut self,
        buffer_id: BufferId,
        cx: &mut Context<Self>,
    ) {
        if self.change_history_marks.remove(&buffer_id).is_some() {
            self.scrollbar_marker_state.dirty = true;
            cx.notify();
        }
    }

    /// Whether any buffer here has lines marked by its change history.
    pub(crate) fn has_change_history_marks(&self, cx: &App) -> bool {
        self.change_history_marks
            .values()
            .any(|(marks, _)| !marks.read(cx).runs().is_empty())
    }

    fn change_history_marks_for(
        buffer: Entity<Buffer>,
        cx: &mut Context<Self>,
    ) -> Entity<ChangeHistoryMarks> {
        let buffer_id = buffer.read(cx).remote_id();
        cx.update_default_global(|registry: &mut ChangeHistoryMarkRegistry, cx| {
            if let Some(existing) = registry.marks.get(&buffer_id).and_then(WeakEntity::upgrade) {
                return existing;
            }

            let marks = cx.new(|cx| ChangeHistoryMarks::new(buffer, cx));
            registry.marks.insert(buffer_id, marks.downgrade());
            marks
        })
    }

    /// The display rows of every marked run in the buffers this editor tracks
    /// with change history, for the gutter and the scrollbar.
    pub(crate) fn change_history_display_ranges(
        &self,
        snapshot: &EditorSnapshot,
        cx: &App,
    ) -> Vec<(Range<DisplayRow>, ChangeState)> {
        let mut ranges = Vec::new();
        for (marks, _) in self.change_history_marks.values() {
            let marks = marks.read(cx);
            let buffer_id = marks.buffer_id(cx);
            // A folded buffer shows only its header, as with git hunks.
            if self.is_buffer_folded(buffer_id, cx) {
                continue;
            }
            for run in marks.runs() {
                for rows in run_multibuffer_rows(snapshot.buffer_snapshot(), buffer_id, run) {
                    ranges.push((display_rows(snapshot, &rows), run.state));
                }
            }
        }
        disjoint_display_ranges(ranges)
    }

    /// The blocks of consecutive marked lines, as multibuffer rows with an
    /// exclusive end, for `editor::GoToHunk`. Git diff hunks of other buffers
    /// in the same multibuffer are included, so both kinds are visited in
    /// order. Returns `None` if no buffer here uses change history.
    pub(crate) fn change_history_block_rows(
        &mut self,
        snapshot: &EditorSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Range<MultiBufferRow>>> {
        if self.change_history_marks.is_empty() {
            return None;
        }

        let mut rows = Vec::new();
        for (marks, _) in self.change_history_marks.values() {
            marks.update(cx, |marks, cx| marks.ensure_up_to_date(cx));
            let marks = marks.read(cx);
            let buffer_id = marks.buffer_id(cx);
            for run in marks.runs() {
                rows.extend(run_multibuffer_rows(
                    snapshot.buffer_snapshot(),
                    buffer_id,
                    run,
                ));
            }
        }
        rows.sort_by_key(|rows| rows.start);

        // Neighboring lines, even with different states, are one block.
        let mut blocks: Vec<Range<MultiBufferRow>> = Vec::new();
        for rows in rows {
            match blocks.last_mut() {
                Some(last) if last.end >= rows.start => {
                    last.end = last.end.max(rows.end);
                }
                _ => blocks.push(rows),
            }
        }

        for hunk in snapshot.buffer_snapshot().diff_hunks() {
            let end = if hunk.row_range.end > hunk.row_range.start {
                hunk.row_range.end
            } else {
                MultiBufferRow(hunk.row_range.start.0 + 1)
            };
            blocks.push(hunk.row_range.start..end);
        }
        blocks.sort_by_key(|block| block.start);

        Some(blocks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: Range<usize>, new: Range<usize>) -> text::Edit<usize> {
        text::Edit { old, new }
    }

    fn change(offset: usize, delete_length: usize, insert_length: usize) -> ContentChange {
        ContentChange {
            offset,
            delete_length,
            insert_length,
        }
    }

    fn rows(rows: Range<u32>, state: ChangeState) -> (Range<DisplayRow>, ChangeState) {
        (DisplayRow(rows.start)..DisplayRow(rows.end), state)
    }

    #[test]
    fn overlapping_display_ranges_keep_the_highest_ranked_state() {
        // Lines folded into display row 5: a modified line (ranked above
        // saved) and saved lines that continue below the fold.
        assert_eq!(
            disjoint_display_ranges(vec![
                rows(0..2, ChangeState::Modified),
                rows(1..2, ChangeState::Saved),
                rows(5..10, ChangeState::Saved),
                rows(5..6, ChangeState::Modified),
                rows(8..9, ChangeState::RevertedToChange),
                rows(12..13, ChangeState::RevertedOriginal),
            ]),
            vec![
                rows(0..2, ChangeState::Modified),
                rows(5..6, ChangeState::Modified),
                rows(6..8, ChangeState::Saved),
                rows(8..9, ChangeState::RevertedToChange),
                rows(9..10, ChangeState::Saved),
                rows(12..13, ChangeState::RevertedOriginal),
            ]
        );
    }

    #[test]
    fn replayed_edits_compose_steps_onto_the_text_before_them() {
        // Undoing a group that replaced 2 bytes at 3 with 5 and then inserted
        // 1 at 0 removes the 1 at 0, removes the 5 at 3 and puts the 2 back.
        let undo = [change(0, 1, 0), change(3, 5, 0), change(3, 0, 2)];
        assert_eq!(
            replayed_edits(&undo),
            vec![edit(0..1, 0..0), edit(4..9, 3..5)]
        );

        // The buffer may report the same change split differently.
        assert_eq!(
            normalize([edit(0..1, 0..0), edit(4..6, 3..3), edit(6..9, 3..5)]),
            replayed_edits(&undo)
        );
    }

    #[test]
    fn replayed_edits_that_cancel_out_change_nothing() {
        // Inserting a character and deleting it again leaves the text as it
        // was, and a buffer whose undo does that reports no edits at all.
        assert_eq!(replayed_edits(&[change(4, 0, 1), change(4, 1, 0)]), vec![]);
        assert_eq!(normalize([]), replayed_edits(&[]));

        // Deleting a character and inserting one in its place is a change,
        // even if the character is the same, and the buffer reports it too.
        assert_eq!(
            replayed_edits(&[change(4, 1, 0), change(4, 0, 1)]),
            vec![edit(4..5, 4..5)]
        );
    }

    #[test]
    fn replayed_edits_reject_a_different_change() {
        let undo = [change(0, 1, 0), change(3, 5, 0), change(3, 0, 2)];

        // An extra edit made in the same update as the undo.
        assert_ne!(
            normalize([edit(0..1, 0..0), edit(4..9, 3..5), edit(20..20, 18..19)]),
            replayed_edits(&undo)
        );
        // The same lengths at another place.
        assert_ne!(
            normalize([edit(0..1, 0..0), edit(5..10, 4..6)]),
            replayed_edits(&undo)
        );
        // The same place with other lengths.
        assert_ne!(
            normalize([edit(0..1, 0..0), edit(4..9, 3..6)]),
            replayed_edits(&undo)
        );
    }
}
