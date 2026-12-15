use super::editor_integration::disjoint_display_ranges;
use super::*;
use crate::DisplayRow;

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
