#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UndoAt {
    Insert,
    Remove,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct UndoAction {
    pub(super) at: UndoAt,
    may_coalesce: bool,
    pub(super) position: usize,
    pub(super) length: usize,
    // Scintilla also keeps the inserted or deleted text, to change its own buffer on undo
    // and redo. Here the editor owns the text and the change history only needs positions
    // and lengths, so the text is not kept.
}

#[derive(Default)]
pub(super) struct UndoHistory {
    pub(super) actions: Vec<UndoAction>,
    pub(super) current_action: usize,
    save_point: isize,
    detach_point: Option<usize>,
}

impl UndoHistory {
    // Appends one action. Scintilla works out itself whether an action joins the current
    // undo group; here the group is decided by the caller (one editor change event).
    pub(super) fn append_action(
        &mut self,
        at: UndoAt,
        position: usize,
        length: usize,
        may_coalesce: bool,
    ) {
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
    pub(super) fn close_group(&mut self) {
        if self.current_action > 0 {
            if let Some(previous) = self.actions.get_mut(self.current_action - 1) {
                previous.may_coalesce = false;
            }
        }
    }

    pub(super) fn delete_undo_history(&mut self) {
        self.actions.clear();
        self.current_action = 0;
        self.save_point = 0;
        self.detach_point = None;
    }

    pub(super) fn set_save_point(&mut self) {
        self.save_point = self.current_action as isize;
        self.detach_point = None;
    }

    pub(super) fn before_save_point(&self) -> bool {
        self.save_point < 0 || self.save_point > self.current_action as isize
    }

    pub(super) fn previous_before_save_point(&self) -> bool {
        self.save_point < 0 || self.save_point >= self.current_action as isize
    }

    pub(super) fn before_reachable_save_point(&self) -> bool {
        self.save_point > 0 && self.save_point > self.current_action as isize
    }

    pub(super) fn after_save_point(&self) -> bool {
        self.save_point >= 0 && self.save_point <= self.current_action as isize
    }

    pub(super) fn after_detach_point(&self) -> bool {
        self.detach_point
            .is_some_and(|point| point < self.current_action)
    }

    pub(super) fn after_or_at_detach_point(&self) -> bool {
        self.detach_point
            .is_some_and(|point| point <= self.current_action)
    }

    pub(super) fn can_undo(&self) -> bool {
        self.current_action > 0 && !self.actions.is_empty()
    }

    pub(super) fn start_undo(&self) -> usize {
        if self.current_action == 0 {
            return 0;
        }

        let mut action = self.current_action - 1;

        while action > 0 && !self.at_start(action) {
            action -= 1;
        }

        self.current_action - action
    }

    pub(super) fn get_undo_step(&self) -> Option<UndoAction> {
        self.actions
            .get(self.current_action.checked_sub(1)?)
            .copied()
    }

    pub(super) fn completed_undo_step(&mut self) {
        self.current_action = self.current_action.saturating_sub(1);
    }

    pub(super) fn can_redo(&self) -> bool {
        self.actions.len() > self.current_action
    }

    pub(super) fn start_redo(&self) -> usize {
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

    pub(super) fn get_redo_step(&self) -> Option<UndoAction> {
        self.actions.get(self.current_action).copied()
    }

    pub(super) fn completed_redo_step(&mut self) {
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
