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

use std::ops::Range;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditionCount {
    edition: u8,
    count: usize,
}

type EditionSet = Vec<EditionCount>;

fn edition_set_push(set: &mut EditionSet, edition_count: EditionCount) {
    match set.last_mut() {
        Some(last) if last.edition == edition_count.edition => last.count += edition_count.count,
        _ => set.push(edition_count),
    }
}

fn edition_set_pop(set: &mut EditionSet) {
    if let Some(last) = set.last_mut() {
        if last.count <= 1 {
            set.pop();
        } else {
            last.count -= 1;
        }
    }
}

/// Faithful port of the parts of Scintilla's RunStyles (and the Partitioning under it)
/// that the change log uses. As in Scintilla a zero length run may sit at the end of the
/// text, which is what `value_at(length)` reports.
struct RunStyles {
    // Run starts, as in Scintilla's Partitioning: the end of the last run is `total`, and
    // a run whose start equals `total` is the zero length run Scintilla keeps at the end.
    starts: Vec<usize>,
    values: Vec<u8>,
    total: usize,
}

impl RunStyles {
    fn new() -> Self {
        Self {
            starts: vec![0],
            values: vec![0],
            total: 0,
        }
    }

    fn length(&self) -> usize {
        self.total
    }

    fn value_at(&self, position: usize) -> u8 {
        self.values[self.run_from_position(position)]
    }

    fn end_run(&self, position: usize) -> usize {
        let run = self.run_from_position(position);

        if run + 1 < self.starts.len() {
            self.starts[run + 1]
        } else {
            self.total
        }
    }

    fn fill_range(&mut self, position: usize, value: u8, fill_length: usize) {
        if fill_length == 0 {
            return;
        }

        let mut end = position + fill_length;

        if end > self.total {
            return;
        }

        let mut run_end = self.run_from_position(end);
        let value_current = self.values[run_end];

        if value_current == value {
            // end already has value so trim range
            end = self.starts[run_end];

            if position >= end {
                return;
            }
        } else {
            let start_run = self.starts[run_end];

            if position > start_run {
                let run_next = run_end + 1;
                let end_run = if run_next < self.starts.len() {
                    self.starts[run_next]
                } else {
                    self.total
                };

                if end < end_run {
                    // new piece is completely inside a run with a different value
                    self.starts.insert(run_end + 1, end);
                    self.starts.insert(run_end + 1, position);
                    self.values.insert(run_end + 1, value_current);
                    self.values.insert(run_end + 1, value);

                    return;
                }
            }

            run_end = self.split_run(end);
        }

        let mut run_start = self.run_from_position(position);

        if self.values[run_start] == value {
            // start is in expected value so trim range
            run_start += 1;
        } else if self.starts[run_start] < position {
            run_start = self.split_run(position);
            run_end += 1;
        }

        if run_start >= run_end {
            return;
        }

        self.values[run_start] = value;

        for _run in run_start + 1..run_end {
            self.remove_run(run_start + 1);
        }

        self.remove_run_if_same_as_previous(self.run_from_position(end));
        self.remove_run_if_same_as_previous(run_start);
        self.remove_run_if_empty(self.run_from_position(end));
    }

    fn insert_space(&mut self, position: usize, insert_length: usize) {
        if insert_length == 0 {
            return;
        }

        let run_start = self.run_from_position(position);

        if self.starts[run_start] == position {
            let run_style = self.value_at(position);

            if run_start == 0 {
                // inserting at the start of the document so ensure 0
                if run_style != 0 {
                    self.values[0] = 0;
                    self.starts.insert(1, 0);
                    self.values.insert(1, run_style);
                }

                self.insert_text(0, insert_length as isize);
            } else if run_style != 0 {
                // inserting at the start of a run so make the previous one longer
                self.insert_text(run_start - 1, insert_length as isize);
            } else {
                // insert at the end of the run so do not extend the style
                self.insert_text(run_start, insert_length as isize);
            }
        } else {
            self.insert_text(run_start, insert_length as isize);
        }
    }

    fn delete_all(&mut self) {
        self.starts = vec![0];
        self.values = vec![0];
        self.total = 0;
    }

    fn delete_range(&mut self, position: usize, delete_length: usize) {
        if delete_length == 0 {
            return;
        }

        let end = position + delete_length;
        let mut run_start = self.run_from_position(position);
        let run_end = self.run_from_position(end);

        if run_start == run_end {
            // deleting from inside one run
            self.insert_text(run_start, -(delete_length as isize));
            self.remove_run_if_empty(run_start);

            return;
        }

        run_start = self.split_run(position);
        let split_end = self.split_run(end);

        self.insert_text(run_start, -(delete_length as isize));

        // remove each old run over the range
        for _run in run_start..split_end {
            self.remove_run(run_start);
        }

        self.remove_run_if_empty(run_start);
        self.remove_run_if_same_as_previous(run_start);
    }

    fn run_from_position(&self, position: usize) -> usize {
        let mut low = 0usize;
        let mut high = self.starts.len() - 1;

        while low < high {
            let middle = (low + high + 1) >> 1;

            if self.starts[middle] <= position {
                low = middle;
            } else {
                high = middle - 1;
            }
        }

        // go to the first run with this position
        while low > 0 && self.starts[low - 1] == position {
            low -= 1;
        }

        low
    }

    fn split_run(&mut self, position: usize) -> usize {
        let mut run = self.run_from_position(position);

        if self.starts[run] < position {
            let run_style = self.value_at(position);

            run += 1;
            self.starts.insert(run, position);
            self.values.insert(run, run_style);
        }

        run
    }

    fn insert_text(&mut self, run: usize, delta: isize) {
        for index in run + 1..self.starts.len() {
            self.starts[index] = self.starts[index].saturating_add_signed(delta);
        }

        self.total = self.total.saturating_add_signed(delta);
    }

    fn remove_run(&mut self, run: usize) {
        self.starts.remove(run);
        self.values.remove(run);
    }

    fn remove_run_if_empty(&mut self, run: usize) {
        if run < self.starts.len() && self.starts.len() > 1 {
            let next = self.starts.get(run + 1).copied().unwrap_or(self.total);

            if self.starts[run] == next {
                self.remove_run(run);
            }
        }
    }

    fn remove_run_if_same_as_previous(&mut self, run: usize) {
        if run > 0 && run < self.starts.len() && self.values[run - 1] == self.values[run] {
            self.remove_run(run);
        }
    }
}

/// Faithful port of the parts of Scintilla's `SparseVector<EditionSet>` in use.
///
/// The points are kept sorted by position in a vector: an edit only shifts the points
/// after it, in place, so typing after the last deletion point costs nothing.
struct EditionVector {
    values: Vec<(usize, EditionSet)>,
    total: usize,
}

impl EditionVector {
    fn new() -> Self {
        Self {
            values: Vec::new(),
            total: 0,
        }
    }

    fn index_of(&self, position: usize) -> Result<usize, usize> {
        self.values.binary_search_by_key(&position, |(key, _)| *key)
    }

    /// The index of the first point at or after `position`.
    fn first_at_or_after(&self, position: usize) -> usize {
        self.values.partition_point(|(key, _)| *key < position)
    }

    fn value_at(&self, position: usize) -> Option<&EditionSet> {
        let index = self.index_of(position).ok()?;
        Some(&self.values[index].1)
    }

    fn value_at_mut(&mut self, position: usize) -> Option<&mut EditionSet> {
        let index = self.index_of(position).ok()?;
        Some(&mut self.values[index].1)
    }

    fn set_value_at(&mut self, position: usize, value: Option<EditionSet>) {
        match (value, self.index_of(position)) {
            // setting the empty value is equivalent to deleting the position
            (Some(value), Ok(index)) if !value.is_empty() => self.values[index].1 = value,
            (Some(value), Err(index)) if !value.is_empty() => {
                self.values.insert(index, (position, value));
            }
            (_, Ok(index)) => {
                self.values.remove(index);
            }
            (_, Err(_)) => {}
        }
    }

    fn extract(&mut self, position: usize) -> Option<EditionSet> {
        // the value is moved out of the sparse vector whatever its position is
        let index = self.index_of(position).ok()?;
        Some(self.values.remove(index).1)
    }

    fn insert_space(&mut self, position: usize, insert_length: usize) {
        if insert_length == 0 {
            return;
        }

        let start = self.first_at_or_after(position);
        for (key, _) in &mut self.values[start..] {
            *key += insert_length;
        }
        self.total += insert_length;
    }

    fn delete_range(&mut self, position: usize, delete_length: usize) {
        if position > self.total || delete_length == 0 {
            return;
        }

        if position == 0 {
            // Scintilla removes every element starting at or before deleteLength but moves
            // the last of them to the start ("moving values to start")
            let end = self.first_at_or_after(delete_length + 1);
            let survivor = self.values.drain(..end).next_back().map(|(_, value)| value);

            for (key, _) in &mut self.values {
                *key -= delete_length;
            }

            if let Some(survivor) = survivor {
                self.values.insert(0, (0, survivor));
            }
        } else {
            let start = self.first_at_or_after(position);
            let end = self.first_at_or_after(position + delete_length);

            self.values.drain(start..end);
            for (key, _) in &mut self.values[start..] {
                *key -= delete_length;
            }
        }

        self.total = self.total.saturating_sub(delete_length);
    }

    fn delete_all(&mut self) {
        self.values.clear();
        self.total = 0;
    }

    fn position_next(&self, position: usize) -> usize {
        if position >= self.total {
            return self.total + 1; // out of bounds to terminate
        }

        // first key after the position
        self.values
            .get(self.first_at_or_after(position + 1))
            .map_or(self.total, |(key, _value)| *key)
    }

    fn entry(&mut self, position: usize) -> &mut EditionSet {
        let index = match self.index_of(position) {
            Ok(index) => index,
            Err(index) => {
                self.values.insert(index, (position, EditionSet::default()));
                index
            }
        };
        &mut self.values[index].1
    }

    fn push_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        edition_set_push(self.entry(position), edition_count);
    }

    fn insert_front_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        self.entry(position).insert(0, edition_count);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Insertion,
    Deletion,
}

#[derive(Clone, Copy, Debug)]
struct ChangeSpan {
    start: usize,
    length: usize,
    edition: u8,
    count: usize,
    direction: Direction,
}

#[derive(Default)]
struct ChangeStack {
    steps: Vec<usize>,
    changes: Vec<ChangeSpan>,
}

impl ChangeStack {
    fn clear(&mut self) {
        self.steps.clear();
        self.changes.clear();
    }

    fn add_step(&mut self) {
        self.steps.push(0);
    }

    fn push_deletion(&mut self, position_deletion: usize, edition_count: EditionCount) {
        if let Some(step) = self.steps.last_mut() {
            *step += edition_count.count;
        }

        let merge = matches!(
            self.changes.last(),
            Some(last) if last.direction == Direction::Deletion
                && last.start == position_deletion
                && last.length == 0
                && last.edition == edition_count.edition
        );

        if merge {
            if let Some(last) = self.changes.last_mut() {
                last.count += edition_count.count;
            }
        } else {
            self.changes.push(ChangeSpan {
                start: position_deletion,
                length: 0,
                edition: edition_count.edition,
                count: edition_count.count,
                direction: Direction::Deletion,
            });
        }
    }

    fn push_insertion(&mut self, position_insertion: usize, length: usize, edition: u8) {
        if let Some(step) = self.steps.last_mut() {
            *step += 1;
        }

        self.changes.push(ChangeSpan {
            start: position_insertion,
            length,
            edition,
            count: 1,
            direction: Direction::Insertion,
        });
    }

    fn pop_step(&mut self) -> usize {
        self.steps.pop().unwrap_or(0)
    }

    fn pop_span(&mut self, max_steps: usize) -> Option<ChangeSpan> {
        let last = *self.changes.last()?;
        let remove = max_steps.min(last.count);

        if last.count == remove {
            self.changes.pop()
        } else {
            if let Some(last) = self.changes.last_mut() {
                last.count -= remove;
            }

            Some(ChangeSpan {
                count: remove,
                ..last
            })
        }
    }

    fn set_save_point(&mut self) {
        for change in &mut self.changes {
            if change.edition == CHANGE_MODIFIED {
                change.edition = CHANGE_SAVED;
            }
        }
    }
}

struct ChangeLog {
    change_stack: ChangeStack,
    insert_edition: RunStyles,
    delete_edition: EditionVector,
}

impl ChangeLog {
    fn new() -> Self {
        Self {
            change_stack: ChangeStack::default(),
            insert_edition: RunStyles::new(),
            delete_edition: EditionVector::new(),
        }
    }

    fn clear(&mut self, length: usize) {
        self.change_stack.clear();
        self.insert_edition.delete_all();
        self.delete_edition.delete_all();
        self.insert_space(0, length);
    }

    fn insert_space(&mut self, position: usize, insert_length: usize) {
        self.insert_edition.insert_space(position, insert_length);
        self.delete_edition.insert_space(position, insert_length);
    }

    fn delete_range(&mut self, position: usize, delete_length: usize) {
        self.insert_edition.delete_range(position, delete_length);

        let editions = self.delete_edition.value_at(position).cloned();

        if editions
            .as_ref()
            .is_some_and(|editions| !editions.is_empty())
        {
            self.delete_edition.delete_range(position, delete_length);
            self.delete_edition.set_value_at(position, editions);
        } else {
            self.delete_edition.delete_range(position, delete_length);
        }
    }

    fn insert(&mut self, start: usize, length: usize, edition: u8) {
        self.insert_edition.fill_range(start, edition, length);
    }

    fn collapse_range(&mut self, position: usize, delete_length: usize) {
        let position_max = position + delete_length;
        let mut position_deletion = position + 1;

        while position_deletion <= position_max {
            let editions = self.delete_edition.value_at(position_deletion).cloned();

            if let Some(editions) = editions {
                for edition_count in editions {
                    self.push_deletion_at(position, edition_count);
                }

                self.delete_edition.set_value_at(position_deletion, None);
            }

            position_deletion = self.delete_edition.position_next(position_deletion);
        }
    }

    fn push_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        self.delete_edition
            .push_deletion_at(position, edition_count);
    }

    fn insert_front_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        self.delete_edition
            .insert_front_deletion_at(position, edition_count);
    }

    fn save_range(&mut self, position: usize, length: usize) {
        self.change_stack.add_step();

        let mut position_insertion = position;

        if self.insert_edition.value_at(position_insertion) == CHANGE_ORIGINAL {
            position_insertion = self.insert_edition.end_run(position_insertion);
        }

        let position_max = position + length;

        while position_insertion < position_max {
            let position_end_insertion = self.insert_edition.end_run(position_insertion);

            self.change_stack.push_insertion(
                position_insertion,
                position_end_insertion.min(position_max) - position_insertion,
                self.insert_edition.value_at(position_insertion),
            );

            position_insertion = self.insert_edition.end_run(position_end_insertion);
        }

        let mut position_deletion = position + 1;

        while position_deletion <= position_max {
            let editions = self.delete_edition.value_at(position_deletion).cloned();

            if let Some(editions) = editions {
                for edition_count in editions {
                    self.change_stack
                        .push_deletion(position_deletion, edition_count);
                }
            }

            position_deletion = self.delete_edition.position_next(position_deletion);
        }
    }

    fn pop_deletion(&mut self, position: usize, delete_length: usize) {
        // Just performed InsertSpace(position, deleteLength) so *this* element in
        // deleteEdition moved forward by deleteLength
        let editions = self.delete_edition.extract(position + delete_length);
        self.delete_edition.set_value_at(position, editions);

        let Some(current) = self.delete_edition.value_at(position) else {
            // ChangeLog::PopDeletion: no editions to pop
            return;
        };

        debug_assert!(!current.is_empty());

        if let Some(current) = self.delete_edition.value_at_mut(position) {
            edition_set_pop(current);
        }

        let inserts = self.change_stack.pop_step();
        let mut index = 0;

        while index < inserts {
            let Some(span) = self.change_stack.pop_span(inserts - index) else {
                break;
            };

            if span.direction == Direction::Insertion {
                self.insert_edition
                    .fill_range(span.start, span.edition, span.length);
                index += 1;
            } else {
                if let Some(current) = self.delete_edition.value_at_mut(position) {
                    for _pop in 0..span.count {
                        edition_set_pop(current);
                    }
                }

                // Iterating backwards through the change stack, the reverse order of the
                // original deletion list, so insert at the front to restore that order.
                self.insert_front_deletion_at(
                    span.start,
                    EditionCount {
                        edition: span.edition,
                        count: span.count,
                    },
                );
                index += span.count;
            }
        }

        let empty = match self.delete_edition.value_at(position) {
            Some(current) => current.is_empty(),
            None => true,
        };

        if empty {
            self.delete_edition.set_value_at(position, None);
        }
    }

    fn save_history_for_delete(&mut self, position: usize, delete_length: usize) {
        self.save_range(position, delete_length);
        self.collapse_range(position, delete_length);
    }

    fn delete_range_saving_history(&mut self, position: usize, delete_length: usize) {
        self.save_history_for_delete(position, delete_length);
        self.delete_range(position, delete_length);
    }

    fn set_save_point(&mut self) {
        self.change_stack.set_save_point();

        let length = self.insert_edition.length();
        let mut start_run = 0;

        while start_run < length {
            let end_run = self.insert_edition.end_run(start_run);

            if self.insert_edition.value_at(start_run) == CHANGE_MODIFIED {
                self.insert_edition
                    .fill_range(start_run, CHANGE_SAVED, end_run - start_run);
            }

            start_run = end_run;
        }

        let mut position_deletion = 0;

        loop {
            if let Some(editions) = self.delete_edition.value_at_mut(position_deletion) {
                for edition_count in editions {
                    if edition_count.edition == CHANGE_MODIFIED {
                        edition_count.edition = CHANGE_SAVED;
                    }
                }
            }

            position_deletion = self.delete_edition.position_next(position_deletion);

            if position_deletion > length {
                break;
            }
        }
    }

    fn length(&self) -> usize {
        self.insert_edition.length()
    }

    fn edition_at(&self, position: usize) -> u8 {
        self.insert_edition.value_at(position)
    }

    fn edition_end_run(&self, position: usize) -> usize {
        self.insert_edition.end_run(position)
    }

    fn edition_deletes_at(&self, position: usize) -> u32 {
        let mut edition_set = 0;

        if let Some(editions) = self.delete_edition.value_at(position) {
            for edition_count in editions {
                if edition_count.edition > 0 {
                    edition_set |= 1u32 << (edition_count.edition - 1);
                }
            }
        }

        edition_set
    }

    fn edition_next_delete(&self, position: usize) -> usize {
        self.delete_edition.position_next(position)
    }

    fn value_at_deletion(&self, position: usize) -> Option<&EditionSet> {
        self.delete_edition.value_at(position)
    }
}

struct ChangeHistory {
    change_log: ChangeLog,
    change_log_reversions: Option<ChangeLog>,
}

impl ChangeHistory {
    fn new(length: usize) -> Self {
        let mut change_log = ChangeLog::new();
        change_log.clear(length);

        Self {
            change_log,
            change_log_reversions: None,
        }
    }

    fn insert(&mut self, position: usize, insert_length: usize, before_save: bool) {
        self.change_log.insert_space(position, insert_length);

        self.change_log.insert(
            position,
            insert_length,
            if before_save {
                CHANGE_SAVED
            } else {
                CHANGE_MODIFIED
            },
        );

        if let Some(reversions) = &mut self.change_log_reversions {
            reversions.insert_space(position, insert_length);

            if before_save {
                reversions.pop_deletion(position, insert_length);
            }
        }
    }

    fn delete_range(&mut self, position: usize, delete_length: usize, reverting: bool) {
        self.change_log.delete_range(position, delete_length);

        if let Some(reversions) = &mut self.change_log_reversions {
            reversions.delete_range_saving_history(position, delete_length);

            if reverting {
                reversions.push_deletion_at(
                    position,
                    EditionCount {
                        edition: CHANGE_REVERTED_ORIGINAL,
                        count: 1,
                    },
                );
            }
        }
    }

    fn delete_range_saving_history(
        &mut self,
        position: usize,
        delete_length: usize,
        before_save: bool,
        is_detached: bool,
    ) {
        self.change_log
            .delete_range_saving_history(position, delete_length);
        self.change_log.push_deletion_at(
            position,
            EditionCount {
                edition: if before_save {
                    CHANGE_SAVED
                } else {
                    CHANGE_MODIFIED
                },
                count: 1,
            },
        );

        if let Some(reversions) = &mut self.change_log_reversions {
            if is_detached {
                reversions.save_history_for_delete(position, delete_length);
            }

            reversions.delete_range(position, delete_length);
        }
    }

    fn start_reversion(&mut self) {
        if self.change_log_reversions.is_none() {
            let mut reversions = ChangeLog::new();
            reversions.clear(self.change_log.length());
            self.change_log_reversions = Some(reversions);
        }
    }

    fn end_reversion(&mut self) {
        self.change_log_reversions = None;
    }

    fn set_save_point(&mut self) {
        self.change_log.set_save_point();
        self.end_reversion();
    }

    fn undo_delete_step(&mut self, position: usize, delete_length: usize, is_detached: bool) {
        self.change_log.insert_space(position, delete_length);
        self.change_log.pop_deletion(position, delete_length);

        if let Some(reversions) = &mut self.change_log_reversions {
            reversions.insert_space(position, delete_length);

            if !is_detached {
                reversions.insert(position, delete_length, CHANGE_REVERTED_ORIGINAL);
            }
        }
    }

    fn edition_at(&self, position: usize) -> u8 {
        let edition = self.change_log.edition_at(position);

        if let Some(reversions) = &self.change_log_reversions {
            let edition_reversion = reversions.edition_at(position);

            if edition_reversion != 0 {
                return if edition != 0 {
                    CHANGE_REVERTED_TO_CHANGE
                } else {
                    CHANGE_REVERTED_ORIGINAL
                };
            }
        }

        edition
    }

    fn edition_end_run(&self, position: usize) -> usize {
        if let Some(reversions) = &self.change_log_reversions {
            return self
                .change_log
                .edition_end_run(position)
                .min(reversions.edition_end_run(position));
        }

        self.change_log.edition_end_run(position)
    }

    fn edition_deletes_at(&self, position: usize) -> u32 {
        let mut edition_set = self.change_log.edition_deletes_at(position);

        if let Some(reversions) = &self.change_log_reversions {
            if let Some(editions) = reversions.value_at_deletion(position) {
                if !editions.is_empty() {
                    // If there is no saved or modified -> revertedToOrigin
                    if edition_set & (BIT_SAVED | BIT_MODIFIED) == 0 {
                        edition_set |= BIT_REVERTED_TO_ORIGINAL;
                    } else {
                        edition_set |= BIT_REVERTED_TO_MODIFIED;
                    }
                }
            }
        }

        edition_set
    }

    fn edition_next_delete(&self, position: usize) -> usize {
        if let Some(reversions) = &self.change_log_reversions {
            return self
                .change_log
                .edition_next_delete(position)
                .min(reversions.edition_next_delete(position));
        }

        self.change_log.edition_next_delete(position)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UndoAt {
    Insert,
    Remove,
}

#[derive(Clone, Copy, Debug)]
struct UndoAction {
    at: UndoAt,
    may_coalesce: bool,
    position: usize,
    length: usize,
    // Scintilla also keeps the inserted or deleted text, to change its own buffer on undo
    // and redo. Here the editor owns the text and the change history only needs positions
    // and lengths, so the text is not kept.
}

#[derive(Default)]
struct UndoHistory {
    actions: Vec<UndoAction>,
    current_action: usize,
    save_point: isize,
    detach_point: Option<usize>,
}

impl UndoHistory {
    // Appends one action. Scintilla works out itself whether an action joins the current
    // undo group; here the group is decided by the caller (one editor change event).
    fn append_action(&mut self, at: UndoAt, position: usize, length: usize, may_coalesce: bool) {
        if (self.current_action as isize) < self.save_point {
            self.save_point = -1;

            if self.detach_point.is_none() {
                self.detach_point = Some(self.current_action);
            }
        } else if let Some(detach_point) = self.detach_point {
            if detach_point > self.current_action {
                self.detach_point = Some(self.current_action);
            }
        }

        let start_sequence = !may_coalesce;

        if self.current_action > 0 && start_sequence {
            if let Some(previous) = self.actions.get_mut(self.current_action - 1) {
                previous.may_coalesce = false;
            }
        }

        if self.current_action < self.actions.len() {
            self.actions.truncate(self.current_action);
        }

        self.actions.push(UndoAction {
            at,
            may_coalesce,
            position,
            length,
        });
        self.current_action += 1;
    }

    // EndUndoAction: closes the current undo group so a later action starts a new one.
    fn close_group(&mut self) {
        if self.current_action > 0 {
            if let Some(previous) = self.actions.get_mut(self.current_action - 1) {
                previous.may_coalesce = false;
            }
        }
    }

    fn delete_undo_history(&mut self) {
        self.actions.clear();
        self.current_action = 0;
        self.save_point = 0;
        self.detach_point = None;
    }

    fn set_save_point(&mut self) {
        self.save_point = self.current_action as isize;
        self.detach_point = None;
    }

    fn before_save_point(&self) -> bool {
        self.save_point < 0 || self.save_point > self.current_action as isize
    }

    fn previous_before_save_point(&self) -> bool {
        self.save_point < 0 || self.save_point >= self.current_action as isize
    }

    fn before_reachable_save_point(&self) -> bool {
        self.save_point > 0 && self.save_point > self.current_action as isize
    }

    fn after_save_point(&self) -> bool {
        self.save_point >= 0 && self.save_point <= self.current_action as isize
    }

    fn after_detach_point(&self) -> bool {
        self.detach_point
            .is_some_and(|point| point < self.current_action)
    }

    fn after_or_at_detach_point(&self) -> bool {
        self.detach_point
            .is_some_and(|point| point <= self.current_action)
    }

    fn can_undo(&self) -> bool {
        self.current_action > 0 && !self.actions.is_empty()
    }

    fn start_undo(&self) -> usize {
        if self.current_action == 0 {
            return 0;
        }

        let mut action = self.current_action - 1;

        while action > 0 && !self.at_start(action) {
            action -= 1;
        }

        self.current_action - action
    }

    fn get_undo_step(&self) -> Option<UndoAction> {
        self.actions
            .get(self.current_action.checked_sub(1)?)
            .copied()
    }

    fn completed_undo_step(&mut self) {
        self.current_action = self.current_action.saturating_sub(1);
    }

    fn can_redo(&self) -> bool {
        self.actions.len() > self.current_action
    }

    fn start_redo(&self) -> usize {
        if self.current_action >= self.actions.len() {
            return 0;
        }

        let max_action = self.actions.len() - 1;
        let mut action = self.current_action;

        while action <= max_action && self.actions[action].may_coalesce {
            action += 1;
        }

        action = action.min(max_action);

        action - self.current_action + 1
    }

    fn get_redo_step(&self) -> Option<UndoAction> {
        self.actions.get(self.current_action).copied()
    }

    fn completed_redo_step(&mut self) {
        self.current_action += 1;
    }

    fn at_start(&self, index: usize) -> bool {
        if index == 0 {
            return true;
        }

        self.actions
            .get(index - 1)
            .is_none_or(|action| !action.may_coalesce)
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
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// The lines of a text that breaks lines only with `\n`.
    fn lines(text: &str) -> Vec<Range<usize>> {
        let mut lines = Vec::new();
        let mut start = 0;

        for (index, _) in text.match_indices('\n') {
            lines.push(start..index);
            start = index + 1;
        }

        lines.push(start..text.len());
        lines
    }

    #[test]
    fn next_groups_report_the_changes_undo_and_redo_make() {
        let mut history = ChangeHistoryDocument::new(10);

        // one group: replace 2 bytes at 3 with 5, then insert 1 at 0
        history.apply_content_changes(&[
            ContentChange {
                offset: 3,
                delete_length: 2,
                insert_length: 5,
            },
            ContentChange {
                offset: 0,
                delete_length: 0,
                insert_length: 1,
            },
        ]);
        assert_eq!(history.len(), 14);

        // undo takes the actions back last first
        let undo = history.next_undo_group();
        assert_eq!(
            undo,
            vec![
                ContentChange {
                    offset: 0,
                    delete_length: 1,
                    insert_length: 0,
                },
                ContentChange {
                    offset: 3,
                    delete_length: 5,
                    insert_length: 0,
                },
                ContentChange {
                    offset: 3,
                    delete_length: 0,
                    insert_length: 2,
                },
            ]
        );
        assert!(history.undo_group());
        assert_eq!(history.len(), 10);
        assert!(history.next_undo_group().is_empty());

        // redo repeats them in their original order
        assert_eq!(
            history.next_redo_group(),
            vec![
                ContentChange {
                    offset: 3,
                    delete_length: 2,
                    insert_length: 0,
                },
                ContentChange {
                    offset: 3,
                    delete_length: 0,
                    insert_length: 5,
                },
                ContentChange {
                    offset: 0,
                    delete_length: 0,
                    insert_length: 1,
                },
            ]
        );
        assert!(history.redo_group());
        assert_eq!(history.len(), 14);
        assert!(history.next_redo_group().is_empty());
    }

    #[test]
    fn edits_stay_fast_with_many_deletion_points() {
        let mut history = ChangeHistoryDocument::new(1_000_000);

        // 10,000 deletion points spread over the document
        for index in 0..10_000 {
            history.delete(index * 50, 1);
        }

        // Typing at the start moves every deletion point; typing at the end moves none.
        let start = Instant::now();
        for index in 0..2_000 {
            history.insert(index, 1);
            history.insert(history.len(), 1);
        }
        let elapsed = start.elapsed();

        assert_eq!(history.len(), 1_000_000 - 10_000 + 4_000);
        assert!(
            elapsed < Duration::from_millis(500),
            "4,000 edits took {:?}",
            elapsed
        );
    }

    #[test]
    fn line_states_stays_fast_on_a_large_document() {
        let line_count = 50_000;
        let mut text = (0..line_count)
            .map(|index| format!("line {}", index))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let mut history = ChangeHistoryDocument::new(text.len());

        // 5,000 deletion points spread over the document
        for index in 0..5000 {
            history.delete(index * 13, 1);
            text.remove(index * 13);
        }

        let lines = lines(&text);
        let start = Instant::now();
        let states = history.line_states(&lines);
        let elapsed = start.elapsed();

        assert!(
            states.len() > line_count - 5000,
            "a line state per remaining line"
        );
        assert!(
            states.iter().any(|state| *state != ChangeState::Original),
            "the deletions are marked"
        );
        // The TypeScript test allows 50ms; unoptimized Rust runs slower.
        assert!(
            elapsed < Duration::from_millis(500),
            "line_states took {:?}",
            elapsed
        );
    }
}
