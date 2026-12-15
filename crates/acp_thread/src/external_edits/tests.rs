use super::*;

fn edit(old_text: Option<&str>, new_text: &str) -> ReportedEdit {
    ReportedEdit {
        old_text: old_text.map(Into::into),
        new_text: new_text.into(),
        file_existed: None,
    }
}

#[test]
fn test_text_before_edits() {
    // One snippet replacement.
    assert_eq!(
        text_before_edits("a\nB\nc\n", &[edit(Some("b"), "B")], Some(true)).unwrap(),
        Some("a\nb\nc\n".into())
    );
    // Whole-file old and new text.
    assert_eq!(
        text_before_edits("x\ny\n", &[edit(Some("x\n"), "x\ny\n")], Some(true)).unwrap(),
        Some("x\n".into())
    );
    // Several edits are undone latest first, so a later edit can build on an earlier one.
    assert_eq!(
        text_before_edits(
            "one TWO three\n",
            &[edit(Some("two"), "Two"), edit(Some("Two"), "TWO")],
            Some(true)
        )
        .unwrap(),
        Some("one two three\n".into())
    );
    // Reported Windows line endings match the buffer's normalized text.
    assert_eq!(
        text_before_edits("a\nB\nc\n", &[edit(Some("a\r\nb"), "a\r\nB")], Some(true)).unwrap(),
        Some("a\nb\nc\n".into())
    );
    // A byte order mark the agent read from the file isn't in the buffer.
    assert_eq!(
        text_before_edits(
            "A\nb\n",
            &[edit(Some("\u{feff}a"), "\u{feff}A")],
            Some(true)
        )
        .unwrap(),
        Some("a\nb\n".into())
    );
    assert_eq!(
        text_before_edits("new\n", &[edit(None, "\u{feff}new\n")], Some(false)).unwrap(),
        None
    );
    // U+FEFF anywhere but the start of the file is content, and stays.
    assert_eq!(
        text_before_edits("prefix B\n", &[edit(Some("\u{feff}b"), "B")], Some(true)).unwrap(),
        Some("prefix \u{feff}b\n".into())
    );
    assert_eq!(
        text_before_edits(
            "prefix \u{feff}B\n",
            &[edit(Some("\u{feff}b"), "\u{feff}B")],
            Some(true)
        )
        .unwrap(),
        Some("prefix \u{feff}b\n".into())
    );
    // Text at the start that also appears later with a real U+FEFF is ambiguous.
    assert!(
        text_before_edits(
            "A\nx \u{feff}A\n",
            &[edit(Some("\u{feff}a"), "\u{feff}A")],
            Some(true)
        )
        .is_err()
    );
    // A created file, also when the agent edited it again before it was reviewed.
    assert_eq!(
        text_before_edits("new\n", &[edit(None, "new\n")], Some(false)).unwrap(),
        None
    );
    assert_eq!(
        text_before_edits(
            "NEW\n",
            &[edit(None, "new\n"), edit(Some("new"), "NEW")],
            Some(false)
        )
        .unwrap(),
        None
    );
    // An emptied file.
    assert_eq!(
        text_before_edits("", &[edit(Some("gone\n"), "")], Some(true)).unwrap(),
        Some("gone\n".into())
    );

    // Edits that can't be placed.
    assert!(text_before_edits("B B\n", &[edit(Some("b"), "B")], Some(true)).is_err());
    // Overlapping occurrences are ambiguous too.
    assert!(text_before_edits("}\n}\n}\n", &[edit(Some("}\nx"), "}\n}")], Some(true)).is_err());
    assert!(text_before_edits("a\n", &[edit(Some("b"), "B")], Some(true)).is_err());
    assert!(text_before_edits("a\nc\n", &[edit(Some("b\n"), "")], Some(true)).is_err());
    // No old text only means a creation when the file didn't exist before, and an
    // agent that sends no old text may have overwritten an existing file.
    assert!(text_before_edits("other\n", &[edit(None, "new\n")], Some(false)).is_err());
    assert!(text_before_edits("other\n", &[edit(None, "other\n")], Some(true)).is_err());
    assert!(text_before_edits("other\n", &[edit(None, "other\n")], None).is_err());
}
