use std::ops::Range;

use change_history::ChangeState;
use collections::HashMap;
use gpui::{App, AppContext as _, BorrowAppContext as _, Context, Entity, EntityId, WeakEntity};
use language::Buffer;
use multi_buffer::{MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use project::project_settings::ProjectSettings;
use settings::{GitGutterSetting, Settings as _};
use text::{Bias, BufferId, Point, ToPoint as _};

use crate::{DisplayRow, Editor, EditorSnapshot, display_map::ToDisplayPoint as _};

use super::*;

#[derive(Default)]
pub(crate) struct ChangeHistoryMarkRegistry {
    pub(crate) marks: HashMap<BufferId, WeakEntity<ChangeHistoryMarks>>,
}

impl gpui::Global for ChangeHistoryMarkRegistry {}

pub(super) fn unregister_change_history_marks(
    buffer_id: BufferId,
    entity_id: EntityId,
    cx: &mut App,
) {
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
pub(super) fn disjoint_display_ranges(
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
    pub(crate) fn attach_change_history_marks(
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
    pub(crate) fn remove_change_history_marks(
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
