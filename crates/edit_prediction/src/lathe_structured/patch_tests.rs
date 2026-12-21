use anyhow::{Context as _, Result};
use gpui::TestAppContext;
use indoc::indoc;
use pretty_assertions::assert_eq;
use project::{FakeFs, Project};
use serde_json::json;
use util::path;

use super::{
    super::{all_hunks_start_before_first_line, prediction_edits_for_patch},
    init_test,
};

async fn apply_patch(
    content: &str,
    patch: &str,
    structured: bool,
    cx: &mut TestAppContext,
) -> Result<String> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "file": content }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let (buffer, _snapshot, edits, _cursor_position) =
        prediction_edits_for_patch(patch, &project, structured, &mut cx.to_async())
            .await?
            .context("patch resolved to no file")?;
    buffer.update(cx, |buffer, cx| buffer.edit(edits, None, cx));
    Ok(buffer.read_with(cx, |buffer, _| buffer.text()))
}

#[gpui::test]
async fn test_structured_patch_refuses_context_free_hunks(cx: &mut TestAppContext) {
    init_test(cx);

    // A `diff -U0` insertion after line 1 has nothing to locate it by.
    let after_first_line = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -1,0 +2 @@
        +middle
    "};
    assert!(
        apply_patch("one\ntwo\n", after_first_line, true, cx)
            .await
            .is_err()
    );
    // Hosted Zeta keeps upstream's behavior.
    assert_eq!(
        apply_patch("one\ntwo\n", after_first_line, false, cx)
            .await
            .unwrap(),
        "middle\none\ntwo\n"
    );

    // `-0,0` puts the insertion before the first line, so it can be located.
    let before_first_line = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -0,0 +1 @@
        +first
    "};
    assert_eq!(
        apply_patch("one\ntwo\n", before_first_line, true, cx)
            .await
            .unwrap(),
        "first\none\ntwo\n"
    );

    // In an empty file the only place to insert is the start.
    let into_empty_file = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -1,0 +1 @@
        +first
    "};
    assert_eq!(
        apply_patch("", into_empty_file, true, cx).await.unwrap(),
        "first\n"
    );
}

#[gpui::test]
async fn test_structured_patch_repeated_lines_use_line_number(cx: &mut TestAppContext) {
    init_test(cx);

    // The context (three "x" lines) also matches starting one line earlier, and
    // that earlier match hides this one from `match_indices`.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,3 +2,4 @@
         x
         x
         x
        +y
    "};
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, true, cx).await.unwrap(),
        "x\nx\nx\nx\ny\n"
    );
    // Hosted Zeta keeps upstream's behavior: the single visible match.
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, false, cx).await.unwrap(),
        "x\nx\nx\ny\nx\n"
    );

    // Line numbers that point nowhere useful use the single visible match.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -40,3 +40,4 @@
         x
         x
         x
        +y
    "};
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, true, cx).await.unwrap(),
        "x\nx\nx\ny\nx\n"
    );
}

#[gpui::test]
async fn test_structured_patch_stated_line_ending_inside_a_character(cx: &mut TestAppContext) {
    init_test(cx);

    // Checking for the context on the stated line ends partway through the emoji.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,1 +2,2 @@
         a
        +b
    "};
    assert_eq!(
        apply_patch("a\n😀\n", patch, true, cx).await.unwrap(),
        "a\nb\n😀\n"
    );
}

#[gpui::test]
async fn test_structured_patch_ignores_overlapping_match_inside_a_line(cx: &mut TestAppContext) {
    init_test(cx);

    // "a\nba\n" also occurs starting at the second character of line 2,
    // overlapping the match on line 1. That occurrence isn't a line start, so
    // the single real match is used.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,2 +2,3 @@
         a
         ba
        +c
    "};
    assert_eq!(
        apply_patch("a\nba\nba\n", patch, true, cx).await.unwrap(),
        "a\nba\nc\nba\n"
    );
}

#[gpui::test]
async fn test_structured_patch_refuses_context_free_hunks_it_cannot_place(cx: &mut TestAppContext) {
    init_test(cx);

    // Each of these has a context-free hunk that does not insert before the
    // first line, or headers that don't say where it goes.
    for patch in [
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ -0,0 +0,0 @@
            @@ -1,0 +2 @@
            +inserted
        "},
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ ... @@
            +first
            @@ -0,0 +1 @@
            +second
        "},
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ -0,0 +1 @@
            +first
            @@ -2,0 +3 @@
            +third
        "},
    ] {
        assert!(
            apply_patch("one\ntwo\n", patch, true, cx).await.is_err(),
            "{patch}"
        );
    }

    // A context-free hunk is located by a header that inserts before the
    // first line, even when its counts claim more lines than follow.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -0,0 +1,3 @@
        +first
    "};
    assert_eq!(
        apply_patch("one\ntwo\n", patch, true, cx).await.unwrap(),
        "first\none\ntwo\n"
    );
}

#[test]
fn test_all_hunks_start_before_first_line() {
    assert!(all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        @@ -0,0 +1 @@
        +first
    "}));
    assert!(!all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        @@ -1,0 +2 @@
        +second
    "}));
    assert!(!all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        +no header
    "}));
}
