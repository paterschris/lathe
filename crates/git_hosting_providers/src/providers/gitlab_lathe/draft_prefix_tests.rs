use super::strip_draft_prefix;

#[test]
fn strips_every_prefix_gitlab_recognises() {
    assert_eq!(strip_draft_prefix("Draft: Add metrics"), "Add metrics");
    assert_eq!(strip_draft_prefix("draft: Add metrics"), "Add metrics");
    assert_eq!(strip_draft_prefix("WIP: Add metrics"), "Add metrics");
    assert_eq!(strip_draft_prefix("wip: Add metrics"), "Add metrics");
}

#[test]
fn leaves_an_ordinary_title_alone() {
    assert_eq!(strip_draft_prefix("Add metrics"), "Add metrics");
    // A title merely mentioning drafts is not itself a draft marker.
    assert_eq!(
        strip_draft_prefix("Rework the draft: handling"),
        "Rework the draft: handling"
    );
}

#[test]
fn stripping_is_idempotent_so_prefixes_cannot_stack() {
    let once = strip_draft_prefix("Draft: Add metrics");
    assert_eq!(strip_draft_prefix(once), once);
}
