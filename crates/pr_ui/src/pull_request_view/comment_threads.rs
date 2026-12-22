use super::*;

/// Per-file buffer captured while building the diff multibuffer, used to anchor
/// review comments to their lines.
pub(super) struct DiffFileMap {
    /// Repo-relative path of the file, as it appears in the diff.
    pub(super) path: String,
    pub(super) buffer: Entity<Buffer>,
    /// The diff shown for the file, whose base text holds the deleted lines a
    /// comment on the old side anchors to. `None` for an unchanged file.
    pub(super) diff: Option<Entity<BufferDiff>>,
    /// New-file line (1-indexed) -> buffer row (0-indexed). Only populated for
    /// patch-reconstructed files; full-content files map line N to row N-1.
    pub(super) line_to_row: HashMap<u32, u32>,
    /// Old-file line (1-indexed) -> row in the diff's base text (0-indexed).
    /// Only populated for patch-reconstructed files; full-content files hold the
    /// whole base, so line N is row N-1 there too. Used to anchor comments on
    /// deleted lines, which have no row in `buffer`.
    pub(super) old_line_to_row: HashMap<u32, u32>,
    /// True when `buffer` holds the file's full content (so any line anchors),
    /// false when it is reconstructed from the patch (only hunk lines exist).
    pub(super) full_content: bool,
}

/// One comment within a resolved review thread, tagged with its nesting depth
/// (0 = top-level) so replies can be indented in the diff view.
#[derive(Clone)]
pub(super) struct ThreadComment {
    pub(super) author: SharedString,
    pub(super) location: SharedString,
    pub(super) created_at: SharedString,
    pub(super) body: SharedString,
    pub(super) depth: usize,
}

/// A review thread resolved to a single multibuffer anchor (its root comment's
/// line). Rendered as one editor block so a thread's replies stack and indent
/// together instead of each comment competing for the same row.
#[derive(Clone)]
pub(super) struct CommentThread {
    pub(super) anchor: Anchor,
    /// Id of the thread's root comment; the target passed to `post_review_comment`
    /// when replying.
    pub(super) root_id: u64,
    /// Whether the host marks this thread resolved. Resolved threads render
    /// collapsed by default.
    pub(super) resolved: bool,
    pub(super) comments: Vec<ThreadComment>,
}

/// Walks parent links to the id of the comment at the root of `comment`'s
/// thread. Bounded so a malformed parent cycle can't loop forever.
fn thread_root_id(
    by_id: &HashMap<u64, &PullRequestReviewComment>,
    comment: &PullRequestReviewComment,
) -> u64 {
    let mut current = comment;
    for _ in 0..64 {
        match current
            .parent_id
            .and_then(|parent_id| by_id.get(&parent_id))
        {
            Some(parent) => current = parent,
            None => break,
        }
    }
    current.id
}

/// Nesting depth of `comment` within its thread (0 for the root). Bounded like
/// [`thread_root_id`].
fn thread_depth(
    by_id: &HashMap<u64, &PullRequestReviewComment>,
    comment: &PullRequestReviewComment,
) -> usize {
    let mut current = comment;
    let mut depth = 0;
    for _ in 0..64 {
        match current
            .parent_id
            .and_then(|parent_id| by_id.get(&parent_id))
        {
            Some(parent) => {
                current = parent;
                depth += 1;
            }
            None => break,
        }
    }
    depth
}

/// Groups review comments into threads and resolves each thread to a multibuffer
/// anchor at its root comment's line. A comment whose path matches no diff file
/// (e.g. a PR-level comment) anchors to the top of the first file so it still
/// surfaces in the diff view.
pub(super) fn resolve_comment_threads(
    comments: &[PullRequestReviewComment],
    file_maps: &[DiffFileMap],
    multibuffer: Option<&Entity<MultiBuffer>>,
    cx: &App,
) -> Vec<CommentThread> {
    let Some(multibuffer) = multibuffer else {
        return Vec::new();
    };
    let snapshot = multibuffer.read(cx).snapshot(cx);

    let by_id: HashMap<u64, &PullRequestReviewComment> = comments
        .iter()
        .map(|comment| (comment.id, comment))
        .collect();

    // Group comments by thread root, preserving first-seen order so threads
    // appear in the order the host returned them.
    let mut order: Vec<u64> = Vec::new();
    let mut groups: HashMap<u64, Vec<ThreadComment>> = HashMap::default();
    for comment in comments {
        let root_id = thread_root_id(&by_id, comment);
        let depth = thread_depth(&by_id, comment);
        if !groups.contains_key(&root_id) {
            order.push(root_id);
        }
        let location = match comment.line {
            Some(line) => SharedString::from(format!("line {line}")),
            None => SharedString::from("file"),
        };
        groups.entry(root_id).or_default().push(ThreadComment {
            author: comment.author_login.clone(),
            location,
            created_at: comment.created_at.clone(),
            body: comment.body.clone(),
            depth,
        });
    }

    let mut threads = Vec::new();
    for root_id in order {
        let Some(mut thread_comments) = groups.remove(&root_id) else {
            continue;
        };
        // Root first, then replies; a stable sort keeps siblings in host order.
        thread_comments.sort_by_key(|comment| comment.depth);
        let Some(&root) = by_id.get(&root_id) else {
            continue;
        };

        // Match the thread to its file by path, then anchor on a real row only
        // when the comment's line is actually present in the reconstructed diff.
        // The unified patch carries only changed hunks, so an outdated comment,
        // an old-side line, or a line outside any hunk has no row to land on.
        // Rather than clamp it to the nearest hunk line (which makes the card
        // claim a line it isn't on), place it at the top of its file and relabel
        // it honestly below.
        let matched_file = file_maps
            .iter()
            .find(|file| paths_match(&file.path, root.path.as_ref()));
        // A comment on a removed line anchors into the diff's base text, where
        // that line lives; it has no row in the head buffer.
        if root.side == Some(DiffCommentSide::Left)
            && let Some(file) = matched_file
            && let Some(line) = root.line
            && let Some(anchor) = deleted_line_anchor(file, line, &snapshot, cx)
        {
            if let Some(root_card) = thread_comments.first_mut() {
                root_card.location = format!("line {line} (removed)").into();
            }
            threads.push(CommentThread {
                anchor,
                root_id,
                resolved: root.is_resolved,
                comments: thread_comments,
            });
            continue;
        }
        let exact_row = matched_file.and_then(|file| {
            // An old-side line number means nothing on the new side.
            if root.side == Some(DiffCommentSide::Left) {
                return None;
            }
            let line = root.line?;
            if file.full_content {
                // Full-content files hold every line, so line N is row N-1.
                Some(line.saturating_sub(1))
            } else {
                file.line_to_row.get(&line).copied()
            }
        });
        let Some(file) = matched_file.or_else(|| file_maps.first()) else {
            continue;
        };
        if exact_row.is_none()
            && let Some(root_card) = thread_comments.first_mut()
        {
            root_card.location = off_diff_location(root, matched_file.is_some());
        }
        let row = exact_row.unwrap_or(0);

        let buffer_snapshot = file.buffer.read(cx).snapshot();
        let text_anchor = line_end_anchor(&buffer_snapshot, row);
        let Some(anchor) = snapshot.anchor_in_buffer(text_anchor) else {
            continue;
        };
        threads.push(CommentThread {
            anchor,
            root_id,
            resolved: root.is_resolved,
            comments: thread_comments,
        });
    }
    threads
}

/// An anchor at the end of `row`, for a block placed below that line. The start
/// of a line is also where a removed hunk directly above it is shown, so a block
/// anchored there renders under the removed lines instead of under this one.
pub(super) fn line_end_anchor(buffer: &language::BufferSnapshot, row: u32) -> language::Anchor {
    let max = buffer.max_point();
    let row = row.min(max.row);
    buffer.anchor_after(Point::new(row, buffer.line_len(row)))
}

/// The multibuffer anchor of old-file line `line` of `file`, which shows only
/// as part of a deleted hunk: the head-buffer position the hunk sits at,
/// pointed into the base text at that line.
fn deleted_line_anchor(
    file: &DiffFileMap,
    line: u32,
    snapshot: &multi_buffer::MultiBufferSnapshot,
    cx: &App,
) -> Option<Anchor> {
    let diff = file.diff.as_ref()?.read(cx);
    let base_row = if file.full_content {
        line.checked_sub(1)?
    } else {
        *file.old_line_to_row.get(&line)?
    };
    let base_text = diff.base_text(cx);
    if base_row > base_text.max_point().row {
        return None;
    }
    let base_offset = base_text.point_to_offset(Point::new(base_row, 0));
    let buffer = file.buffer.read(cx).snapshot();
    let hunk = diff
        .snapshot(cx)
        .hunks(&buffer)
        .find(|hunk| hunk.diff_base_byte_range.contains(&base_offset))?;
    let anchor = snapshot.anchor_in_buffer(hunk.buffer_range.start)?;
    Some(anchor.with_diff_base_anchor(base_text.anchor_before(Point::new(base_row, 0))))
}

/// The file as it was before the PR: `head` with `hunks` undone. `None` when
/// the hunks don't line up with `head` (the patch and the head disagree), so
/// the caller can fall back to fetching it. A file the patch adds has no base,
/// which is `Some(None)`.
pub(super) fn base_from_patch(head: &str, hunks: &[ParsedDiffHunk]) -> Option<Option<String>> {
    if hunks.is_empty() {
        return None;
    }
    if hunks.iter().all(|hunk| hunk.old_start == 0)
        && hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .all(|line| matches!(line, ParsedDiffLine::Addition(_)))
    {
        return Some(None);
    }
    let head_lines: Vec<&str> = head.lines().collect();
    let same = |a: &str, b: &str| a.trim_end_matches('\r') == b.trim_end_matches('\r');
    let mut base: Vec<&str> = Vec::with_capacity(head_lines.len());
    let mut next = 0usize;
    for hunk in hunks {
        // A hunk that adds to an empty file starts at 0; every other starts at
        // its 1-based first line.
        let start = (hunk.new_start as usize).saturating_sub(1);
        if start < next || start > head_lines.len() {
            return None;
        }
        base.extend_from_slice(&head_lines[next..start]);
        next = start;
        for line in &hunk.lines {
            match line {
                ParsedDiffLine::Context(text) => {
                    if !same(head_lines.get(next)?, text) {
                        return None;
                    }
                    base.push(head_lines[next]);
                    next += 1;
                }
                ParsedDiffLine::Addition(text) => {
                    if !same(head_lines.get(next)?, text) {
                        return None;
                    }
                    next += 1;
                }
                ParsedDiffLine::Deletion(text) => base.push(text),
            }
        }
    }
    base.extend_from_slice(&head_lines[next..]);
    let mut text = base.join("\n");
    if head.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    Some(Some(text))
}

/// The buffer row to scroll to for new-file `line` of a diffed file. A
/// patch-reconstructed file only holds its hunks, so a line outside them goes
/// to the nearest line that is shown; scrolling near it beats the top of the
/// file. No line, or no shown lines, means the top.
pub(super) fn reveal_row(
    full_content: bool,
    line_to_row: &HashMap<u32, u32>,
    line: Option<u32>,
) -> u32 {
    let Some(line) = line else {
        return 0;
    };
    if full_content {
        return line.saturating_sub(1);
    }
    line_to_row
        .iter()
        .min_by_key(|(shown, row)| (shown.abs_diff(line), **row))
        .map_or(0, |(_, row)| *row)
}

/// The index of the diffed file `path` names. An exact match wins, so asking
/// for `src/lib.rs` never lands on a root `lib.rs` listed earlier; only
/// without one does the looser `paths_match` apply.
pub(super) fn find_reveal_file<'a>(
    mut paths: impl Iterator<Item = &'a str> + Clone,
    path: &str,
) -> Option<usize> {
    paths
        .clone()
        .position(|candidate| candidate == path)
        .or_else(|| paths.position(|candidate| paths_match(candidate, path)))
}

pub(super) fn paths_match(diff_path: &str, comment_path: &str) -> bool {
    if diff_path.is_empty() || comment_path.is_empty() {
        return false;
    }
    // Require a path-segment boundary for suffix matches, so `b.ts` cannot match
    // `lib.ts` and an empty path cannot accidentally match the first file (every
    // string `ends_with("")`).
    diff_path == comment_path
        || diff_path.ends_with(&format!("/{comment_path}"))
        || comment_path.ends_with(&format!("/{diff_path}"))
}

/// Label for a comment that could not be anchored to an exact line in the
/// reconstructed diff (an outdated comment, an old-side line, or a file/region
/// the unified patch does not include). Surfaces the real source location so the
/// card never masquerades as sitting on a line it isn't, and names the file when
/// the comment belongs to one not shown here.
fn off_diff_location(comment: &PullRequestReviewComment, file_matched: bool) -> SharedString {
    let path = comment.path.as_ref();
    match comment.line {
        Some(line) if file_matched || path.is_empty() => {
            format!("line {line} (not in diff)").into()
        }
        Some(line) => format!("{path}:{line} (not in diff)").into(),
        None if path.is_empty() => "general comment".into(),
        None => format!("{path} (file comment)").into(),
    }
}
