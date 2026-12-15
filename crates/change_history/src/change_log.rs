use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Insertion,
    Deletion,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ChangeSpan {
    start: usize,
    pub(super) length: usize,
    pub(super) edition: u8,
    pub(super) count: usize,
    direction: Direction,
}

#[derive(Default)]
pub(super) struct ChangeStack {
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

    pub(super) fn set_save_point(&mut self) {
        for change in &mut self.changes {
            if change.edition == CHANGE_MODIFIED {
                change.edition = CHANGE_SAVED;
            }
        }
    }
}

pub(super) struct ChangeLog {
    change_stack: ChangeStack,
    insert_edition: RunStyles,
    delete_edition: EditionVector,
}

impl ChangeLog {
    pub(super) fn new() -> Self {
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

    pub(super) fn insert_space(&mut self, position: usize, insert_length: usize) {
        self.insert_edition.insert_space(position, insert_length);
        self.delete_edition.insert_space(position, insert_length);
    }

    pub(super) fn delete_range(&mut self, position: usize, delete_length: usize) {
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

    pub(super) fn insert(&mut self, start: usize, length: usize, edition: u8) {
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

    pub(super) fn push_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        self.delete_edition
            .push_deletion_at(position, edition_count);
    }

    pub(super) fn insert_front_deletion_at(
        &mut self,
        position: usize,
        edition_count: EditionCount,
    ) {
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

    pub(super) fn delete_range_saving_history(&mut self, position: usize, delete_length: usize) {
        self.save_history_for_delete(position, delete_length);
        self.delete_range(position, delete_length);
    }

    pub(super) fn set_save_point(&mut self) {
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

    pub(super) fn length(&self) -> usize {
        self.insert_edition.length()
    }

    pub(super) fn edition_at(&self, position: usize) -> u8 {
        self.insert_edition.value_at(position)
    }

    pub(super) fn edition_end_run(&self, position: usize) -> usize {
        self.insert_edition.end_run(position)
    }

    pub(super) fn edition_deletes_at(&self, position: usize) -> u32 {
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

    pub(super) fn edition_next_delete(&self, position: usize) -> usize {
        self.delete_edition.position_next(position)
    }

    fn value_at_deletion(&self, position: usize) -> Option<&EditionSet> {
        self.delete_edition.value_at(position)
    }
}

pub(super) struct ChangeHistory {
    change_log: ChangeLog,
    change_log_reversions: Option<ChangeLog>,
}

impl ChangeHistory {
    pub(super) fn new(length: usize) -> Self {
        let mut change_log = ChangeLog::new();
        change_log.clear(length);

        Self {
            change_log,
            change_log_reversions: None,
        }
    }

    pub(super) fn insert(&mut self, position: usize, insert_length: usize, before_save: bool) {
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

    pub(super) fn delete_range(&mut self, position: usize, delete_length: usize, reverting: bool) {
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

    pub(super) fn delete_range_saving_history(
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

    pub(super) fn start_reversion(&mut self) {
        if self.change_log_reversions.is_none() {
            let mut reversions = ChangeLog::new();
            reversions.clear(self.change_log.length());
            self.change_log_reversions = Some(reversions);
        }
    }

    pub(super) fn end_reversion(&mut self) {
        self.change_log_reversions = None;
    }

    pub(super) fn set_save_point(&mut self) {
        self.change_log.set_save_point();
        self.end_reversion();
    }

    pub(super) fn undo_delete_step(
        &mut self,
        position: usize,
        delete_length: usize,
        is_detached: bool,
    ) {
        self.change_log.insert_space(position, delete_length);
        self.change_log.pop_deletion(position, delete_length);

        if let Some(reversions) = &mut self.change_log_reversions {
            reversions.insert_space(position, delete_length);

            if !is_detached {
                reversions.insert(position, delete_length, CHANGE_REVERTED_ORIGINAL);
            }
        }
    }

    pub(super) fn edition_at(&self, position: usize) -> u8 {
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

    pub(super) fn edition_end_run(&self, position: usize) -> usize {
        if let Some(reversions) = &self.change_log_reversions {
            return self
                .change_log
                .edition_end_run(position)
                .min(reversions.edition_end_run(position));
        }

        self.change_log.edition_end_run(position)
    }

    pub(super) fn edition_deletes_at(&self, position: usize) -> u32 {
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

    pub(super) fn edition_next_delete(&self, position: usize) -> usize {
        if let Some(reversions) = &self.change_log_reversions {
            return self
                .change_log
                .edition_next_delete(position)
                .min(reversions.edition_next_delete(position));
        }

        self.change_log.edition_next_delete(position)
    }
}
