//! Runs change history scripts through the Rust port and prints the same output as
//! Scintilla's C++ harness that drove real Scintilla (`test/cpp/harness.cpp` in
//! show-unsaved-changes, <https://github.com/rosebled/show-unsaved-changes>, the TypeScript
//! project the port came from). Used by the scenario and differential tests.
//!
//! Script input (one operation per line, `#` starts a comment):
//!   I <pos> <text>     insert text (escapes: \n \r \t \\)
//!   D <pos> <len>      delete len bytes
//!   F <pos> <len> <t>  one change event: delete then insert (same undo group)
//!   U [n]              undo n undo groups (default 1)
//!   R [n]              redo n
//!   S                  set save point
//!   C                  clear change history (SCI_EMPTYUNDOBUFFER + reset)
//!   M                  print "M <digits>" with one digit per line (0 none, 1..4 edition)
//!   T                  print "T <text>" (escaped)
//!   W                  print every edition / deletion bit, as the harness does
//!   X                  print the deletion points, as the harness does
//!
//! Positions in these scripts are byte offsets, matching the harness.

use change_history::{ChangeHistoryDocument, ChangeState, ContentChange};
use std::collections::BTreeMap;
use std::ops::Range;

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for character in text.chars() {
        match character {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\\' => escaped.push_str("\\\\"),
            _ => escaped.push(character),
        }
    }

    escaped
}

fn unescape(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut characters = text.chars();

    while let Some(character) = characters.next() {
        if character != '\\' {
            unescaped.push(character);
            continue;
        }

        match characters.next() {
            Some('n') => unescaped.push('\n'),
            Some('r') => unescaped.push('\r'),
            Some('t') => unescaped.push('\t'),
            Some('\\') => unescaped.push('\\'),
            Some(other) => unescaped.push(other),
            None => unescaped.push('\\'),
        }
    }

    unescaped
}

fn read_int(line: &str, index: &mut usize) -> Option<i64> {
    let bytes = line.as_bytes();

    while *index < bytes.len() && bytes[*index] == b' ' {
        *index += 1;
    }

    let begin = *index;

    if *index < bytes.len() && (bytes[*index] == b'-' || bytes[*index] == b'+') {
        *index += 1;
    }

    while *index < bytes.len() && bytes[*index].is_ascii_digit() {
        *index += 1;
    }

    if *index == begin {
        return None;
    }

    line.get(begin..*index)?.parse().ok()
}

fn read_text<'a>(line: &'a str, index: &mut usize) -> &'a str {
    // exactly one separating space precedes the text, which may itself contain spaces
    if *index < line.len() && line.as_bytes()[*index] == b' ' {
        *index += 1;
    }

    &line[*index..]
}

fn position(value: i64) -> usize {
    usize::try_from(value).unwrap_or(0)
}

/// The shadow of the document's text, which the port itself doesn't keep: `T` prints it
/// and `M` splits it into lines. Positions are adjusted here, in the text, exactly as the
/// port used to adjust them when it kept the text, so the port only ever sees positions
/// that are on the text and on character boundaries.
pub struct Driver {
    pub history: ChangeHistoryDocument,
    pub text: String,
    /// The text at every undo position that can still be reached by undo or redo.
    texts: BTreeMap<usize, String>,
}

fn floor_char_boundary(text: &str, position: usize) -> usize {
    let mut position = position.min(text.len());

    while !text.is_char_boundary(position) {
        position -= 1;
    }

    position
}

impl Driver {
    pub fn new() -> Self {
        Self {
            history: ChangeHistoryDocument::new(0),
            text: String::new(),
            texts: BTreeMap::from([(0, String::new())]),
        }
    }

    /// One change event: an optional deletion followed by an optional insertion at the
    /// same offset, as one undo group.
    pub fn change(&mut self, offset: usize, delete_length: usize, insert: &str) {
        let mut changes = Vec::new();

        if delete_length > 0 {
            // clamped to the text before flooring, as the port did
            let clamped = offset.min(self.text.len());
            let delete_length = delete_length.min(self.text.len() - clamped);
            let position = floor_char_boundary(&self.text, clamped);
            let end = floor_char_boundary(&self.text, position + delete_length);

            if end > position {
                self.text.replace_range(position..end, "");
                changes.push(ContentChange {
                    offset: position,
                    delete_length: end - position,
                    insert_length: 0,
                });
            }
        }

        if !insert.is_empty() {
            let position = floor_char_boundary(&self.text, offset);

            self.text.insert_str(position, insert);
            changes.push(ContentChange {
                offset: position,
                delete_length: 0,
                insert_length: insert.len(),
            });
        }

        if changes.is_empty() {
            return;
        }

        self.history.apply_content_changes(&changes);
        assert_eq!(self.history.len(), self.text.len());

        let position = self.history.undo_position();
        self.texts.split_off(&position);
        self.texts.insert(position, self.text.clone());
    }

    pub fn undo(&mut self) -> bool {
        let changes = self.history.next_undo_group();

        if !self.history.undo_group() {
            assert!(changes.is_empty());
            return false;
        }

        self.restore(&changes);
        true
    }

    pub fn redo(&mut self) -> bool {
        let changes = self.history.next_redo_group();

        if !self.history.redo_group() {
            assert!(changes.is_empty());
            return false;
        }

        self.restore(&changes);
        true
    }

    /// Moves the shadow text to the one recorded at the new undo position, checking that
    /// the changes the port reported for the undo or redo turn the old text into it: the
    /// bytes they keep must be the same bytes at the same places.
    fn restore(&mut self, changes: &[ContentChange]) {
        let target = self
            .texts
            .get(&self.history.undo_position())
            .expect("a text for every reachable undo position")
            .clone();

        let mut bytes: Vec<Option<u8>> = self.text.bytes().map(Some).collect();
        for change in changes {
            bytes.splice(
                change.offset..change.offset + change.delete_length,
                std::iter::repeat_n(None, change.insert_length),
            );
        }

        assert_eq!(bytes.len(), target.len(), "{changes:?} changed the length");
        for (index, byte) in bytes.iter().enumerate() {
            if let Some(byte) = byte {
                assert_eq!(
                    *byte,
                    target.as_bytes()[index],
                    "{changes:?} moved the byte at {index}"
                );
            }
        }

        self.text = target;
        assert_eq!(self.history.len(), self.text.len());
    }

    pub fn clear(&mut self) {
        self.history.clear(self.text.len());
        self.texts = BTreeMap::from([(0, self.text.clone())]);
    }

    /// The lines of the text as Scintilla splits them, on CR, LF and CRLF, each without
    /// its line break.
    pub fn lines(&self) -> Vec<Range<usize>> {
        let bytes = self.text.as_bytes();
        let mut starts = vec![0];

        for index in 0..bytes.len() {
            if bytes[index] == b'\n' {
                starts.push(index + 1);
            } else if bytes[index] == b'\r' && bytes.get(index + 1) != Some(&b'\n') {
                starts.push(index + 1);
            }
        }

        (0..starts.len())
            .map(|line| {
                let end = if line + 1 == starts.len() {
                    bytes.len()
                } else {
                    let next = starts[line + 1];

                    if bytes[next - 1] == b'\n' && next >= 2 && bytes[next - 2] == b'\r' {
                        next - 2
                    } else {
                        next - 1
                    }
                };

                starts[line]..end
            })
            .collect()
    }
}

pub fn run_script(script: &str) -> String {
    let mut driver = Driver::new();
    let mut output: Vec<String> = Vec::new();

    for raw in script.split('\n') {
        let line = match raw.find('#') {
            Some(comment) => &raw[..comment],
            None => raw,
        };

        if line.is_empty() {
            continue;
        }

        let operation = line.as_bytes()[0];
        let mut index = 1;

        match operation {
            b'I' => {
                let Some(offset) = read_int(line, &mut index) else {
                    continue;
                };
                let text = unescape(read_text(line, &mut index));

                driver.change(position(offset), 0, &text);
            }
            b'D' => {
                let Some(offset) = read_int(line, &mut index) else {
                    continue;
                };
                let Some(length) = read_int(line, &mut index) else {
                    continue;
                };

                driver.change(position(offset), position(length), "");
            }
            b'F' => {
                let Some(offset) = read_int(line, &mut index) else {
                    continue;
                };
                let Some(length) = read_int(line, &mut index) else {
                    continue;
                };
                let text = unescape(read_text(line, &mut index));

                driver.change(position(offset), position(length), &text);
            }
            b'U' => {
                let groups = read_int(line, &mut index).unwrap_or(1);

                for _group in 0..groups {
                    if !driver.undo() {
                        break;
                    }
                }
            }
            b'R' => {
                let groups = read_int(line, &mut index).unwrap_or(1);

                for _group in 0..groups {
                    if !driver.redo() {
                        break;
                    }
                }
            }
            b'S' => driver.history.set_save_point(),
            b'C' => driver.clear(),
            b'M' => {
                let digits: String = driver
                    .history
                    .line_states(&driver.lines())
                    .into_iter()
                    .map(|state| char::from_digit(state as u32, 10).unwrap_or('0'))
                    .collect();

                output.push(format!("M {}", digits));
                check_marked_lines(&driver);
            }
            b'W' => output.push(driver.history.debug_state()),
            b'X' => {
                let points = driver.history.debug_deletions();

                if points.is_empty() {
                    output.push("X".to_owned());
                } else {
                    output.push(format!("X {}", points));
                }
            }
            b'T' => output.push(format!("T {}", escape(&driver.text))),
            _ => {}
        }
    }

    output.join("\n") + if output.is_empty() { "" } else { "\n" }
}

/// `marked_lines` must give the same marks as `line_states`, for text that breaks
/// lines only with `\n` (as Zed's buffers do).
pub fn check_marked_lines(driver: &Driver) {
    let text = &driver.text;
    if text.contains('\r') {
        return;
    }

    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect();
    let line_of =
        |offset: usize| (line_starts.partition_point(|start| *start <= offset) - 1) as u32;

    let mut expected: Vec<(Range<u32>, ChangeState)> = Vec::new();
    for (line, state) in driver
        .history
        .line_states(&driver.lines())
        .into_iter()
        .enumerate()
    {
        let line = line as u32;
        if state == ChangeState::Original {
            continue;
        }
        match expected.last_mut() {
            Some((range, last)) if range.end == line && *last == state => range.end = line + 1,
            _ => expected.push((line..line + 1, state)),
        }
    }

    assert_eq!(
        driver.history.marked_lines(line_of),
        expected,
        "text: {text:?}"
    );
}

/// The first line where two outputs differ, for assertion messages.
pub fn first_difference(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();

    for (index, (expected_line, actual_line)) in
        expected_lines.iter().zip(actual_lines.iter()).enumerate()
    {
        if expected_line != actual_line {
            return format!(
                "line {}:\n  expected: {}\n  actual:   {}",
                index + 1,
                expected_line,
                actual_line
            );
        }
    }

    if expected_lines.len() != actual_lines.len() {
        return format!(
            "expected {} lines, got {}",
            expected_lines.len(),
            actual_lines.len()
        );
    }

    "outputs differ after escaping".to_owned()
}
