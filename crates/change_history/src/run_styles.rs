/// Faithful port of the parts of Scintilla's RunStyles (and the Partitioning under it)
/// that the change log uses. As in Scintilla a zero length run may sit at the end of the
/// text, which is what `value_at(length)` reports.
pub(super) struct RunStyles {
    // Run starts, as in Scintilla's Partitioning: the end of the last run is `total`, and
    // a run whose start equals `total` is the zero length run Scintilla keeps at the end.
    starts: Vec<usize>,
    values: Vec<u8>,
    total: usize,
}

impl RunStyles {
    pub(super) fn new() -> Self {
        Self {
            starts: vec![0],
            values: vec![0],
            total: 0,
        }
    }

    pub(super) fn length(&self) -> usize {
        self.total
    }

    pub(super) fn value_at(&self, position: usize) -> u8 {
        self.values[self.run_from_position(position)]
    }

    pub(super) fn end_run(&self, position: usize) -> usize {
        let run = self.run_from_position(position);

        if run + 1 < self.starts.len() {
            self.starts[run + 1]
        } else {
            self.total
        }
    }

    pub(super) fn fill_range(&mut self, position: usize, value: u8, fill_length: usize) {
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

    pub(super) fn insert_space(&mut self, position: usize, insert_length: usize) {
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

    pub(super) fn delete_all(&mut self) {
        self.starts = vec![0];
        self.values = vec![0];
        self.total = 0;
    }

    pub(super) fn delete_range(&mut self, position: usize, delete_length: usize) {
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
