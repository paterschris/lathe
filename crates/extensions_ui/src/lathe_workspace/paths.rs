//! Which files extensions may touch: resolving paths to files in visible
//! folders and checking what's really on disk behind them.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use extension_host::wasm_host::lathe::LatheFileLocation;
use fs::Fs;
use gpui::{AnyWindowHandle, App, AsyncApp, Entity};
use project::{Project, ProjectPath, Worktree};
use util::paths::PathStyle;
use util::rel_path::{RelPath, RelPathBuf};
use workspace::{MultiWorkspace, Workspace};

use super::watch::LatheWorkspaceState;

/// Whether extensions may see this entry in listings and file changes: a
/// file, not ignored, not private, and not reached through a symlink (its
/// own or a folder's) that leads outside the folder or to a private file.
/// `root` is the folder's path with symlinks resolved.
pub(super) fn is_eligible_file(worktree: &Worktree, root: &Path, entry: &project::Entry) -> bool {
    if !entry.is_file()
        || entry.is_ignored
        || entry.is_external
        || entry.path.is_empty()
        || is_private(worktree, &entry.path)
    {
        return false;
    }
    match real_relative_path(worktree, root, &entry.path) {
        Some(real) => !real.as_rel_path().is_empty() && !is_private(worktree, real.as_rel_path()),
        None => false,
    }
}

/// Where `path` really is in the folder, following the nearest symlink on
/// the way (only symlinks themselves record where they lead; the files
/// under a symlinked folder don't). `None` when it's outside the folder or
/// can't be placed.
fn real_relative_path(worktree: &Worktree, root: &Path, path: &RelPath) -> Option<RelPathBuf> {
    for ancestor in path.ancestors() {
        let Some(target) = worktree
            .entry_for_path(ancestor)
            .and_then(|entry| entry.canonical_path.as_ref())
        else {
            continue;
        };
        let rest = path.strip_prefix(ancestor).ok()?;
        let relative = target.strip_prefix(root).ok()?;
        let relative = RelPath::new(relative, PathStyle::local()).ok()?;
        return Some(relative.join(rest));
    }
    Some(path.to_rel_path_buf())
}

/// Whether `private_files` covers the path, in any letter case, since on a
/// case-insensitive disk `.ENV` is `.env`. Scanned entries carry their own
/// answer; the settings cover paths not scanned (in ignored folders, say).
pub(super) fn is_private(worktree: &Worktree, path: &RelPath) -> bool {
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

pub(super) fn location_in(worktree: &Worktree, path: &RelPath) -> LatheFileLocation {
    LatheFileLocation {
        abs_path: worktree.absolutize(path).to_string_lossy().into_owned(),
        path: path.as_unix_str().to_string(),
        folder: worktree.abs_path().to_string_lossy().into_owned(),
    }
}

pub(super) fn local_projects(cx: &App) -> Vec<Entity<Project>> {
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

pub(super) fn window_project(window: Option<AnyWindowHandle>, cx: &App) -> Result<Entity<Project>> {
    let workspace =
        window_workspace(window, cx).context("no Lathe window is open to look for files in")?;
    let project = workspace.read(cx).project().clone();
    if !project.read(cx).is_local() {
        bail!("files in remote projects aren't available to extensions yet");
    }
    Ok(project)
}

/// A file an extension named, found in a folder open in Lathe.
pub(super) struct ResolvedFile {
    pub(super) project: Entity<Project>,
    pub(super) worktree: Entity<Worktree>,
    pub(super) project_path: ProjectPath,
    pub(super) location: LatheFileLocation,
    pub(super) abs_path: PathBuf,
    pub(super) folder: PathBuf,
}

/// What [`resolve`] does with a relative path that names a file or folder in
/// more than one of the window's folders.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ambiguous {
    /// Take the first folder: harmless when only reading.
    First,
    /// Refuse it, so a change can't land in a folder the extension didn't
    /// mean.
    Refuse,
}

pub(super) fn resolve(
    path: &str,
    ambiguous: Ambiguous,
    window: Option<AnyWindowHandle>,
    cx: &App,
) -> Result<ResolvedFile> {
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
        // The same folder can be open in several windows, each with its own
        // buffers. Prefer the window the user is working in, so an edit
        // lands in the buffer they see.
        let preferred = window_project(window, cx).ok();
        preferred
            .into_iter()
            .chain(local_projects(cx))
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
        let has = |worktree: &&Entity<Worktree>, path: &RelPath| {
            worktree.read(cx).entry_for_path(path).is_some()
        };
        let has_folder = |worktree: &&Entity<Worktree>, path: &RelPath| {
            worktree
                .read(cx)
                .entry_for_path(path)
                .is_some_and(|entry| entry.is_dir())
        };
        // Refused as private before anything else, so the answer doesn't
        // tell whether, or in how many folders, a private file exists.
        if worktrees
            .iter()
            .any(|worktree| is_private(worktree.read(cx), &relative))
        {
            bail!("{path:?} is private (see the `private_files` setting)");
        }
        let mut existing = worktrees.iter().filter(|worktree| has(worktree, &relative));
        let found = match (existing.next(), existing.next()) {
            (Some(_), Some(_)) if ambiguous == Ambiguous::Refuse => bail!(
                "{path:?} is in more than one folder open in the window; use an absolute path"
            ),
            (Some(worktree), _) => Some(worktree),
            // A path that doesn't exist yet, for a file about to be created,
            // is placed by the nearest folder above it that does, as long as
            // only one open folder has it.
            (None, _) => {
                let mut found = None;
                for ancestor in relative.ancestors().skip(1) {
                    if ancestor.is_empty() {
                        break;
                    }
                    let mut matching = worktrees
                        .iter()
                        .filter(|worktree| has_folder(worktree, ancestor));
                    if let Some(worktree) = matching.next() {
                        if matching.next().is_some() {
                            bail!(
                                "{path:?} could be in more than one folder open in the \
                                 window; use an absolute path"
                            );
                        }
                        found = Some(worktree);
                        break;
                    }
                }
                found
            }
        };
        let worktree = match (found, worktrees.as_slice()) {
            (Some(worktree), _) => worktree.clone(),
            // Files in ignored folders aren't scanned, so with one folder
            // that's where it must be; with several it could be any.
            (None, [only]) => only.clone(),
            (None, []) => bail!("the window has no folders open"),
            (None, _) => bail!(
                "{path:?} isn't a file Lathe has scanned, and the window has several \
                 folders; use an absolute path"
            ),
        };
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
pub(super) struct RealFile {
    /// Canonical, and lowercased on case-insensitive disks, so two names
    /// for one file compare equal.
    pub(super) key: PathBuf,
    pub(super) path: PathBuf,
    pub(super) size: u64,
}

/// Why [`check_real_file`] refused a file.
pub(super) enum RealFileError {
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
pub(super) async fn check_real_file(
    fs: &Arc<dyn Fs>,
    worktree: &Entity<Worktree>,
    abs_path: &Path,
    folder: &Path,
    display: &str,
    cx: &mut AsyncApp,
) -> std::result::Result<RealFile, RealFileError> {
    let real_folder = fs
        .canonicalize(folder)
        .await
        .map_err(RealFileError::Refused)?;
    let Ok(real_path) = fs.canonicalize(abs_path).await else {
        // Nothing to follow. Still refuse a dangling symlink, or a path
        // whose folder leads elsewhere: an open buffer for either may hold
        // text from outside.
        if fs.read_link(abs_path).await.is_ok() {
            return Err(RealFileError::Refused(anyhow!(
                "{display} is a symlink to a file that's gone"
            )));
        }
        // Follow the nearest folder above it that still exists. A missing
        // step on the way can't be a working symlink, but it may be a
        // dangling one.
        let mut real_relative = None;
        for ancestor in abs_path.ancestors().skip(1) {
            if let Ok(real_ancestor) = fs.canonicalize(ancestor).await {
                real_relative = abs_path.strip_prefix(ancestor).ok().and_then(|rest| {
                    Some(real_ancestor.strip_prefix(&real_folder).ok()?.join(rest))
                });
                break;
            }
            if fs.read_link(ancestor).await.is_ok() {
                return Err(RealFileError::Refused(anyhow!(
                    "{display} is inside a symlink to a folder that's gone"
                )));
            }
        }
        let Some(real_relative) = real_relative else {
            return Err(RealFileError::Refused(anyhow!(
                "{display} is not inside its folder"
            )));
        };
        // Where it would be may still be private, if its folder is reached
        // through a symlink.
        let private = cx.update(|cx| {
            RelPath::new(&real_relative, PathStyle::local())
                .map_or(true, |relative| is_private(worktree.read(cx), &relative))
        });
        if private {
            return Err(RealFileError::Refused(anyhow!(
                "{display} is private (see the `private_files` setting)"
            )));
        }
        return Err(RealFileError::Missing(anyhow!("{display} does not exist")));
    };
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
    // Another name for the file could be private or outside the folder, and
    // nothing short of searching the whole disk finds it.
    let links = fs
        .hard_link_count(&real_path)
        .await
        .map_err(RealFileError::Refused)?;
    if links > 1 {
        return Err(RealFileError::Refused(anyhow!(
            "{display} has other names (hard links), so extensions can't use it"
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

pub(super) async fn check_on_disk(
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
