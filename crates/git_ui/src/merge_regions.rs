//! Finds where two versions of a file changed from their common ancestor, and
//! where each of those places is in a third text, the merge result. This backs
//! `lathe --merge` when the result has no conflict markers to read, as when
//! chezmoi or another tool hands over a plain file instead of git's output.

use std::ops::Range;

type Hunks = Vec<(Range<u32>, Range<u32>)>;

/// One place where ours, theirs, or both differ from the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MergeRegion {
    /// The result's rows covering this place.
    pub result_rows: Range<u32>,
    /// The base's lines here, or `None` when there's no common ancestor.
    pub base: Option<String>,
    pub ours: String,
    pub theirs: String,
    pub ours_changed: bool,
    /// False when theirs made the same change as ours, so the region has
    /// only one change to take.
    pub theirs_changed: bool,
    /// The region starts at the end of a result whose last line has no
    /// newline, so text put there needs one first to start a line of its own.
    pub leading_newline: bool,
}

impl MergeRegion {
    /// Both sides changed this place differently.
    pub fn is_conflict(&self) -> bool {
        self.ours_changed && self.theirs_changed
    }
}

/// The places where `ours` and `theirs` differ from `base`, in order, with
/// their rows in `result`. Without a base, every place where `ours` and
/// `theirs` differ is a conflict, as when both sides added the file.
///
/// A region's result rows take in any edit the result made around it, so
/// replacing those rows never leaves part of an edit behind, and regions never
/// overlap or touch, so each can be anchored on its own.
pub(crate) fn merge_regions(
    base: Option<&str>,
    ours: &str,
    theirs: &str,
    result: &str,
) -> Vec<MergeRegion> {
    let reference = base.unwrap_or(ours);
    let ours_hunks = language::line_diff(reference, ours);
    let theirs_hunks = language::line_diff(reference, theirs);
    let result_hunks = language::line_diff(reference, result);

    let side_hunks = || ours_hunks.iter().chain(theirs_hunks.iter());
    let mut seeds: Vec<Range<u32>> = side_hunks().map(|(old, _)| old.clone()).collect();
    seeds.sort_by_key(|range| (range.start, range.end));

    // Group the sides' changes, merging any that overlap or touch, then widen
    // each group over the result's own edits within or across it. Widening
    // can make a group reach the next one, so repeat until nothing changes.
    let mut groups: Vec<Range<u32>> = Vec::new();
    for seed in seeds {
        match groups.last_mut() {
            Some(last) if seed.start <= last.end => last.end = last.end.max(seed.end),
            _ => groups.push(seed),
        }
    }
    let side_boundary_insertion =
        |row: u32| side_hunks().any(|(old, _)| old.is_empty() && old.start == row);
    loop {
        let mut changed = false;
        for group in &mut groups {
            for (old, _) in &result_hunks {
                if result_hunk_inside(old, group, &side_boundary_insertion)
                    && (old.start < group.start || old.end > group.end)
                {
                    group.start = group.start.min(old.start);
                    group.end = group.end.max(old.end);
                    changed = true;
                }
            }
        }
        let mut merged: Vec<Range<u32>> = Vec::with_capacity(groups.len());
        for group in groups.drain(..) {
            match merged.last_mut() {
                Some(last) if group.start <= last.end => {
                    last.end = last.end.max(group.end);
                    changed = true;
                }
                _ => merged.push(group),
            }
        }
        groups = merged;
        // Groups apart in the base can meet in the result, when the result
        // deleted the lines between them. They become one region, so no two
        // regions share a position in the result.
        let mut merged: Vec<Range<u32>> = Vec::with_capacity(groups.len());
        let mut last_result_rows: Option<Range<u32>> = None;
        for group in groups.drain(..) {
            let result_rows = map_group(&result_hunks, &group, |old| {
                result_hunk_inside(old, &group, &side_boundary_insertion)
            });
            match (merged.last_mut(), &last_result_rows) {
                (Some(last), Some(last_rows)) if result_rows.start <= last_rows.end => {
                    last.end = group.end;
                    changed = true;
                }
                _ => merged.push(group),
            }
            last_result_rows = Some(result_rows);
        }
        groups = merged;
        if !changed {
            break;
        }
    }

    let result_starts = line_starts(result);

    groups
        .into_iter()
        .map(|group| {
            let ours_rows = map_group(&ours_hunks, &group, |old| contains(&group, old));
            let theirs_rows = map_group(&theirs_hunks, &group, |old| contains(&group, old));
            let result_rows = map_group(&result_hunks, &group, |old| {
                result_hunk_inside(old, &group, &side_boundary_insertion)
            });
            let mut ours = text_for_rows(ours, &ours_rows);
            let mut theirs = text_for_rows(theirs, &theirs_rows);
            let result_range = byte_range_for_rows(&result_starts, &result_rows);
            // Only a file's last line can lack a newline. Where that's a side's
            // last line but the result goes on after the region, the line
            // needs one, or taking it would join the result's next line.
            if result_range.end < result.len() {
                for text in [&mut ours, &mut theirs] {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                }
            }
            let leading_newline =
                !result.is_empty() && !result.ends_with('\n') && result_range.start == result.len();
            let has_hunk = |hunks: &Hunks| hunks.iter().any(|(old, _)| contains(&group, old));
            let ours_changed = base.is_none() || has_hunk(&ours_hunks);
            let theirs_changed =
                (base.is_none() || has_hunk(&theirs_hunks)) && !(ours_changed && ours == theirs);
            MergeRegion {
                result_rows,
                base: base.map(|base| text_for_rows(base, &group)),
                ours,
                theirs,
                ours_changed,
                theirs_changed,
                leading_newline,
            }
        })
        .collect()
}

/// Whether a side's hunk lies within `group`. Every side hunk does for exactly
/// one group, since groups are built from them.
fn contains(group: &Range<u32>, old: &Range<u32>) -> bool {
    group.start <= old.start && old.end <= group.end
}

/// Whether the result's hunk at `old` belongs to `group`. It does when it
/// overlaps the group's lines, or when it's an insertion strictly inside them.
/// An insertion at the group's edge belongs to it only when a side inserted
/// there too, which is the result having taken that side's insertion; any
/// other edit next to the group is the result's own and stays outside it.
fn result_hunk_inside(
    old: &Range<u32>,
    group: &Range<u32>,
    side_boundary_insertion: &impl Fn(u32) -> bool,
) -> bool {
    if old.is_empty() {
        let row = old.start;
        if group.is_empty() {
            row == group.start
        } else if group.start < row && row < group.end {
            true
        } else {
            (row == group.start || row == group.end) && side_boundary_insertion(row)
        }
    } else if group.is_empty() {
        old.start < group.start && group.start < old.end
    } else {
        old.start < group.end && old.end > group.start
    }
}

/// The rows of a version that stand for `group`'s rows of the reference text,
/// given that version's diff from the reference and which of its hunks fall
/// inside the group. Lines between the group's edges and its hunks are
/// unchanged, so they map one to one.
fn map_group(
    hunks: &[(Range<u32>, Range<u32>)],
    group: &Range<u32>,
    inside: impl Fn(&Range<u32>) -> bool,
) -> Range<u32> {
    let mut delta: i64 = 0;
    let mut first = None;
    let mut last = None;
    for (old, new) in hunks {
        if inside(old) {
            first.get_or_insert((old, new));
            last = Some((old, new));
        } else if old.end <= group.start {
            delta = i64::from(new.end) - i64::from(old.end);
        } else if old.start >= group.end {
            break;
        }
    }
    match (first, last) {
        (Some((first_old, first_new)), Some((last_old, last_new))) => {
            let start = first_new.start - (first_old.start - group.start);
            let end = last_new.end + (group.end - last_old.end);
            start..end.max(start)
        }
        _ => {
            let shift = |row: u32| u32::try_from(i64::from(row) + delta).unwrap_or(0);
            shift(group.start)..shift(group.end)
        }
    }
}

/// The lines of `text` in `rows`, with their line endings.
pub(crate) fn text_for_rows(text: &str, rows: &Range<u32>) -> String {
    let skip = rows.start as usize;
    let take = rows.end.saturating_sub(rows.start) as usize;
    text.split_inclusive('\n').skip(skip).take(take).collect()
}

/// Byte offset of the start of each line of `text`, plus its length.
pub(crate) fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
    if starts.last() != Some(&text.len()) {
        starts.push(text.len());
    }
    starts
}

pub(crate) fn byte_range_for_rows(starts: &[usize], rows: &Range<u32>) -> Range<usize> {
    let offset = |row: u32| {
        starts
            .get(row as usize)
            .or(starts.last())
            .copied()
            .unwrap_or(0)
    };
    offset(rows.start)..offset(rows.end)
}

/// Git-style conflict markers for a region both sides changed, with the base
/// section when there is one. Each section ends with a newline, as git
/// writes them, so the markers stay on lines of their own.
pub(crate) fn conflict_marker_text(
    region: &MergeRegion,
    ours_label: &str,
    theirs_label: &str,
) -> String {
    let section = |text: &str| {
        if text.is_empty() || text.ends_with('\n') {
            text.to_string()
        } else {
            format!("{text}\n")
        }
    };
    let lead = if region.leading_newline { "\n" } else { "" };
    let mut markers = format!("{lead}<<<<<<< {ours_label}\n{}", section(&region.ours));
    if let Some(base) = &region.base {
        markers.push_str(&format!("||||||| base\n{}", section(base)));
    }
    markers.push_str(&format!(
        "=======\n{}>>>>>>> {theirs_label}\n",
        section(&region.theirs)
    ));
    markers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(
        result_rows: Range<u32>,
        base: Option<&str>,
        ours: &str,
        theirs: &str,
        ours_changed: bool,
        theirs_changed: bool,
    ) -> MergeRegion {
        MergeRegion {
            result_rows,
            base: base.map(str::to_string),
            ours: ours.to_string(),
            theirs: theirs.to_string(),
            ours_changed,
            theirs_changed,
            leading_newline: false,
        }
    }

    #[test]
    fn test_identical_inputs_have_no_regions() {
        let text = "a\nb\nc\n";
        assert!(merge_regions(Some(text), text, text, text).is_empty());
    }

    #[test]
    fn test_one_sided_change_in_an_unmerged_result() {
        // chezmoi's VS Code setup: ours and base are the rendered target, theirs
        // is the edited file on disk, and the result is the source file.
        let base = "a\nb\nc\nd\n";
        let theirs = "a\nB\nc\nd\ne\n";
        assert_eq!(
            merge_regions(Some(base), base, theirs, base),
            vec![
                region(1..2, Some("b\n"), "b\n", "B\n", false, true),
                region(4..4, Some(""), "", "e\n", false, true),
            ]
        );
    }

    #[test]
    fn test_result_edits_outside_regions_shift_rows() {
        // A template source with a line of its own above the change.
        let base = "a\nb\nc\n";
        let theirs = "a\nb\nC\n";
        let result = "{{ header }}\na\nb\nc\n";
        assert_eq!(
            merge_regions(Some(base), base, theirs, result),
            vec![region(3..4, Some("c\n"), "c\n", "C\n", false, true)]
        );
    }

    #[test]
    fn test_region_widens_over_result_edit_it_overlaps() {
        // The result changed lines 1-2 while theirs changed line 2 alone, so
        // taking theirs must replace both result lines and bring line 1 back
        // from theirs.
        let base = "a\nb\nc\nd\n";
        let theirs = "a\nb\nC\nd\n";
        let result = "a\nx\ny\nd\n";
        assert_eq!(
            merge_regions(Some(base), base, theirs, result),
            vec![region(
                1..3,
                Some("b\nc\n"),
                "b\nc\n",
                "b\nC\n",
                false,
                true
            )]
        );
    }

    #[test]
    fn test_conflict_and_identical_change() {
        let base = "a\nb\nc\nd\ne\n";
        let ours = "a\nB1\nc\nD\ne\n";
        let theirs = "a\nB2\nc\nD\ne\n";
        assert_eq!(
            merge_regions(Some(base), ours, theirs, ours),
            vec![
                region(1..2, Some("b\n"), "B1\n", "B2\n", true, true),
                region(3..4, Some("d\n"), "D\n", "D\n", true, false),
            ]
        );
    }

    #[test]
    fn test_touching_changes_form_one_region() {
        let base = "a\nb\nc\n";
        let ours = "a\nB\nc\n";
        let theirs = "a\nb\nC\n";
        assert_eq!(
            merge_regions(Some(base), ours, theirs, base),
            vec![region(1..3, Some("b\nc\n"), "B\nc\n", "b\nC\n", true, true)]
        );
    }

    #[test]
    fn test_result_that_took_an_insertion_covers_it() {
        let base = "a\nb\n";
        let ours = "a\nnew\nb\n";
        assert_eq!(
            merge_regions(Some(base), ours, base, ours),
            vec![region(1..2, Some(""), "new\n", "", true, false)]
        );
    }

    #[test]
    fn test_without_base_differences_are_conflicts() {
        let ours = "a\nb\nc\n";
        let theirs = "a\nB\nc\n";
        assert_eq!(
            merge_regions(None, ours, theirs, ours),
            vec![region(1..2, None, "b\n", "B\n", true, true)]
        );
    }

    #[test]
    fn test_groups_meeting_in_the_result_become_one_region() {
        // The result deleted "b", which kept ours' two insertions apart.
        let base = "a\nb\nc\n";
        let ours = "a\nX\nb\nY\nc\n";
        assert_eq!(
            merge_regions(Some(base), ours, base, "a\nc\n"),
            vec![region(1..1, Some("b\n"), "X\nb\nY\n", "b\n", true, false)]
        );
    }

    #[test]
    fn test_last_lines_without_newlines() {
        // Insertions after a result whose last line has no newline.
        let regions = merge_regions(Some("a\nb\n"), "a\nb\n1\n", "a\nb\n2\n", "a\nb");
        assert_eq!(regions.len(), 1);
        assert!(regions[0].leading_newline);
        assert_eq!(regions[0].result_rows, 2..2);
        assert!(
            conflict_marker_text(&regions[0], "LOCAL", "REMOTE").starts_with("\n<<<<<<< LOCAL\n")
        );

        // A side's last line, without a newline, before more of the result.
        let regions = merge_regions(Some("a\nb\n"), "a\nB", "a\nb\n", "a\nb\nc\n");
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].ours, "B\n");
        assert!(!regions[0].leading_newline);
    }

    #[test]
    fn test_conflict_markers() {
        let conflict = region(0..1, Some("b"), "B1\n", "B2", true, true);
        assert_eq!(
            conflict_marker_text(&conflict, "LOCAL", "REMOTE"),
            "<<<<<<< LOCAL\nB1\n||||||| base\nb\n=======\nB2\n>>>>>>> REMOTE\n"
        );
    }
}
