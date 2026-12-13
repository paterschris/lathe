//! Files for the Lathe extension API's `workspace` interface: reading,
//! finding, searching and editing files in the folders open in Lathe, and
//! telling extensions when watched files change.
//!
//! Every path must be inside a visible folder of a local project, must not
//! be private (`private_files`), and must not lead outside its folder
//! through `..` or a symlink.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashSet;
use editor::Editor;
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{
    LatheFileChange, LatheFileChangeKind, LatheFileContent, LatheFileEdit, LatheFileLocation,
    LatheSearchMatch, LatheSearchOptions, LatheSearchResults, validate_ranges,
};
use extension_host::wasm_host::lathe_workspace::{
    MAX_FILE_BYTES, MAX_LINE_TEXT_CHARS, PendingFileChanges, text_version, truncate_line,
};
use fs::Fs;
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Global, Task, WeakEntity};
use language::{Buffer, LineEnding, ToOffset as _, ToPointUtf16 as _};
use project::search::{SearchQuery, SearchResult};
use project::{PathChange, Project, ProjectPath, Worktree};
use util::paths::{PathMatcher, PathStyle};
use util::rel_path::RelPath;
use workspace::{MultiWorkspace, Workspace};

/// How long file changes must pause before extensions hear about them.
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(300);
/// The longest a change waits while files keep changing.
const CHANGE_MAX_DELAY: Duration = Duration::from_secs(2);
/// The most changes collected between deliveries, before extensions'
/// globs narrow them down. Past it, changes are dropped and every watching
/// extension is told its batch is incomplete.
const MAX_COLLECTED_CHANGES: usize = 50_000;

struct LatheWorkspaceState {
    projects: Vec<WeakEntity<Project>>,
    changes: PendingFileChanges,
    first_change_at: Option<Instant>,
    pending: Option<Task<()>>,
}

impl Default for LatheWorkspaceState {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            changes: PendingFileChanges::with_limit(MAX_COLLECTED_CHANGES),
            first_change_at: None,
            pending: None,
        }
    }
}

impl Global for LatheWorkspaceState {}

pub fn init(cx: &mut App) {
    cx.set_global(LatheWorkspaceState::default());
    if let Some(store) = ExtensionStore::try_global(cx) {
        cx.observe(&store, |store, cx| {
            if !store.read(cx).has_lathe_files_to_redeliver() {
                return;
            }
            store
                .update(cx, |store, cx| store.redeliver_lathe_files(cx))
                .detach();
        })
        .detach();
    }
    cx.observe_new(|project: &mut Project, _window, cx| {
        if !project.is_local() {
            return;
        }
        let this = cx.weak_entity();
        let state = cx.global_mut::<LatheWorkspaceState>();
        state.projects.retain(|project| project.upgrade().is_some());
        state.projects.push(this);
        cx.subscribe_self(|project, event, cx| {
            if let project::Event::WorktreeUpdatedEntries(worktree_id, changes) = event {
                let wants = ExtensionStore::try_global(cx)
                    .is_some_and(|store| store.read(cx).wants_lathe_file_changes());
                if !wants {
                    return;
                }
                let Some(worktree) = project.worktree_for_id(*worktree_id, cx) else {
                    return;
                };
                let worktree = worktree.read(cx);
                if !worktree.is_visible() {
                    return;
                }
                let found = changes
                    .iter()
                    .filter_map(|(path, _, change)| to_file_change(worktree, path, *change))
                    .collect::<Vec<_>>();
                note_changes(found, cx);
            }
        })
        .detach();
    })
    .detach();
}

fn to_file_change(
    worktree: &Worktree,
    path: &RelPath,
    change: PathChange,
) -> Option<LatheFileChange> {
    let kind = match change {
        // The initial scan finds what was already there.
        PathChange::Loaded => return None,
        PathChange::Added => LatheFileChangeKind::Created,
        PathChange::Updated | PathChange::AddedOrUpdated => LatheFileChangeKind::Changed,
        PathChange::Removed => LatheFileChangeKind::Deleted,
    };
    if path.is_empty() || is_private(worktree, path) {
        return None;
    }
    if kind != LatheFileChangeKind::Deleted {
        let entry = worktree.entry_for_path(path)?;
        if !entry.is_file() || entry.is_ignored || entry.is_external {
            return None;
        }
    }
    Some(LatheFileChange {
        location: location_in(worktree, path),
        kind,
    })
}

fn note_changes(changes: Vec<LatheFileChange>, cx: &mut App) {
    if changes.is_empty() {
        return;
    }
    let now = cx.background_executor().now();
    let state = cx.global_mut::<LatheWorkspaceState>();
    for change in changes {
        state.changes.push(change);
    }
    let first_change_at = *state.first_change_at.get_or_insert(now);
    let since_first = now.saturating_duration_since(first_change_at);
    let delay = CHANGE_DEBOUNCE.min(CHANGE_MAX_DELAY.saturating_sub(since_first));
    let pending = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(deliver_changes);
    });
    cx.global_mut::<LatheWorkspaceState>().pending = Some(pending);
}

fn deliver_changes(cx: &mut App) {
    let state = cx.global_mut::<LatheWorkspaceState>();
    let changes = std::mem::replace(
        &mut state.changes,
        PendingFileChanges::with_limit(MAX_COLLECTED_CHANGES),
    );
    state.first_change_at = None;
    state.pending = None;
    if changes.is_empty() {
        return;
    }
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let (changes, truncated) = changes.into_batch();
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(changes, truncated, cx)
        })
        .detach();
}

/// Whether `private_files` covers the path, in any letter case, since on a
/// case-insensitive disk `.ENV` is `.env`. Scanned entries carry their own
/// answer; the settings cover paths not scanned (in ignored folders, say).
fn is_private(worktree: &Worktree, path: &RelPath) -> bool {
    if worktree
        .entry_for_path(path)
        .is_some_and(|entry| entry.is_private)
    {
        return true;
    }
    let Some(local) = worktree.as_local() else {
        return true;
    };
    if local.is_path_private(path) {
        return true;
    }
    let lowercase = path.as_unix_str().to_lowercase();
    RelPath::from_unix_str(&lowercase).map_or(true, |lowercase| local.is_path_private(lowercase))
}

fn location_in(worktree: &Worktree, path: &RelPath) -> LatheFileLocation {
    LatheFileLocation {
        abs_path: worktree.absolutize(path).to_string_lossy().into_owned(),
        path: path.as_unix_str().to_string(),
        folder: worktree.abs_path().to_string_lossy().into_owned(),
    }
}

fn local_projects(cx: &App) -> Vec<Entity<Project>> {
    cx.try_global::<LatheWorkspaceState>()
        .map(|state| {
            state
                .projects
                .iter()
                .filter_map(|project| project.upgrade())
                .filter(|project| project.read(cx).is_local())
                .collect()
        })
        .unwrap_or_default()
}

/// The workspace in `window`, or in the active window when `None`.
fn window_workspace(window: Option<AnyWindowHandle>, cx: &App) -> Option<Entity<Workspace>> {
    let windows = match window {
        Some(window) => vec![window],
        None => cx.active_window().into_iter().chain(cx.windows()).collect(),
    };
    windows.into_iter().find_map(|window| {
        let window = window.downcast::<MultiWorkspace>()?;
        Some(window.read(cx).ok()?.workspace().clone())
    })
}

fn window_project(window: Option<AnyWindowHandle>, cx: &App) -> Result<Entity<Project>> {
    let workspace =
        window_workspace(window, cx).context("no Lathe window is open to look for files in")?;
    let project = workspace.read(cx).project().clone();
    if !project.read(cx).is_local() {
        bail!("files in remote projects aren't available to extensions yet");
    }
    Ok(project)
}

/// A file an extension named, found in a folder open in Lathe.
struct ResolvedFile {
    project: Entity<Project>,
    worktree: Entity<Worktree>,
    project_path: ProjectPath,
    location: LatheFileLocation,
    abs_path: PathBuf,
    folder: PathBuf,
}

fn resolve(path: &str, window: Option<AnyWindowHandle>, cx: &App) -> Result<ResolvedFile> {
    let std_path = Path::new(path);
    if path.is_empty() {
        bail!("the path is empty");
    }
    if std_path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        bail!("{path:?} must not contain `..`");
    }
    let (project, worktree, relative) = if std_path.is_absolute() {
        local_projects(cx)
            .into_iter()
            .find_map(|project| {
                let (worktree, relative) = project.read(cx).find_worktree(std_path, cx)?;
                worktree
                    .read(cx)
                    .is_visible()
                    .then(|| (project.clone(), worktree, relative))
            })
            .with_context(|| format!("{path:?} is not in a folder open in Lathe"))?
    } else {
        let project = window_project(window, cx)?;
        let path_style = project.read(cx).path_style(cx);
        let relative = RelPath::new(std_path, path_style)
            .with_context(|| format!("{path:?} is not a valid relative path"))?
            .into_arc();
        let worktrees = project.read(cx).visible_worktrees(cx).collect::<Vec<_>>();
        let worktree = worktrees
            .iter()
            .find(|worktree| worktree.read(cx).entry_for_path(&relative).is_some())
            .or_else(|| worktrees.first())
            .cloned()
            .context("the window has no folders open")?;
        (project, worktree, relative)
    };
    let worktree_ref = worktree.read(cx);
    if relative.is_empty() {
        bail!("{path:?} is a folder, not a file");
    }
    if is_private(worktree_ref, &relative) {
        bail!("{path:?} is private (see the `private_files` setting)");
    }
    Ok(ResolvedFile {
        project,
        worktree: worktree.clone(),
        project_path: ProjectPath {
            worktree_id: worktree_ref.id(),
            path: relative.clone(),
        },
        location: location_in(worktree_ref, &relative),
        abs_path: worktree_ref.absolutize(&relative),
        folder: worktree_ref.abs_path().to_path_buf(),
    })
}

/// The file a path really names, once symlinks are followed.
struct RealFile {
    /// Canonical, and lowercased on case-insensitive disks, so two names
    /// for one file compare equal.
    key: PathBuf,
    path: PathBuf,
    size: u64,
}

/// Why [`check_real_file`] refused a file.
enum RealFileError {
    /// Nothing is there. An open buffer may still hold the file's text.
    Missing(anyhow::Error),
    /// Something is there that extensions mustn't touch.
    Refused(anyhow::Error),
}

impl From<RealFileError> for anyhow::Error {
    fn from(error: RealFileError) -> Self {
        match error {
            RealFileError::Missing(error) | RealFileError::Refused(error) => error,
        }
    }
}

/// Follows symlinks and checks that what's really there is a regular file
/// inside `folder` that isn't private. A symlink that leads outside the
/// folder, or to a private file inside it, is refused.
async fn check_real_file(
    fs: &Arc<dyn Fs>,
    worktree: &Entity<Worktree>,
    abs_path: &Path,
    folder: &Path,
    display: &str,
    cx: &mut AsyncApp,
) -> std::result::Result<RealFile, RealFileError> {
    let real_path = fs
        .canonicalize(abs_path)
        .await
        .map_err(|_| RealFileError::Missing(anyhow!("{display} does not exist")))?;
    let real_folder = fs
        .canonicalize(folder)
        .await
        .map_err(RealFileError::Refused)?;
    let Ok(real_relative) = real_path.strip_prefix(&real_folder) else {
        return Err(RealFileError::Refused(anyhow!(
            "{display} links to a file outside its folder"
        )));
    };
    let (private, case_sensitive) = cx.update(|cx| {
        let worktree = worktree.read(cx);
        let private = RelPath::new(real_relative, PathStyle::local()).map_or(true, |relative| {
            relative.is_empty() || is_private(worktree, &relative)
        });
        let case_sensitive = worktree
            .as_local()
            .is_some_and(|local| local.fs_is_case_sensitive());
        (private, case_sensitive)
    });
    if private {
        return Err(RealFileError::Refused(anyhow!(
            "{display} is private (see the `private_files` setting)"
        )));
    }
    let metadata = fs
        .metadata(&real_path)
        .await
        .map_err(RealFileError::Refused)?
        .ok_or_else(|| RealFileError::Missing(anyhow!("{display} does not exist")))?;
    if metadata.is_dir {
        return Err(RealFileError::Refused(anyhow!(
            "{display} is a folder, not a file"
        )));
    }
    if metadata.is_fifo {
        return Err(RealFileError::Refused(anyhow!(
            "{display} is not a regular file"
        )));
    }
    let key = if case_sensitive {
        real_path.clone()
    } else {
        PathBuf::from(real_path.to_string_lossy().to_lowercase())
    };
    Ok(RealFile {
        key,
        path: real_path,
        size: metadata.len,
    })
}

async fn check_on_disk(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    cx: &mut AsyncApp,
) -> std::result::Result<RealFile, RealFileError> {
    check_real_file(
        fs,
        &file.worktree,
        &file.abs_path,
        &file.folder,
        &file.location.abs_path,
        cx,
    )
    .await
}

pub fn read_file(
    path: String,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<LatheFileContent>> {
    let prepared = cx.update(|cx| {
        let file = resolve(&path, window, cx)?;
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
    let matcher = PathMatcher::new([glob.as_str()], project.path_style(cx))
        .map_err(|error| anyhow!("invalid glob {glob:?}: {error}"))?;
    let mut files = Vec::new();
    for worktree in project.visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        for entry in worktree.files(false, 0) {
            if entry.is_external || !matcher.is_match(&entry.path) {
                continue;
            }
            if is_private(worktree, &entry.path) {
                continue;
            }
            files.push(location_in(worktree, &entry.path));
        }
    }
    files.sort_by(|a, b| (&a.folder, &a.path).cmp(&(&b.folder, &b.path)));
    files.truncate(limit);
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
        let exclude = PathMatcher::new(&options.exclude_globs, path_style)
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
        let line_start = snapshot.point_to_offset(language::Point::new(row, 0));
        let line_end = snapshot.point_to_offset(language::Point::new(row, snapshot.line_len(row)));
        let line_text = snapshot
            .text_for_range(line_start..line_end)
            .collect::<String>();
        found.matches.push(LatheSearchMatch {
            location: location.clone(),
            range: start..end,
            line: row + 1,
            column: point.column + 1,
            line_text: truncate_line(&line_text, MAX_LINE_TEXT_CHARS),
        });
    }
    false
}

pub fn apply_edit(
    edits: Vec<LatheFileEdit>,
    save: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        // Find every file first, so a bad path changes nothing.
        let files = cx.update(|cx| {
            edits
                .iter()
                .map(|edit| resolve(&edit.path, window, cx))
                .collect::<Result<Vec<_>>>()
        })?;
        let fs = cx.update(|cx| files.first().map(|file| file.project.read(cx).fs().clone()));
        let fs = fs.context("apply-edit needs at least one file")?;
        // Two names (a symlink, other letter case) for one file would have
        // the second edit land on text the first already changed.
        let mut seen = HashSet::default();
        for file in &files {
            let real = check_on_disk(&fs, file, cx).await?;
            if !seen.insert(real.key) {
                bail!("{} is listed more than once", file.location.abs_path);
            }
        }

        let opening = cx.update(|cx| {
            files
                .iter()
                .map(|file| {
                    file.project.update(cx, |project, cx| {
                        project.open_buffer(file.project_path.clone(), cx)
                    })
                })
                .collect::<Vec<_>>()
        });
        let mut buffers = Vec::with_capacity(files.len());
        for (file, task) in files.iter().zip(opening) {
            let buffer = task
                .await
                .with_context(|| format!("opening {}", file.location.abs_path))?;
            buffers.push(buffer);
        }
        let distinct = buffers
            .iter()
            .map(|buffer| buffer.entity_id())
            .collect::<HashSet<_>>();
        if distinct.len() != buffers.len() {
            bail!("the same file is listed more than once");
        }

        // Check everything and apply it in one go, so nothing can change in
        // between and either every file changes or none does.
        cx.update(|cx| {
            for ((file, edit), buffer) in files.iter().zip(&edits).zip(&buffers) {
                let buffer = buffer.read(cx);
                let name = &file.location.abs_path;
                if buffer.read_only() {
                    bail!("{name} is read-only");
                }
                let text = buffer.text();
                if let Some(version) = edit.version
                    && version != text_version(&text)
                {
                    bail!("{name} changed since it was read; read it again and retry");
                }
                validate_ranges(&text, edit.edits.iter().map(|(range, _)| range), true)
                    .with_context(|| format!("in {name}"))?;
            }
            for (edit, buffer) in edits.iter().zip(&buffers) {
                if edit.edits.is_empty() {
                    continue;
                }
                buffer.update(cx, |buffer, cx| {
                    buffer.edit(edit.edits.iter().cloned(), None, cx);
                });
            }
            anyhow::Ok(())
        })?;

        if save {
            let mut by_project: Vec<(Entity<Project>, collections::HashSet<Entity<Buffer>>)> =
                Vec::new();
            for (file, buffer) in files.iter().zip(&buffers) {
                match by_project
                    .iter_mut()
                    .find(|(project, _)| project == &file.project)
                {
                    Some((_, buffers)) => {
                        buffers.insert(buffer.clone());
                    }
                    None => by_project.push((
                        file.project.clone(),
                        collections::HashSet::from_iter([buffer.clone()]),
                    )),
                }
            }
            let mut saved = Ok(());
            for (project, buffers) in by_project {
                saved = cx
                    .update(|cx| {
                        project.update(cx, |project, cx| project.save_buffers(buffers, cx))
                    })
                    .await;
                if saved.is_err() {
                    break;
                }
            }
            if let Err(error) = saved {
                // The edits are made; don't leave unsaved ones out of sight.
                cx.update(|cx| {
                    for (file, buffer) in files.iter().zip(&buffers) {
                        if buffer.read(cx).is_dirty() {
                            show_in_tab(&file.project, buffer, window, cx);
                        }
                    }
                });
                return Err(error.context("the files were edited but not all of them saved"));
            }
        } else {
            cx.update(|cx| {
                for (file, buffer) in files.iter().zip(&buffers) {
                    show_in_tab(&file.project, buffer, window, cx);
                }
            });
        }
        Ok(())
    })
}

/// Makes sure an edited, unsaved buffer has a tab somewhere, opening one in
/// the background (without activating it) in a window showing `project`,
/// preferring `window`.
fn show_in_tab(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    window: Option<AnyWindowHandle>,
    cx: &mut App,
) {
    let windows = window
        .into_iter()
        .chain(cx.active_window())
        .chain(cx.windows())
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect::<Vec<_>>();
    let mut target = None;
    for window in windows {
        let Ok(multi) = window.read(cx) else {
            continue;
        };
        let workspace = multi.workspace().clone();
        let has_tab = workspace
            .read(cx)
            .items_of_type::<Editor>(cx)
            .any(|editor| {
                editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer)
            });
        if has_tab {
            return;
        }
        if target.is_none() && workspace.read(cx).project() == project {
            target = Some((window, workspace));
        }
    }
    let Some((window, workspace)) = target else {
        return;
    };
    let buffer = buffer.clone();
    let project = project.clone();
    window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.add_item_inner(Box::new(editor), false, false, false, None, window, cx);
                });
            });
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use settings::SettingsStore;

    async fn setup(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>, Entity<Workspace>) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
            init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/root",
            json!({
                "a.rs": "fn a() {}\n// TODO: a\n",
                "b.rs": "// TODO: b\r\n",
                ".env": "SECRET=1",
                "notes.md": "TODO: notes",
                "sub": { "c.rs": "fn c() {}" },
            }),
        )
        .await;
        fs.insert_tree("/outside", json!({ "secret.rs": "// secret" }))
            .await;
        fs.insert_symlink("/root/link.rs", PathBuf::from("/outside/secret.rs"))
            .await;
        fs.insert_symlink("/root/public.txt", PathBuf::from("/root/.env"))
            .await;
        fs.insert_symlink("/root/alias.rs", PathBuf::from("/root/a.rs"))
            .await;
        let project = Project::test(fs.clone(), [Path::new("/root")], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi, _| multi.workspace().clone())
            .unwrap();
        cx.run_until_parked();
        (fs, project, workspace)
    }

    async fn read(path: &str, cx: &mut TestAppContext) -> Result<LatheFileContent> {
        let task = read_file(path.to_string(), None, &mut cx.to_async());
        task.await
    }

    fn tab_paths(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Vec<String> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<Editor>(cx)
                .filter_map(|editor| {
                    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
                    Some(buffer.read(cx).file()?.path().as_unix_str().to_string())
                })
                .collect()
        })
    }

    fn active_tab(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
        workspace.read_with(cx, |workspace, cx| {
            let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
            let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
            Some(buffer.read(cx).file()?.path().as_unix_str().to_string())
        })
    }

    #[gpui::test]
    async fn test_read_and_find(cx: &mut TestAppContext) {
        let (fs, project, _workspace) = setup(cx).await;

        let a = read("a.rs", cx).await.unwrap();
        assert_eq!(a.text, "fn a() {}\n// TODO: a\n");
        assert_eq!(a.location.path, "a.rs");
        assert_eq!(a.location.folder, "/root");
        assert_eq!(a.location.abs_path, "/root/a.rs");
        assert!(!a.dirty);
        assert_eq!(read("/root/a.rs", cx).await.unwrap(), a);
        assert_eq!(
            read("b.rs", cx).await.unwrap().text,
            "// TODO: b\n",
            "line endings are normalized"
        );

        for (path, expected) in [
            (".env", "private"),
            (".ENV", "private"),
            ("public.txt", "private"),
            ("../outside/secret.rs", "`..`"),
            ("/outside/secret.rs", "not in a folder open in Lathe"),
            ("link.rs", "outside its folder"),
            ("missing.rs", "does not exist"),
            ("sub", "folder"),
        ] {
            let error = read(path, cx).await.expect_err(path);
            assert!(format!("{error:#}").contains(expected), "{path}: {error:#}");
        }

        let found = cx
            .update(|cx| find_files("**/*.rs".into(), 100, None, cx))
            .unwrap();
        assert_eq!(
            found
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a.rs", "alias.rs", "b.rs", "sub/c.rs"]
        );
        let found = cx
            .update(|cx| find_files("**/*".into(), 2, None, cx))
            .unwrap();
        assert_eq!(found.len(), 2, "the limit is kept");
        let found = cx
            .update(|cx| find_files("**/.env".into(), 100, None, cx))
            .unwrap();
        assert!(found.is_empty(), "private files aren't listed");
        fs.insert_file("/root/.ENV", b"SECRET=2".to_vec()).await;
        cx.run_until_parked();
        let found = cx
            .update(|cx| find_files("**/*".into(), 100, None, cx))
            .unwrap();
        assert!(
            found
                .iter()
                .all(|file| !file.path.eq_ignore_ascii_case(".env")),
            "private files aren't listed in any letter case: {found:?}"
        );

        // A symlink leading outside stays refused while its file is open.
        let _open = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/root/link.rs", cx)
            })
            .await
            .unwrap();
        let error = read("link.rs", cx).await.expect_err("open symlink");
        assert!(
            format!("{error:#}").contains("outside its folder"),
            "{error:#}"
        );
    }

    #[gpui::test]
    async fn test_search(cx: &mut TestAppContext) {
        let (fs, _project, _workspace) = setup(cx).await;
        let options = LatheSearchOptions {
            case_sensitive: true,
            include_globs: vec!["**/*.rs".into()],
            ..Default::default()
        };
        let task = search_text(
            "TODO".into(),
            options.clone(),
            100,
            None,
            &mut cx.to_async(),
        );
        let results = task.await.unwrap();
        assert!(!results.limit_reached);
        let found = results
            .matches
            .iter()
            .map(|found| {
                (
                    found.location.path.as_str(),
                    found.range.clone(),
                    found.line,
                    found.column,
                    found.line_text.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            vec![
                ("a.rs", 13..17, 2, 4, "// TODO: a"),
                // A symlink to a file in the folder is fine.
                ("alias.rs", 13..17, 2, 4, "// TODO: a"),
                ("b.rs", 3..7, 1, 4, "// TODO: b"),
            ]
        );

        // Search reads through symlinks; what they lead to is checked.
        for query in ["secret", "SECRET"] {
            let task = search_text(
                query.into(),
                LatheSearchOptions {
                    case_sensitive: true,
                    include_ignored: true,
                    ..Default::default()
                },
                100,
                None,
                &mut cx.to_async(),
            );
            let results = task.await.unwrap();
            assert_eq!(results.matches, Vec::new(), "{query}");
        }

        // Refused files' matches don't use up the limit.
        fs.insert_file("/root/z_real.rs", b"// SECRET".to_vec())
            .await;
        cx.run_until_parked();
        let task = search_text(
            "SECRET".into(),
            LatheSearchOptions {
                case_sensitive: true,
                include_ignored: true,
                ..Default::default()
            },
            1,
            None,
            &mut cx.to_async(),
        );
        let results = task.await.unwrap();
        assert_eq!(
            results
                .matches
                .iter()
                .map(|found| found.location.path.as_str())
                .collect::<Vec<_>>(),
            vec!["z_real.rs"]
        );
        assert!(!results.limit_reached);

        let task = search_text(
            "TODO".into(),
            LatheSearchOptions::default(),
            1,
            None,
            &mut cx.to_async(),
        );
        let results = task.await.unwrap();
        assert_eq!(results.matches.len(), 1);
        assert!(results.limit_reached);
    }

    #[gpui::test]
    async fn test_apply_edit(cx: &mut TestAppContext) {
        let (fs, project, workspace) = setup(cx).await;
        let a = read("a.rs", cx).await.unwrap();
        let b = read("b.rs", cx).await.unwrap();
        let edit = |path: &str, version, range: std::ops::Range<usize>, text: &str| LatheFileEdit {
            path: path.into(),
            version,
            edits: vec![(range, text.into())],
        };
        let apply = |edits, save, cx: &mut TestAppContext| {
            let task = apply_edit(edits, save, None, &mut cx.to_async());
            task
        };

        // Anything wrong anywhere means nothing changes.
        for (edits, expected) in [
            (
                vec![
                    edit("a.rs", Some(a.version), 13..17, "DONE"),
                    edit("b.rs", Some(b.version + 1), 3..7, "DONE"),
                ],
                "changed since it was read",
            ),
            (
                vec![
                    edit("a.rs", Some(a.version), 13..17, "DONE"),
                    edit("b.rs", None, 3..700, "DONE"),
                ],
                "past the end",
            ),
            (
                vec![
                    edit("a.rs", None, 13..17, "DONE"),
                    edit(".env", None, 0..0, "x"),
                ],
                "private",
            ),
            (
                vec![
                    edit("a.rs", None, 13..17, "DONE"),
                    edit("new.rs", None, 0..0, "x"),
                ],
                "does not exist",
            ),
            (
                vec![
                    edit("a.rs", None, 13..17, "DONE"),
                    edit("/root/a.rs", None, 0..0, "x"),
                ],
                "more than once",
            ),
            (
                vec![
                    edit("a.rs", None, 13..17, "DONE"),
                    edit("alias.rs", None, 0..0, "x"),
                ],
                "more than once",
            ),
            (vec![edit("public.txt", None, 0..0, "x")], "private"),
        ] {
            let error = apply(edits, false, cx).await.expect_err(expected);
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(read("a.rs", cx).await.unwrap().text, a.text, "{expected}");
            assert!(
                project.read_with(cx, |project, cx| {
                    project
                        .opened_buffers(cx)
                        .iter()
                        .all(|buffer| !buffer.read(cx).is_dirty())
                }),
                "{expected}: no buffer was edited"
            );
        }
        assert_eq!(tab_paths(&workspace, cx), Vec::<String>::new());

        // The user is looking at notes.md; edited files mustn't take over.
        let worktree_id = project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let window = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_path(
                        (worktree_id, util::rel_path::rel_path("notes.md")),
                        None,
                        true,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
            .await
            .unwrap();
        cx.run_until_parked();

        apply(
            vec![
                edit("a.rs", Some(a.version), 13..17, "DONE"),
                edit("b.rs", Some(b.version), 3..7, "DONE"),
            ],
            false,
            cx,
        )
        .await
        .unwrap();
        cx.run_until_parked();
        let a_now = read("a.rs", cx).await.unwrap();
        assert_eq!(a_now.text, "fn a() {}\n// DONE: a\n");
        assert!(a_now.dirty, "unsaved edits stay unsaved");
        assert_eq!(fs.load(Path::new("/root/a.rs")).await.unwrap(), a.text);
        let mut tabs = tab_paths(&workspace, cx);
        tabs.sort();
        assert_eq!(
            tabs,
            vec!["a.rs", "b.rs", "notes.md"],
            "edited files open in tabs"
        );
        assert_eq!(
            active_tab(&workspace, cx).as_deref(),
            Some("notes.md"),
            "the tabs open in the background"
        );

        // Editing again doesn't open another tab.
        apply(vec![edit("a.rs", None, 0..0, "// x\n")], false, cx)
            .await
            .unwrap();
        cx.run_until_parked();
        assert_eq!(tab_paths(&workspace, cx).len(), 3);

        // Saving writes the file, CRLF and all.
        apply(vec![edit("b.rs", None, 0..0, "// saved\n")], true, cx)
            .await
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            fs.load(Path::new("/root/b.rs")).await.unwrap(),
            "// saved\r\n// DONE: b\r\n"
        );
    }
}
