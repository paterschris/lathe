//! Host pull request data as phone messages: summaries, details and diffs cut to fit a frame.

use super::*;

fn state(state: git::PullRequestState) -> PullRequestState {
    match state {
        git::PullRequestState::Open => PullRequestState::Open,
        git::PullRequestState::Closed => PullRequestState::Closed,
        git::PullRequestState::Merged => PullRequestState::Merged,
    }
}

pub(super) fn verdict(verdict: git::PullRequestReviewVerdict) -> ReviewVerdict {
    match verdict {
        git::PullRequestReviewVerdict::Approve => ReviewVerdict::Approve,
        git::PullRequestReviewVerdict::RequestChanges => ReviewVerdict::RequestChanges,
        git::PullRequestReviewVerdict::Comment => ReviewVerdict::Comment,
    }
}

pub(super) fn host_verdict(verdict: ReviewVerdict) -> git::PullRequestReviewVerdict {
    match verdict {
        ReviewVerdict::Approve => git::PullRequestReviewVerdict::Approve,
        ReviewVerdict::RequestChanges => git::PullRequestReviewVerdict::RequestChanges,
        ReviewVerdict::Comment => git::PullRequestReviewVerdict::Comment,
    }
}

pub(super) fn summary(pull: &git::PullRequestSummary) -> PullRequestSummary {
    PullRequestSummary {
        number: pull.number,
        title: pull.title.to_string(),
        author: pull.author_login.to_string(),
        state: state(pull.state),
        source_branch: pull.source_branch.to_string(),
        target_branch: pull.target_branch.to_string(),
        url: pull.url.to_string(),
        updated_at: pull.updated_at.to_string(),
        is_draft: pull.is_draft,
        reviewers: None,
    }
}

pub(super) fn detail_message(
    workspace_id: String,
    repo_id: String,
    detail: git::PullRequestDetail,
    comments: Vec<git::PullRequestReviewComment>,
) -> DesktopMessage {
    let body = detail.body.to_string();
    let mut detail = PullRequestDetail {
        summary: PullRequestSummary {
            number: detail.number,
            title: detail.title.to_string(),
            author: detail.author_login.to_string(),
            state: state(detail.state),
            source_branch: detail.source_branch.to_string(),
            target_branch: detail.target_branch.to_string(),
            url: detail.url.to_string(),
            updated_at: detail.updated_at.to_string(),
            is_draft: detail.is_draft,
            reviewers: None,
        },
        body: String::new(),
        created_at: detail.created_at.to_string(),
        head_sha: detail.head_sha.to_string(),
        is_mergeable: detail.is_mergeable,
        additions: detail.additions,
        deletions: detail.deletions,
        changed_files: detail.changed_files,
        commits: detail.commits,
        behind_by: detail.behind_by,
        viewer_review: detail.viewer_review.map(verdict),
        viewer_is_author: detail.viewer_is_author,
        reviewers: detail.reviewers.iter().map(reviewer).collect(),
        checks: detail.checks.map(|checks| PullRequestChecks {
            succeeded: checks.succeeded,
            failed: checks.failed,
            pending: checks.pending,
            neutral: checks.neutral,
        }),
    };
    // The cap counts characters, but escaping can make each one several bytes
    // of JSON, so the description also gives way to keep the detail in a frame
    // with room left for comments.
    let mut keep = MAX_BODY_CHARS;
    loop {
        detail.body = description(&body, keep);
        if json_size(&detail) <= frame_budget() / 2 || keep == 0 {
            break;
        }
        keep /= 2;
    }
    let comments = comments
        .into_iter()
        .map(|comment| ReviewComment {
            comment_id: comment.id.to_string(),
            author: comment.author_login.to_string(),
            body: comment.body.to_string(),
            path: comment.path.to_string(),
            line: comment.line,
            side: comment.side.map(|side| match side {
                git::DiffCommentSide::Right => DiffSide::New,
                git::DiffCommentSide::Left => DiffSide::Old,
            }),
            parent_id: comment.parent_id.map(|id| id.to_string()),
            is_resolved: comment.is_resolved,
            created_at: comment.created_at.to_string(),
            url: comment.url.to_string(),
        })
        .collect::<Vec<_>>();
    let (comments, comments_truncated) =
        fit_comments(comments, frame_budget().saturating_sub(json_size(&detail)));
    DesktopMessage::PullRequest {
        workspace_id,
        repo_id,
        detail,
        comments,
        comments_truncated,
    }
}

/// The first `keep` characters of a description, noting when the rest was cut.
fn description(body: &str, keep: usize) -> String {
    if body.chars().count() <= keep {
        return body.to_string();
    }
    body.chars().take(keep).collect::<String>()
        + "\n\n_The rest of the description is on the host._"
}

/// Keeps the newest comments that fit in `budget`, in their original order.
pub(super) fn fit_comments(
    comments: Vec<ReviewComment>,
    budget: usize,
) -> (Vec<ReviewComment>, bool) {
    let mut used = 0;
    let mut keep = comments.len();
    for (index, comment) in comments.iter().enumerate().rev() {
        let size = json_size(comment) + 1;
        if used + size > budget {
            break;
        }
        used += size;
        keep = index;
    }
    let truncated = keep > 0;
    (comments.into_iter().skip(keep).collect(), truncated)
}

/// Splits a unified diff into files, keeping each file's hunks from its first
/// `@@` line. Handles `git diff` output and plain `---`/`+++` headers.
pub(super) fn split_diff(diff: &str) -> Vec<PullRequestFile> {
    let lines: Vec<&str> = diff.lines().collect();
    let git_format = lines.iter().any(|line| line.starts_with("diff --git "));
    let mut files = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let starts_file = |i: usize| {
            if git_format {
                lines[i].starts_with("diff --git ")
            } else {
                lines[i].starts_with("--- ")
                    && lines
                        .get(i + 1)
                        .is_some_and(|next| next.starts_with("+++ "))
            }
        };
        if !starts_file(index) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < lines.len() && !starts_file(index) {
            index += 1;
        }
        let block = &lines[start..index];
        let header_end = block
            .iter()
            .position(|line| line.starts_with("@@"))
            .unwrap_or(block.len());
        let path = file_path(&block[..header_end]);
        files.push(PullRequestFile {
            path,
            unified_diff: block[header_end..].join("\n"),
            truncated: false,
        });
    }
    files
}

/// The file's path after the change, or before it for a deleted file.
fn file_path(header: &[&str]) -> String {
    let path = |line: &str, prefix: &str| -> Option<String> {
        let path = line.strip_prefix(prefix)?;
        // Git ends a path that contains a space with a tab, so the tab can't be
        // part of the name.
        let path = path.strip_suffix('\t').unwrap_or(path);
        if path == "/dev/null" {
            return None;
        }
        let path = unquote(path);
        Some(
            path.strip_prefix("a/")
                .or_else(|| path.strip_prefix("b/"))
                .unwrap_or(&path)
                .to_string(),
        )
    };
    let find = |prefix: &str| header.iter().find_map(|line| path(line, prefix));
    // A rename or copy without content changes has no `---`/`+++` lines.
    if let Some(path) = find("+++ ")
        .or_else(|| find("rename to "))
        .or_else(|| find("copy to "))
        .or_else(|| find("--- "))
    {
        return path;
    }
    // A binary file has only `diff --git a/x b/y`.
    header
        .first()
        .and_then(|line| line.strip_prefix("diff --git "))
        .map(git_line_new_path)
        .unwrap_or_default()
}

/// The new path from the rest of a `diff --git` line. Unquoted paths can
/// contain ` b/`, so when both sides name the same file (every case without a
/// rename, which has its own line) the line is split in half.
pub(super) fn git_line_new_path(rest: &str) -> String {
    if rest.starts_with('"') {
        if let Some(index) = rest.rfind(" \"b/") {
            return unquote(&rest[index + 1..])
                .trim_start_matches("b/")
                .to_string();
        }
    }
    if let Some(both) = rest.strip_prefix("a/")
        && both.len() >= 3
        && (both.len() - 3).is_multiple_of(2)
    {
        let half = (both.len() - 3) / 2;
        if both.is_char_boundary(half)
            && both[half..].starts_with(" b/")
            && both[..half] == both[half + 3..]
        {
            return both[..half].to_string();
        }
    }
    rest.rsplit_once(" b/")
        .map(|(_, new)| unquote(new))
        .unwrap_or_default()
}

/// Reverses git's C-style quoting of paths with special characters:
/// `"caf\303\251.txt"` is `café.txt`. Unquoted paths come back unchanged.
pub(super) fn unquote(path: &str) -> String {
    let Some(inner) = path
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
    else {
        return path.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(char) = chars.next() {
        if char != '\\' {
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(char.encode_utf8(&mut buffer).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => bytes.push(b'\n'),
            Some('t') => bytes.push(b'\t'),
            Some('r') => bytes.push(b'\r'),
            Some('a') => bytes.push(0x07),
            Some('b') => bytes.push(0x08),
            Some('f') => bytes.push(0x0c),
            Some('v') => bytes.push(0x0b),
            Some(digit @ '0'..='7') => {
                let mut value = digit.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match chars.peek().and_then(|next| next.to_digit(8)) {
                        Some(next) => {
                            value = value * 8 + next;
                            chars.next();
                        }
                        None => break,
                    }
                }
                bytes.push(value as u8);
            }
            Some(other) => {
                let mut buffer = [0u8; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buffer).as_bytes());
            }
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Packs files into parts that each fit in `budget`, cutting a file that is
/// too large on its own. Always at least one part, so an empty diff still
/// answers. Each part comes with whether it is the last.
pub(super) fn diff_parts(
    files: Vec<PullRequestFile>,
    budget: usize,
) -> Vec<(Vec<PullRequestFile>, bool)> {
    let mut parts: Vec<Vec<PullRequestFile>> = vec![Vec::new()];
    let mut used = 0;
    for mut file in files {
        let mut size = json_size(&file) + 1;
        if size > budget {
            cut_to_fit(&mut file, budget);
            size = json_size(&file) + 1;
        }
        if used + size > budget && parts.last().is_some_and(|part| !part.is_empty()) {
            parts.push(Vec::new());
            used = 0;
        }
        used += size;
        if let Some(part) = parts.last_mut() {
            part.push(file);
        }
    }
    let count = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(index, files)| (files, index + 1 == count))
        .collect()
}

/// Drops whole lines from the end of a file's diff until it fits.
fn cut_to_fit(file: &mut PullRequestFile, budget: usize) {
    file.truncated = true;
    let mut lines: Vec<&str> = file.unified_diff.lines().collect();
    // JSON escaping can grow a line, so measure rather than count bytes.
    let fixed = json_size(&PullRequestFile {
        path: file.path.clone(),
        unified_diff: String::new(),
        truncated: true,
    }) + 1;
    let mut used = fixed;
    let mut keep = 0;
    for line in &lines {
        let size = serde_json::to_string(line).map_or(line.len(), |json| json.len());
        if used + size > budget {
            break;
        }
        used += size;
        keep += 1;
    }
    lines.truncate(keep);
    file.unified_diff = lines.join("\n");
}
