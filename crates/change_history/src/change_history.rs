//! A port of Scintilla's change history, the machinery behind Notepad++'s "Change
//! History" margin.
//!
//! Sources (Scintilla 5.6.0): `ChangeHistory.cxx`/`.h`, `UndoHistory.cxx`/`.h`,
//! `RunStyles.cxx`/`.h`, `SparseVector.h` and the `CellBuffer.cxx` glue (`InsertString`,
//! `DeleteChars`, `PerformUndoStep`, `PerformRedoStep`, `SetSavePoint`,
//! `SetCurrent`/`RestoreChangeHistory`).
//!
//! Positions are UTF-8 byte offsets, Scintilla's native unit, rather than UTF-16 code
//! units. The text itself is not kept: the change history only depends on where the text
//! changed and by how much, so the document tracks the text's length, and its undo
//! history records positions and lengths where Scintilla's also keeps the changed text.
//!
//! Undo collection is always on; the historic epoch / restore APIs are not ported.
//!
//! Scintilla is Copyright 1998-2021 by Neil Hodgson <neilh@scintilla.org>, used under the
//! license reproduced in `LICENSE-SCINTILLA`.
//!
//! Ported by way of show-unsaved-changes (<https://github.com/rosebled/show-unsaved-changes>),
//! Copyright 2026 Cole DeBardelaben, GPL-3.0. Its author contributes the port here under this
//! crate's GPL-3.0-or-later license.

mod change_log;
mod editions;
mod run_styles;
mod undo_history;

use std::ops::Range;

use change_log::*;
use editions::*;
use run_styles::*;
use undo_history::*;
/// The change state of a line, as the change history margin shows it.
///
/// The discriminants match Scintilla's `changeOriginal` ... `changeRevertedToChange`
/// constants, and they double as the bit index (plus one) of the edition in a line's
/// state, as in Scintilla.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ChangeState {
    #[default]
    Original = 0,
    RevertedOriginal = 1,
    Saved = 2,
    Modified = 3,
    RevertedToChange = 4,
}

const CHANGE_ORIGINAL: u8 = ChangeState::Original as u8;
const CHANGE_REVERTED_ORIGINAL: u8 = ChangeState::RevertedOriginal as u8;
const CHANGE_SAVED: u8 = ChangeState::Saved as u8;
const CHANGE_MODIFIED: u8 = ChangeState::Modified as u8;
const CHANGE_REVERTED_TO_CHANGE: u8 = ChangeState::RevertedToChange as u8;

// As bit flags, as used by EditionDeletesAt.
const BIT_REVERTED_TO_ORIGINAL: u32 = 1;
const BIT_SAVED: u32 = 2;
const BIT_MODIFIED: u32 = 4;
const BIT_REVERTED_TO_MODIFIED: u32 = 8;

fn state_from_bits(bits: u32) -> ChangeState {
    match 32 - bits.leading_zeros() {
        1 => ChangeState::RevertedOriginal,
        2 => ChangeState::Saved,
        3 => ChangeState::Modified,
        4 => ChangeState::RevertedToChange,
        _ => ChangeState::Original,
    }
}

/// One change to the text: a deletion of `delete_length` bytes at `offset`, followed by
/// the insertion of `insert_length` bytes at the same offset.
///
/// A single change of an editor change event, or one step that an undo or redo makes to
/// the text (as [`ChangeHistoryDocument::next_undo_group`] reports them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentChange {
    pub offset: usize,
    pub delete_length: usize,
    pub insert_length: usize,
}

#[derive(Clone, Copy)]
enum PendingAction {
    Insert { position: usize, length: usize },
    Remove { position: usize, length: usize },
}

/// A document's change history plus the undo history that keeps it in step with the
/// editor. Mirrors CellBuffer with change history enabled, without the text: the change
/// history only depends on where the text changed and by how much, so the document keeps
/// the text's length and the editor keeps the text.
pub struct ChangeHistoryDocument {
    length: usize,
    undo_history: UndoHistory,
    change_history: ChangeHistory,
}

impl ChangeHistoryDocument {
    /// A document whose text is `length` bytes long, with no changes yet.
    pub fn new(length: usize) -> Self {
        Self {
            length,
            undo_history: UndoHistory::default(),
            change_history: ChangeHistory::new(length),
        }
    }

    /// The length of the text, in bytes.
    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Inserts `length` bytes at `position` as one undo step of its own.
    pub fn insert(&mut self, position: usize, length: usize) {
        if length == 0 {
            return;
        }

        self.apply_actions(vec![PendingAction::Insert { position, length }]);
    }

    /// Deletes `length` bytes at `position` as one undo step of its own.
    pub fn delete(&mut self, position: usize, length: usize) {
        if length == 0 {
            return;
        }

        self.apply_actions(vec![PendingAction::Remove { position, length }]);
    }

    /// Applies one editor change event: all of its changes form a single undo step.
    /// Each change's offset refers to the text as the changes before it left it.
    pub fn apply_content_changes(&mut self, changes: &[ContentChange]) {
        let mut actions = Vec::new();

        for change in changes {
            // each change is a delete of rangeOffset/rangeLength followed by an insert
            if change.delete_length > 0 {
                actions.push(PendingAction::Remove {
                    position: change.offset,
                    length: change.delete_length,
                });
            }

            if change.insert_length > 0 {
                actions.push(PendingAction::Insert {
                    position: change.offset,
                    length: change.insert_length,
                });
            }
        }

        self.apply_actions(actions);
    }

    /// The changes that [`ChangeHistoryDocument::undo_group`] would make to the text, in
    /// the order it makes them, each relative to the text the ones before it left. Empty
    /// if there is nothing to undo.
    pub fn next_undo_group(&self) -> Vec<ContentChange> {
        let steps = self.undo_history.start_undo();
        let current = self.undo_history.current_action;

        (0..steps)
            .map(|step| undo_change(&self.undo_history.actions[current - 1 - step]))
            .collect()
    }

    /// The changes that [`ChangeHistoryDocument::redo_group`] would make to the text, in
    /// the order it makes them. Empty if there is nothing to redo.
    pub fn next_redo_group(&self) -> Vec<ContentChange> {
        let steps = self.undo_history.start_redo();
        let current = self.undo_history.current_action;

        (0..steps)
            .map(|step| redo_change(&self.undo_history.actions[current + step]))
            .collect()
    }

    /// Scintilla's PerformUndoStep over a whole undo group.
    pub fn undo_group(&mut self) -> bool {
        let steps = self.undo_history.start_undo();

        if steps == 0 {
            return false;
        }

        for _step in 0..steps {
            self.perform_undo_step();
        }

        true
    }

    /// Scintilla's PerformRedoStep over a whole redo group.
    pub fn redo_group(&mut self) -> bool {
        let steps = self.undo_history.start_redo();

        if steps == 0 {
            return false;
        }

        for _step in 0..steps {
            self.perform_redo_step();
        }

        true
    }

    pub fn can_undo(&self) -> bool {
        self.undo_history.can_undo()
    }

    /// The number of actions currently applied, which changes whenever an undo group is
    /// added, undone or redone. Lets callers keep their own data per undo group in step.
    pub fn undo_position(&self) -> usize {
        self.undo_history.current_action
    }

    pub fn can_redo(&self) -> bool {
        self.undo_history.can_redo()
    }

    pub fn set_save_point(&mut self) {
        self.undo_history.set_save_point();
        self.change_history.set_save_point();
    }

    /// `SCI_EMPTYUNDOBUFFER` + recreating the change history, as Notepad++ does, for a
    /// text that is now `length` bytes long.
    pub fn clear(&mut self, length: usize) {
        self.undo_history.delete_undo_history();
        self.change_history = ChangeHistory::new(length);
        self.length = length;
    }

    /// Test only: the edition and delete bits of every position, as the harness prints
    /// them.
    pub fn debug_state(&self) -> String {
        let mut state = format!("W len={}:", self.length);

        for position in 0..=self.length {
            let edition = self.change_history.edition_at(position);
            let bits = self.change_history.edition_deletes_at(position);

            if edition != 0 || bits != 0 {
                state.push_str(&format!(" {}{}/{}", position, edition, bits));
            }
        }

        state.push_str(" next:");

        let mut position = 0;

        while position <= self.length {
            let next = self.change_history.edition_next_delete(position);

            state.push_str(&format!(" {}", next));

            if next <= position {
                break;
            }

            position = next;
        }

        state
    }

    /// Test only: all delete points, as the harness prints them.
    pub fn debug_deletions(&self) -> String {
        let mut points: Vec<String> = Vec::new();
        let mut position = 0;

        while position <= self.length {
            let bits = self.change_history.edition_deletes_at(position);

            if bits != 0 {
                points.push(format!("{}:{}", position, bits));
            }

            let next = self.change_history.edition_next_delete(position);

            if next <= position {
                break;
            }

            position = next;
        }

        points.join(" ")
    }

    /// `Document::GetMark` for every line: the highest edition bit of the line, or
    /// [`ChangeState::Original`].
    ///
    /// `lines` holds every line of the text in order, each as the byte range of its text
    /// without the line break; a line starts right after the previous line's break, and
    /// the last line ends at the end of the text.
    pub fn line_states(&self, lines: &[Range<usize>]) -> Vec<ChangeState> {
        let total = self.length;
        let mut states = vec![0u32; lines.len()];

        // One pass over the insertion runs: a run marks every line it touches.
        let mut line = 0;
        let mut position = 0;

        while position < total {
            let edition = self.change_history.edition_at(position);
            let mut end = self.change_history.edition_end_run(position);

            // a zero length run only exists at the end of the text; this guards the loop
            if end <= position {
                end = total;
            }

            // skip the lines that ended before this run starts
            while line + 1 < lines.len() && lines[line + 1].start <= position {
                line += 1;
            }

            let mut touched = line;

            while touched < lines.len() && lines[touched].start < end {
                if edition != 0 {
                    states[touched] |= 1u32 << (edition - 1);
                }

                touched += 1;
            }

            position = end;
        }

        // One pass over the deletion points in ascending order. A point belongs to the
        // line whose text range contains it; on a CRLF the LF itself belongs to no line,
        // as in Scintilla, so those deletion points are dropped.
        line = 0;
        position = 0;

        while position <= total {
            let bits = self.change_history.edition_deletes_at(position);

            if bits != 0 {
                while line < lines.len() && lines[line].end < position {
                    line += 1;
                }

                if line < lines.len() && lines[line].start <= position {
                    states[line] |= bits;
                }
            }

            let next = self.change_history.edition_next_delete(position);

            if next <= position {
                break;
            }

            position = next;
        }

        states
            .into_iter()
            .map(|bits| {
                if bits == 0 {
                    ChangeState::Original
                } else {
                    state_from_bits(bits)
                }
            })
            .collect()
    }

    /// The marked lines as runs of consecutive lines with the same state, with an
    /// exclusive end, found without scanning the text: only the change history's runs
    /// and deletion points are visited, so the cost follows the number of edits rather
    /// than the size of the text.
    ///
    /// `line_of` maps a byte offset to the line that contains it, a line break counting
    /// to the line it ends. For text that breaks lines only with `\n` the result is
    /// [`ChangeHistoryDocument::line_states`] with its unmarked lines left out.
    pub fn marked_lines(&self, line_of: impl Fn(usize) -> u32) -> Vec<(Range<u32>, ChangeState)> {
        let total = self.length;
        // (line, +1 or -1, bits): a span of lines starts or stops carrying bits.
        let mut events: Vec<(u32, i8, u32)> = Vec::new();

        let mut position = 0;
        while position < total {
            let edition = self.change_history.edition_at(position);
            let mut end = self.change_history.edition_end_run(position);

            // a zero length run only exists at the end of the text; this guards the loop
            if end <= position {
                end = total;
            }

            if edition != 0 {
                let bits = 1u32 << (edition - 1);
                events.push((line_of(position), 1, bits));
                events.push((line_of(end - 1) + 1, -1, bits));
            }

            position = end;
        }

        position = 0;
        while position <= total {
            let bits = self.change_history.edition_deletes_at(position);

            if bits != 0 {
                let line = line_of(position);
                events.push((line, 1, bits));
                events.push((line + 1, -1, bits));
            }

            let next = self.change_history.edition_next_delete(position);

            if next <= position {
                break;
            }

            position = next;
        }

        events.sort_by_key(|(line, _, _)| *line);

        // How many open spans carry each of the four bits.
        let mut open = [0i32; 4];
        let mut runs: Vec<(Range<u32>, ChangeState)> = Vec::new();
        let mut index = 0;
        while index < events.len() {
            let line = events[index].0;

            while index < events.len() && events[index].0 == line {
                let (_, delta, bits) = events[index];

                for (bit, count) in open.iter_mut().enumerate() {
                    if bits & (1 << bit) != 0 {
                        *count += i32::from(delta);
                    }
                }

                index += 1;
            }

            let Some(&(next_line, _, _)) = events.get(index) else {
                break;
            };
            let bits = open
                .iter()
                .enumerate()
                .filter(|(_, count)| **count > 0)
                .fold(0u32, |bits, (bit, _)| bits | (1 << bit));

            if bits == 0 || next_line <= line {
                continue;
            }

            let state = state_from_bits(bits);
            match runs.last_mut() {
                Some((last, last_state)) if last.end == line && *last_state == state => {
                    last.end = next_line;
                }
                _ => runs.push((line..next_line, state)),
            }
        }

        runs
    }

    fn apply_actions(&mut self, pending: Vec<PendingAction>) {
        // everything appended here belongs to one editor change event, i.e. one undo group
        for action in pending {
            match action {
                PendingAction::Insert { position, length } => {
                    let position = position.min(self.length);

                    if length == 0 {
                        continue;
                    }

                    self.undo_history
                        .append_action(UndoAt::Insert, position, length, true);
                    self.change_history.insert(
                        position,
                        length,
                        self.undo_history.before_reachable_save_point(),
                    );
                    self.length += length;
                }
                PendingAction::Remove { position, length } => {
                    let position = position.min(self.length);
                    let length = length.min(self.length - position);

                    if length == 0 {
                        continue;
                    }

                    self.undo_history
                        .append_action(UndoAt::Remove, position, length, true);
                    self.change_history.delete_range_saving_history(
                        position,
                        length,
                        self.undo_history.before_reachable_save_point(),
                        self.undo_history.after_or_at_detach_point(),
                    );
                    self.length -= length;
                }
            }
        }

        self.undo_history.close_group();
    }

    fn perform_undo_step(&mut self) {
        let Some(previous_step) = self.undo_history.get_undo_step() else {
            return;
        };

        // acting on the previous action, that is currentAction-1
        if self.undo_history.previous_before_save_point() {
            self.change_history.start_reversion();
        }

        if previous_step.at == UndoAt::Insert {
            self.change_history.delete_range(
                previous_step.position,
                previous_step.length,
                self.undo_history.previous_before_save_point()
                    && !self.undo_history.after_detach_point(),
            );
            self.length -= previous_step.length;
        } else {
            self.length += previous_step.length;
            self.change_history.undo_delete_step(
                previous_step.position,
                previous_step.length,
                self.undo_history.after_detach_point(),
            );
        }

        self.undo_history.completed_undo_step();
    }

    fn perform_redo_step(&mut self) {
        let Some(action_step) = self.undo_history.get_redo_step() else {
            return;
        };

        if action_step.at == UndoAt::Insert {
            self.length += action_step.length;
            self.change_history.insert(
                action_step.position,
                action_step.length,
                self.undo_history.before_save_point()
                    && !self.undo_history.after_or_at_detach_point(),
            );
        } else {
            self.change_history.delete_range_saving_history(
                action_step.position,
                action_step.length,
                self.undo_history.before_reachable_save_point(),
                self.undo_history.after_or_at_detach_point(),
            );
            self.length -= action_step.length;
        }

        if self.undo_history.after_save_point() {
            self.change_history.end_reversion();
        }

        self.undo_history.completed_redo_step();
    }
}

/// The change to the text that undoing `action` makes.
fn undo_change(action: &UndoAction) -> ContentChange {
    match action.at {
        UndoAt::Insert => ContentChange {
            offset: action.position,
            delete_length: action.length,
            insert_length: 0,
        },
        UndoAt::Remove => ContentChange {
            offset: action.position,
            delete_length: 0,
            insert_length: action.length,
        },
    }
}

/// The change to the text that redoing `action` makes.
fn redo_change(action: &UndoAction) -> ContentChange {
    match action.at {
        UndoAt::Insert => ContentChange {
            offset: action.position,
            delete_length: 0,
            insert_length: action.length,
        },
        UndoAt::Remove => ContentChange {
            offset: action.position,
            delete_length: action.length,
            insert_length: 0,
        },
    }
}

#[cfg(test)]
mod change_history_tests;
