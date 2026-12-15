//! Reading, finding and searching files.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use extension_host::wasm_host::lathe::{
    LatheFileContent, LatheFileLocation, LatheSearchMatch, LatheSearchOptions, LatheSearchResults,
};
use extension_host::wasm_host::lathe_workspace::{
    MAX_FILE_BYTES, MAX_LINE_TEXT_CHARS, WorkspaceGlobs, text_version,
};
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Task};
use language::{Buffer, LineEnding, ToOffset as _, ToPointUtf16 as _};
use project::search::{SearchQuery, SearchResult};
use project::{Project, ProjectPath, Worktree};
use settings::Settings as _;
use util::paths::PathMatcher;
use util::rel_path::RelPath;

use super::{
    paths::{
        Ambiguous, RealFileError, check_on_disk, check_real_file, is_eligible_file, is_private,
        location_in, resolve, window_project,
    },
    watch::canonical_root,
};

pub fn read_file(
    path: String,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<LatheFileContent>> {
    let prepared = cx.update(|cx| {
        let file = resolve(&path, Ambiguous::First, window, cx)?;
        let project = file.project.read(cx);
        let open = project
            .get_open_buffer(&file.project_path, cx)
            .map(|buffer| {
                let buffer = buffer.read(cx);
                (buffer.text(), buffer.is_dirty())
            });
        anyhow::Ok((file.project.read(cx).fs().clone(), file, open))
    });
    cx.spawn(async move |cx| {
        let (fs, file, open) = prepared?;
        let real = check_on_disk(&fs, &file, cx).await;
        let (text, dirty) = match (open, real) {
            (_, Err(RealFileError::Refused(error))) => return Err(error),
            // An open buffer may hold a file that's gone from disk; its text
            // is still what the user sees.
            (Some(open), _) => open,
            (None, Err(error)) => return Err(error.into()),
            (None, Ok(real)) => {
                if real.size > MAX_FILE_BYTES as u64 {
                    bail!(
                        "{} is larger than {} MB",
                        file.location.abs_path,
                        MAX_FILE_BYTES / (1024 * 1024)
                    );
                }
                let bytes = fs.load_bytes(&real.path).await?;
                let mut text = String::from_utf8(bytes)
                    .map_err(|_| anyhow!("{} is not UTF-8 text", file.location.abs_path))?;
                // Buffers drop a leading byte order mark, so offsets and
                // versions only line up with edits without it.
                if text.starts_with('\u{feff}') {
                    text.drain(..'\u{feff}'.len_utf8());
                }
                LineEnding::normalize(&mut text);
                (text, false)
            }
        };
        if text.len() > MAX_FILE_BYTES {
            bail!(
                "{} is larger than {} MB",
                file.location.abs_path,
                MAX_FILE_BYTES / (1024 * 1024)
            );
        }
        Ok(LatheFileContent {
            location: file.location,
            version: text_version(&text),
            text,
            dirty,
        })
    })
}

pub fn find_files(
    glob: String,
    limit: usize,
    window: Option<AnyWindowHandle>,
    cx: &App,
) -> Result<Vec<LatheFileLocation>> {
    let project = window_project(window, cx)?;
    let project = project.read(cx);
    let matcher = WorkspaceGlobs::new(std::slice::from_ref(&glob))?;
    // Folders in order, and each folder's files in the order the worktree
    // keeps them (by path, a folder's contents right after it), so listing
    // can stop at the limit instead of collecting everything first.
    let mut worktrees = project
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx))
        .collect::<Vec<_>>();
    worktrees.sort_by_key(|worktree| worktree.abs_path());
    let mut files = Vec::new();
    for worktree in worktrees {
        let root = canonical_root(worktree, cx);
        let matching = worktree.files(false, 0).filter(|entry| {
            matcher.is_match(entry.path.as_unix_str()) && is_eligible_file(worktree, &root, entry)
        });
        for entry in matching {
            if files.len() == limit {
                return Ok(files);
            }
            files.push(location_in(worktree, &entry.path));
        }
    }
    Ok(files)
}

pub fn search_text(
    query: String,
    options: LatheSearchOptions,
    limit: usize,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<LatheSearchResults>> {
    let started = cx.update(|cx| {
        let project = window_project(window, cx)?;
        let path_style = project.read(cx).path_style(cx);
        let include = PathMatcher::new(&options.include_globs, path_style)
            .map_err(|error| anyhow!("invalid include glob: {error}"))?;
        // Leave private files out of the search itself, so they can't use up
        // its budget of matching files before public ones are reached. Only
        // globs every folder shares: the exclusion applies to all of them,
        // and a folder's own `private_files` mustn't hide another's files.
        // Each file is still checked as it's found.
        let mut shared_private: Option<Vec<String>> = None;
        for worktree in project.read(cx).visible_worktrees(cx) {
            let location = ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: RelPath::empty_arc(),
            };
            let settings = project::WorktreeSettings::get(Some((&location).into()), cx);
            let globs = settings
                .private_files
                .sources()
                .map(str::to_string)
                .collect::<Vec<_>>();
            shared_private = Some(match shared_private {
                None => globs,
                Some(shared) => shared
                    .into_iter()
                    .filter(|glob| globs.contains(glob))
                    .collect(),
            });
        }
        let mut exclude_globs = options.exclude_globs.clone();
        for glob in shared_private.unwrap_or_default() {
            if !exclude_globs.contains(&glob) {
                exclude_globs.push(glob);
            }
        }
        let exclude = PathMatcher::new(&exclude_globs, path_style)
            .map_err(|error| anyhow!("invalid exclude glob: {error}"))?;
        let query = if options.regex {
            SearchQuery::regex(
                &query,
                options.whole_word,
                options.case_sensitive,
                options.include_ignored,
                false,
                include,
                exclude,
                false,
                None,
            )
        } else {
            SearchQuery::text(
                &query,
                options.whole_word,
                options.case_sensitive,
                options.include_ignored,
                include,
                exclude,
                false,
                None,
            )
        }
        .map_err(|error| anyhow!("invalid search: {error}"))?;
        let results = project.update(cx, |project, cx| project.search(query, cx));
        anyhow::Ok((project.downgrade(), results))
    });
    cx.spawn(async move |cx| {
        let (project, results) = started?;
        // Keep the search running until we're done reading it.
        let _search = results.task_handle;
        let mut found = LatheSearchResults::default();
        let fs = cx.update(|cx| {
            project
                .upgrade()
                .map(|project| project.read(cx).fs().clone())
        });
        let Some(fs) = fs else {
            return Ok(found);
        };
        while let Ok(result) = results.rx.recv().await {
            match result {
                SearchResult::Buffer { buffer, ranges } => {
                    let file = cx.update(|cx| searched_file(&project.upgrade()?, &buffer, cx));
                    let Some((worktree, location, folder)) = file else {
                        continue;
                    };
                    // Search reads files through symlinks, so check what each
                    // one really is, as reading it would, before its matches
                    // count. A file only open in memory, gone from disk, is
                    // fine.
                    let checked = check_real_file(
                        &fs,
                        &worktree,
                        Path::new(&location.abs_path),
                        &folder,
                        &location.abs_path,
                        cx,
                    )
                    .await;
                    // Without saying so: a count of refused files that matched
                    // would tell the extension what a private file holds, one
                    // query at a time, when another of its names is private.
                    if let Err(RealFileError::Refused(_)) = checked {
                        continue;
                    }
                    let full = cx.update(|cx| {
                        push_matches(&location, &buffer, &ranges, limit, &mut found, cx)
                    });
                    if full {
                        break;
                    }
                }
                SearchResult::LimitReached => {
                    found.limit_reached = true;
                    break;
                }
                SearchResult::WaitingForScan | SearchResult::Searching => {}
            }
        }
        found.matches.sort_by(|a, b| {
            (&a.location.folder, &a.location.path, a.range.start).cmp(&(
                &b.location.folder,
                &b.location.path,
                b.range.start,
            ))
        });
        Ok(found)
    })
}

/// Where a buffer search found matches in is, if extensions may see it.
fn searched_file(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &App,
) -> Option<(Entity<Worktree>, LatheFileLocation, PathBuf)> {
    let file = buffer.read(cx).file()?;
    let worktree_entity = project.read(cx).worktree_for_id(file.worktree_id(cx), cx)?;
    let worktree = worktree_entity.read(cx);
    if !worktree.is_visible()
        || is_private(worktree, file.path())
        || worktree
            .entry_for_path(file.path())
            .is_some_and(|entry| entry.is_external)
    {
        return None;
    }
    Some((
        worktree_entity.clone(),
        location_in(worktree, file.path()),
        worktree.abs_path().to_path_buf(),
    ))
}

/// Adds a buffer's matches to `found`; returns whether it went past `limit`.
fn push_matches(
    location: &LatheFileLocation,
    buffer: &Entity<Buffer>,
    ranges: &[std::ops::Range<language::Anchor>],
    limit: usize,
    found: &mut LatheSearchResults,
    cx: &App,
) -> bool {
    let buffer = buffer.read(cx);
    let snapshot = buffer.snapshot();
    for range in ranges {
        if found.matches.len() >= limit {
            found.limit_reached = true;
            return true;
        }
        let start = range.start.to_offset(&snapshot);
        let end = range.end.to_offset(&snapshot);
        let point = range.start.to_point_utf16(&snapshot);
        let row = point.row;
        // Only as much of the line as is kept: a minified file is one huge
        // line, and copying all of it for every match would stall the UI.
        let line_start = snapshot.point_to_offset(language::Point::new(row, 0));
        let line_text = snapshot
            .chars_at(line_start)
            .take_while(|ch| *ch != '\n')
            .take(MAX_LINE_TEXT_CHARS)
            .collect::<String>();
        found.matches.push(LatheSearchMatch {
            location: location.clone(),
            range: start..end,
            line: row + 1,
            column: point.column + 1,
            line_text,
        });
    }
    false
}
