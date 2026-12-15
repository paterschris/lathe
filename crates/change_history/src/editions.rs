#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EditionCount {
    pub(super) edition: u8,
    pub(super) count: usize,
}

pub(super) type EditionSet = Vec<EditionCount>;

pub(super) fn edition_set_push(set: &mut EditionSet, edition_count: EditionCount) {
    match set.last_mut() {
        Some(last) if last.edition == edition_count.edition => last.count += edition_count.count,
        _ => set.push(edition_count),
    }
}

pub(super) fn edition_set_pop(set: &mut EditionSet) {
    if let Some(last) = set.last_mut() {
        if last.count <= 1 {
            set.pop();
        } else {
            last.count -= 1;
        }
    }
}

/// Faithful port of the parts of Scintilla's `SparseVector<EditionSet>` in use.
///
/// The points are kept sorted by position in a vector: an edit only shifts the points
/// after it, in place, so typing after the last deletion point costs nothing.
pub(super) struct EditionVector {
    values: Vec<(usize, EditionSet)>,
    total: usize,
}

impl EditionVector {
    pub(super) fn new() -> Self {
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

    pub(super) fn value_at(&self, position: usize) -> Option<&EditionSet> {
        let index = self.index_of(position).ok()?;
        Some(&self.values[index].1)
    }

    pub(super) fn value_at_mut(&mut self, position: usize) -> Option<&mut EditionSet> {
        let index = self.index_of(position).ok()?;
        Some(&mut self.values[index].1)
    }

    pub(super) fn set_value_at(&mut self, position: usize, value: Option<EditionSet>) {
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

    pub(super) fn extract(&mut self, position: usize) -> Option<EditionSet> {
        // the value is moved out of the sparse vector whatever its position is
        let index = self.index_of(position).ok()?;
        Some(self.values.remove(index).1)
    }

    pub(super) fn insert_space(&mut self, position: usize, insert_length: usize) {
        if insert_length == 0 {
            return;
        }

        let start = self.first_at_or_after(position);
        for (key, _) in &mut self.values[start..] {
            *key += insert_length;
        }
        self.total += insert_length;
    }

    pub(super) fn delete_range(&mut self, position: usize, delete_length: usize) {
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

    pub(super) fn delete_all(&mut self) {
        self.values.clear();
        self.total = 0;
    }

    pub(super) fn position_next(&self, position: usize) -> usize {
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

    pub(super) fn push_deletion_at(&mut self, position: usize, edition_count: EditionCount) {
        edition_set_push(self.entry(position), edition_count);
    }

    pub(super) fn insert_front_deletion_at(
        &mut self,
        position: usize,
        edition_count: EditionCount,
    ) {
        self.entry(position).insert(0, edition_count);
    }
}
