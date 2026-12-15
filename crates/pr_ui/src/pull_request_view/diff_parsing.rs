use super::*;

/// One line within a hunk. The text *includes* the original line content
/// without the leading `+`/`-`/` ` marker — that marker is captured by the
/// variant tag and the renderer reapplies it for display.
#[derive(Debug, Clone)]
pub(super) enum ParsedDiffLine {
    Context(String),
    Addition(String),
    Deletion(String),
}

#[derive(Debug, Clone)]
pub(super) struct ParsedDiffHunk {
    /// 1-indexed start line of this hunk in the new (post-image) file, parsed
    /// from the `@@ -a,b +c,d @@` header. Used to map review-comment line
    /// numbers onto rows in the reconstructed buffer.
    pub(super) new_start: u32,
    /// 1-indexed start line of this hunk in the old (pre-image) file, from the
    /// same header. Needed to anchor comments on deleted lines, which exist only
    /// on the old side.
    pub(super) old_start: u32,
    pub(super) lines: Vec<ParsedDiffLine>,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedDiffFile {
    /// Repo-relative path. For renames the *new* path is used; for deletions,
    /// which have no new path, the old one.
    pub(super) path: String,
    /// Repo-relative pre-image path, or `None` when the file is new in this diff.
    pub(super) old_path: Option<String>,
    /// The file is removed by this diff.
    pub(super) deleted: bool,
    /// Git reported the file as binary, so there is no text to show.
    pub(super) binary: bool,
    /// The host listed this file as changed but withheld its patch, so its
    /// changes have to be loaded from full content.
    pub(super) patch_omitted: bool,
    pub(super) hunks: Vec<ParsedDiffHunk>,
}

impl ParsedDiffFile {
    /// The pre-image path when it differs from the current one.
    pub(super) fn renamed_from(&self) -> Option<&str> {
        self.old_path
            .as_deref()
            .filter(|old_path| *old_path != self.path)
    }
}

/// Walk a unified diff string and split it into files and hunks. Handles the
/// shape produced by `git diff` and the GitHub `.diff` endpoint. Binary files,
/// pure renames, and mode changes show up as files with no hunks.
pub(super) fn parse_unified_diff(text: &str) -> Vec<ParsedDiffFile> {
    let mut files: Vec<ParsedDiffFile> = Vec::new();
    let mut current_file: Option<ParsedDiffFile> = None;
    let mut current_hunk: Option<ParsedDiffHunk> = None;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(mut file) = current_file.take() {
                // Flush the hunk still being accumulated, or the last hunk of
                // every file but the final one is dropped.
                if let Some(hunk) = current_hunk.take() {
                    file.hunks.push(hunk);
                }
                files.push(file);
            }
            current_hunk = None;
            // Binary files, renames, and mode changes have no `---`/`+++` lines,
            // so their paths come from this header; the `---`/`+++` lines, when
            // present, are more reliable and override it.
            let (old_path, path) = parse_git_header_paths(rest).unwrap_or_default();
            current_file = Some(ParsedDiffFile {
                path,
                old_path: Some(old_path).filter(|old_path| !old_path.is_empty()),
                deleted: false,
                binary: false,
                patch_omitted: false,
                hunks: Vec::new(),
            });
        } else if line.starts_with("@@") {
            if let (Some(file), Some(hunk)) = (current_file.as_mut(), current_hunk.take()) {
                file.hunks.push(hunk);
            }
            current_hunk = Some(ParsedDiffHunk {
                new_start: parse_hunk_new_start(line).unwrap_or(1),
                old_start: parse_hunk_old_start(line).unwrap_or(1),
                lines: Vec::new(),
            });
        } else if let Some(hunk) = current_hunk.as_mut() {
            if let Some(rest) = line.strip_prefix('+') {
                hunk.lines.push(ParsedDiffLine::Addition(rest.to_string()));
            } else if let Some(rest) = line.strip_prefix('-') {
                hunk.lines.push(ParsedDiffLine::Deletion(rest.to_string()));
            } else if let Some(rest) = line.strip_prefix(' ') {
                hunk.lines.push(ParsedDiffLine::Context(rest.to_string()));
            }
            // Lines starting with `\` (e.g. "\ No newline at end of file") are
            // dropped to keep the rendered diff clean.
        } else if let Some(file) = current_file.as_mut() {
            // Only header lines reach here: everything after a file's first `@@`
            // belongs to a hunk, so source lines that happen to start with `+++ `
            // or `--- ` are never mistaken for headers.
            apply_file_header_line(file, line);
        }
    }

    // Both takes have to happen before the match, so keep them separate: a
    // tuple pattern would consume `current_file` even when there is no trailing
    // hunk, dropping a final file that has none (a binary or rename-only entry).
    if let Some(mut file) = current_file.take() {
        if let Some(hunk) = current_hunk.take() {
            file.hunks.push(hunk);
        }
        files.push(file);
    }

    files
}

fn apply_file_header_line(file: &mut ParsedDiffFile, line: &str) {
    if line == PATCH_OMITTED_MARKER {
        file.patch_omitted = true;
    } else if line.starts_with("new file mode") || line == "--- /dev/null" {
        file.old_path = None;
    } else if line.starts_with("deleted file mode") || line == "+++ /dev/null" {
        file.deleted = true;
        if let Some(old_path) = file.old_path.clone()
            && file.path.is_empty()
        {
            file.path = old_path;
        }
    } else if let Some(path) = line
        .strip_prefix("--- a/")
        .or_else(|| line.strip_prefix("rename from "))
    {
        file.old_path = Some(path.to_string());
    } else if let Some(path) = line
        .strip_prefix("+++ b/")
        .or_else(|| line.strip_prefix("rename to "))
    {
        file.path = path.to_string();
    } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
        file.binary = true;
    }
}

/// Splits the `a/<old> b/<new>` part of a `diff --git` line. A path may itself
/// contain ` b/`; when the file isn't renamed both halves are equal, which pins
/// down the split, and otherwise the first ` b/` is taken.
fn parse_git_header_paths(rest: &str) -> Option<(String, String)> {
    let rest = rest.strip_prefix("a/")?;
    let separator = " b/";
    if rest.len() >= separator.len() && (rest.len() - separator.len()).is_multiple_of(2) {
        let half = (rest.len() - separator.len()) / 2;
        if rest.is_char_boundary(half)
            && rest.get(half..half + separator.len()) == Some(separator)
            && rest.get(..half) == rest.get(half + separator.len()..)
        {
            let path = rest.get(..half)?.to_string();
            return Some((path.clone(), path));
        }
    }
    let split = rest.find(separator)?;
    Some((
        rest.get(..split)?.to_string(),
        rest.get(split + separator.len()..)?.to_string(),
    ))
}

/// Extracts the new-file start line from a `@@ -a,b +c,d @@` hunk header.
pub(super) fn parse_hunk_new_start(header: &str) -> Option<u32> {
    let after_plus = header.split('+').nth(1)?;
    let number = after_plus.split(|ch: char| ch == ',' || ch == ' ').next()?;
    number.parse::<u32>().ok()
}

/// Extracts the old-file start line from a `@@ -a,b +c,d @@` hunk header.
pub(super) fn parse_hunk_old_start(header: &str) -> Option<u32> {
    let after_minus = header.split('-').nth(1)?;
    let number = after_minus
        .split(|ch: char| ch == ',' || ch == ' ')
        .next()?;
    number.parse::<u32>().ok()
}

pub(super) const FILE_NAMESPACE_SORT_PREFIX: u64 = 0;

/// Rebuilds approximate base/head text for a file from its parsed hunks. A
/// unified patch only carries the changed regions plus a few context lines, so
/// the resulting buffers contain those regions (like a unified diff view on the
/// web) rather than the whole file. `None` base text means the file is new.
pub(super) fn reconstruct_file_texts(file: &ParsedDiffFile) -> ReconstructedFile {
    let mut old_text = String::new();
    let mut new_text = String::new();
    let mut line_to_row: HashMap<u32, u32> = HashMap::default();
    let mut old_line_to_row: HashMap<u32, u32> = HashMap::default();
    let mut row: u32 = 0;
    let mut old_row: u32 = 0;
    for hunk in &file.hunks {
        let mut new_line = hunk.new_start;
        let mut old_line = hunk.old_start;
        for line in &hunk.lines {
            match line {
                ParsedDiffLine::Context(text) => {
                    old_text.push_str(text);
                    old_text.push('\n');
                    new_text.push_str(text);
                    new_text.push('\n');
                    line_to_row.insert(new_line, row);
                    old_line_to_row.insert(old_line, old_row);
                    new_line += 1;
                    old_line += 1;
                    row += 1;
                    old_row += 1;
                }
                ParsedDiffLine::Deletion(text) => {
                    old_text.push_str(text);
                    old_text.push('\n');
                    old_line_to_row.insert(old_line, old_row);
                    old_line += 1;
                    old_row += 1;
                }
                ParsedDiffLine::Addition(text) => {
                    new_text.push_str(text);
                    new_text.push('\n');
                    line_to_row.insert(new_line, row);
                    new_line += 1;
                    row += 1;
                }
            }
        }
    }
    let base_text = if old_text.is_empty() {
        None
    } else {
        Some(old_text)
    };
    ReconstructedFile {
        base_text,
        head_text: new_text,
        line_to_row,
        old_line_to_row,
    }
}

/// The buffers and line maps rebuilt from one file's unified patch.
pub(super) struct ReconstructedFile {
    /// Pre-image text, or `None` when the file is new in this pull request.
    pub(super) base_text: Option<String>,
    pub(super) head_text: String,
    /// New-file line (1-indexed) -> row in `head_text` (0-indexed).
    pub(super) line_to_row: HashMap<u32, u32>,
    /// Old-file line (1-indexed) -> row in `base_text` (0-indexed). Lets a
    /// comment on a deleted line resolve back to its old-side line number.
    pub(super) old_line_to_row: HashMap<u32, u32>,
}

/// Everything needed to fetch full file content while building the diff, so that
/// review comments on unchanged lines can be anchored to their exact line.
pub(super) struct DiffBuildContext {
    pub(super) provider: Arc<dyn GitHostingProvider + Send + Sync>,
    pub(super) remote: ParsedGitRemote,
    pub(super) head_sha: Option<String>,
    pub(super) base_sha: Option<String>,
    /// Revision to read patch-omitted files' pre-image from: the merge base,
    /// or `base_sha` when the host can't report one. Filled in only when some
    /// file needs it.
    pub(super) unpatched_base: Option<String>,
    pub(super) auth: Option<GitHostAuth>,
    pub(super) http_client: Arc<dyn HttpClient>,
}
