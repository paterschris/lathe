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
