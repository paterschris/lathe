use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use fs::Fs;
use futures::StreamExt as _;
use gpui::{AnyWindowHandle, AsyncApp, Entity};
use project::{Project, Worktree};
use util::paths::PathStyle;
use util::rel_path::RelPath;

use super::super::paths::{
    Ambiguous, RealFileError, ResolvedFile, check_on_disk, is_private, local_projects, resolve,
};

/// What is at a path something is about to be created at.
pub(super) enum Target {
    Free,
    /// A file, or a symlink to one inside the folder.
    File,
    Folder,
}

/// Resolves a path to change, refusing ones Lathe doesn't scan, whose
/// changes nobody would see and which hold things like git's hooks. The
/// check is on the path as given and where it really leads, ignoring letter
/// case on a case-insensitive disk, so a symlinked folder or `.GIT` isn't a
/// way in.
pub(super) async fn resolve_writable(
    path: &str,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<ResolvedFile> {
    let file = cx.update(|cx| resolve(path, Ambiguous::Refuse, window, cx))?;
    let fs = fs_of(&file.project, cx);
    let real_folder = fs.canonicalize(&file.folder).await?;
    let real_relative = real_path_for(&fs, &file.abs_path)
        .await
        .strip_prefix(&real_folder)
        .ok()
        .and_then(|relative| RelPath::new(relative, PathStyle::local()).ok())
        .map(|relative| relative.into_arc());
    let excluded = cx.update(|cx| {
        let worktree = file.worktree.read(cx);
        std::iter::once(file.project_path.path.clone())
            .chain(real_relative)
            .any(|path| is_excluded(worktree, &path))
    });
    if excluded {
        bail!(
            "{} isn't scanned by Lathe (see the `file_scan_exclusions` setting)",
            file.location.abs_path
        );
    }
    Ok(file)
}

/// Refuses `real_path`, where `file` really leads once every symlink is
/// followed, if Lathe doesn't scan it: a symlink to a file in `.git` mustn't
/// be a way to copy it.
pub(super) async fn check_real_not_excluded(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    real_path: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let real_folder = fs.canonicalize(&file.folder).await?;
    let relative = real_path
        .strip_prefix(&real_folder)
        .ok()
        .and_then(|relative| RelPath::new(relative, PathStyle::local()).ok());
    let excluded = cx.update(|cx| {
        relative.map_or(true, |relative| {
            is_excluded(file.worktree.read(cx), &relative)
        })
    });
    if excluded {
        bail!(
            "{} isn't scanned by Lathe (see the `file_scan_exclusions` setting)",
            file.location.abs_path
        );
    }
    Ok(())
}

/// Whether Lathe doesn't scan `path` (the `file_scan_exclusions` setting).
/// The setting's patterns match letter case exactly, so on a
/// case-insensitive disk the path in lower case is tried too, or `.GIT`
/// would get past `**/.git`.
pub(in super::super) fn is_excluded(worktree: &Worktree, path: &RelPath) -> bool {
    let Some(local) = worktree.as_local() else {
        return true;
    };
    let settings = local.settings();
    settings.is_path_excluded(path)
        || (!local.fs_is_case_sensitive()
            && RelPath::new(
                Path::new(&path.as_unix_str().to_lowercase()),
                PathStyle::Unix,
            )
            .is_ok_and(|lower| settings.is_path_excluded(&lower)))
}

/// Where `path` really is with the folders above it resolved, including
/// ones that don't exist yet, but not a symlink at the end of it.
pub(super) async fn real_path_for(fs: &Arc<dyn Fs>, path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path.parent();
    if let Some(name) = path.file_name() {
        rest.push(name);
    }
    while let Some(folder) = existing {
        if let Ok(real) = fs.canonicalize(folder).await {
            return rest.iter().rev().fold(real, |real, name| real.join(name));
        }
        if let Some(name) = folder.file_name() {
            rest.push(name);
        }
        existing = folder.parent();
    }
    path.to_path_buf()
}

pub(super) fn fs_of(project: &Entity<Project>, cx: &mut AsyncApp) -> Arc<dyn Fs> {
    cx.update(|cx| project.read(cx).fs().clone())
}

pub(super) fn check_same_window(source: &ResolvedFile, target: &ResolvedFile) -> Result<()> {
    if source.project != target.project {
        bail!(
            "{} and {} are in different Lathe windows",
            source.location.abs_path,
            target.location.abs_path
        );
    }
    Ok(())
}

/// What's at `file`'s path, checking that a folder there is inside its open
/// folder, and that the path doesn't lead outside it or to a private file.
pub(super) async fn check_target(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    cx: &mut AsyncApp,
) -> Result<Target> {
    // Following a symlink at the end can lead back inside from a folder
    // that's outside, and it's the entry in that folder that would be
    // replaced, so the folder above must be inside on its own. One that
    // doesn't exist yet is checked by `check_on_disk` below, through its
    // nearest existing folder.
    if let Some(parent) = file.abs_path.parent()
        && fs.metadata(parent).await?.is_some()
    {
        check_real_folder(fs, file, parent, cx).await?;
    }
    let metadata = fs.metadata(&file.abs_path).await?;
    if metadata.as_ref().is_some_and(|metadata| metadata.is_dir) {
        check_real_folder(fs, file, &file.abs_path, cx).await?;
        return Ok(Target::Folder);
    }
    match check_on_disk(fs, file, cx).await {
        Ok(_) => Ok(Target::File),
        Err(RealFileError::Missing(_)) => Ok(Target::Free),
        Err(RealFileError::Refused(error)) => Err(error),
    }
}

/// Checks that `path`, a folder, really is inside `file`'s open folder and
/// isn't private once symlinks are followed.
pub(super) async fn check_real_folder(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let real_folder = fs.canonicalize(&file.folder).await?;
    let real_path = fs.canonicalize(path).await?;
    let relative = real_path
        .strip_prefix(&real_folder)
        .map_err(|_| anyhow!("{} leads outside its folder", file.location.abs_path))?;
    let private = cx.update(|cx| {
        RelPath::new(relative, PathStyle::local()).map_or(true, |relative| {
            is_private(file.worktree.read(cx), &relative)
        })
    });
    if private {
        bail!(
            "{} is private (see the `private_files` setting)",
            file.location.abs_path
        );
    }
    Ok(())
}

/// A file is at `file`'s path, about to be written over: as for
/// [`check_unsaved_replaceable`], and not through a symlink, whose target's
/// unsaved changes would go unnoticed.
pub(super) async fn check_replaceable(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    overwrite: bool,
    cx: &mut AsyncApp,
) -> Result<()> {
    check_unsaved_replaceable(fs, file, overwrite, cx).await?;
    if fs.is_symlink(&file.abs_path).await? {
        bail!(
            "{} is a symlink; delete it first to put a file there",
            file.location.abs_path
        );
    }
    Ok(())
}

/// A file is at `file`'s path, about to be replaced: only allowed with
/// `overwrite`, and not over unsaved changes.
pub(super) async fn check_unsaved_replaceable(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    overwrite: bool,
    cx: &mut AsyncApp,
) -> Result<()> {
    if !overwrite {
        bail!(
            "{} already exists; pass `overwrite` to replace it",
            file.location.abs_path
        );
    }
    if has_unsaved_changes(fs, file, cx).await {
        bail!("{} has unsaved changes", file.location.abs_path);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Removal<'a> {
    Move(&'a ResolvedFile),
    Delete { permanently: bool },
}

/// Checks that what's at `file`'s path, itself rather than what a symlink
/// there points to, may be moved or deleted: it exists, the folders above
/// it really are inside its open folder, and nothing in it is private.
/// Returns whether it's a folder.
pub(super) async fn check_removable(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    removal: Removal<'_>,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let name = &file.location.abs_path;
    let parent = file
        .abs_path
        .parent()
        .with_context(|| format!("{name} has no folder above it"))?;
    // A path through a symlinked folder that leads elsewhere would move or
    // delete something outside.
    check_real_folder(fs, file, parent, cx).await?;
    let file_name = file
        .abs_path
        .file_name()
        .with_context(|| format!("{name} has no name"))?;
    let real_parent = fs.canonicalize(parent).await?;
    let real_folder = fs.canonicalize(&file.folder).await?;
    let real_relative = real_parent
        .join(file_name)
        .strip_prefix(&real_folder)
        .map(Path::to_path_buf)
        .map_err(|_| anyhow!("{name} leads outside its folder"))?;
    let private = cx.update(|cx| {
        RelPath::new(&real_relative, PathStyle::local()).map_or(true, |relative| {
            is_private(file.worktree.read(cx), &relative)
        })
    });
    if private {
        bail!("{name} is private (see the `private_files` setting)");
    }
    let metadata = fs
        .metadata(&file.abs_path)
        .await?
        .with_context(|| format!("{name} does not exist"))?;
    let is_folder = metadata.is_dir && !metadata.is_symlink;
    if is_folder {
        let moved_to = match removal {
            Removal::Move(target) => {
                let real_target_folder = fs.canonicalize(&target.folder).await?;
                real_path_for(fs, &target.abs_path)
                    .await
                    .strip_prefix(&real_target_folder)
                    .map(|relative| (target, relative.to_path_buf()))
                    .ok()
            }
            Removal::Delete { .. } => None,
        };
        let permanently = matches!(removal, Removal::Delete { permanently: true });
        check_folder_contents(
            fs,
            file,
            &real_parent.join(file_name),
            &real_relative,
            moved_to,
            permanently,
            cx,
        )
        .await?;
    }
    Ok(is_folder)
}

/// The most entries [`check_folder_contents`] looks at. Each is read from
/// disk, so a folder like `node_modules` could keep the extension waiting
/// for minutes.
pub(in super::super) const MAX_CHECKED_ENTRIES: usize = if cfg!(test) { 100 } else { 50_000 };

/// Refuses a folder holding a private file at any depth: moving one could
/// make it not private, and deleting one isn't the extension's call. Also
/// refuses moving a folder when that changes whether Lathe scans something
/// in it, which would let the extension reach it after, and deleting one
/// for good when it holds a folder Lathe doesn't scan, such as a nested
/// repository's `.git`. Symlinks inside aren't followed. A folder holding
/// more than [`MAX_CHECKED_ENTRIES`] is refused, since it can't be checked
/// in reasonable time.
pub(super) async fn check_folder_contents(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    real_path: &Path,
    real_relative: &Path,
    moved_to: Option<(&ResolvedFile, PathBuf)>,
    permanently: bool,
    cx: &mut AsyncApp,
) -> Result<()> {
    let excluded = |worktree: &Worktree, path: &Path| {
        RelPath::new(path, PathStyle::local()).map_or(true, |path| is_excluded(worktree, &path))
    };
    let mut folders: Vec<(PathBuf, PathBuf)> =
        vec![(real_path.to_path_buf(), real_relative.to_path_buf())];
    let mut checked = 0;
    while let Some((folder, relative)) = folders.pop() {
        let mut children = fs.read_dir(&folder).await?;
        let mut names = Vec::new();
        while let Some(child) = children.next().await {
            let child = child?;
            checked += 1;
            if checked > MAX_CHECKED_ENTRIES {
                bail!(
                    "{} holds more than {MAX_CHECKED_ENTRIES} files and folders, too many to \
                     check before moving or deleting it",
                    file.location.abs_path
                );
            }
            let Some(name) = child.file_name() else {
                continue;
            };
            let child_relative = relative.join(name);
            let metadata = fs.metadata(&child).await?;
            let is_folder =
                metadata.is_some_and(|metadata| metadata.is_dir && !metadata.is_symlink);
            if is_folder {
                folders.push((child.clone(), child_relative.clone()));
            }
            names.push((child_relative, is_folder));
        }
        let refusal = cx.update(|cx| {
            let worktree = file.worktree.read(cx);
            for (name, is_folder) in &names {
                let private = RelPath::new(name, PathStyle::local())
                    .map_or(true, |relative| is_private(worktree, &relative));
                // Without naming it: extensions don't get to learn private names.
                if private {
                    return Some(format!(
                        "{} holds private files (see the `private_files` setting)",
                        file.location.abs_path
                    ));
                }
                let was_excluded = excluded(worktree, name);
                if let Some((target, target_relative)) = &moved_to {
                    let moved_name = name
                        .strip_prefix(real_relative)
                        .map(|inside| target_relative.join(inside));
                    let now_excluded =
                        moved_name.map_or(true, |moved| excluded(target.worktree.read(cx), &moved));
                    if was_excluded != now_excluded {
                        return Some(format!(
                            "{} holds files that moving it would change whether Lathe scans \
                             (see the `file_scan_exclusions` setting)",
                            file.location.abs_path
                        ));
                    }
                }
                if permanently && *is_folder && was_excluded {
                    return Some(format!(
                        "{} holds a folder Lathe doesn't scan, such as a repository's `.git`; \
                         move it to the trash instead",
                        file.location.abs_path
                    ));
                }
            }
            None
        });
        if let Some(refusal) = refusal {
            bail!(refusal);
        }
    }
    Ok(())
}

/// Whether an open file at `file`'s path, or under it if it's a folder, has
/// unsaved changes or changed on disk while open. Compares where things
/// really are, so a symlinked folder or another letter case on a
/// case-insensitive disk doesn't hide one.
pub(super) async fn has_unsaved_changes(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    cx: &mut AsyncApp,
) -> bool {
    let (unsaved, case_sensitive) = cx.update(|cx| {
        // The same folder open in another window has buffers of its own.
        let mut projects = local_projects(cx);
        if !projects.contains(&file.project) {
            projects.push(file.project.clone());
        }
        let unsaved = projects
            .iter()
            .flat_map(|project| {
                let project = project.read(cx);
                project
                    .buffer_store()
                    .read(cx)
                    .buffers()
                    .filter_map(|buffer| {
                        let buffer = buffer.read(cx);
                        if !buffer.is_dirty() && !buffer.has_conflict() {
                            return None;
                        }
                        let buffer_file = buffer.file()?;
                        let worktree = project.worktree_for_id(buffer_file.worktree_id(cx), cx)?;
                        let abs_path = worktree.read(cx).absolutize(buffer_file.path());
                        let literal = abs_path.starts_with(&file.abs_path);
                        Some((abs_path, literal))
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let case_sensitive = file
            .worktree
            .read(cx)
            .as_local()
            .is_none_or(|local| local.fs_is_case_sensitive());
        (unsaved, case_sensitive)
    });
    if unsaved.is_empty() {
        return false;
    }
    let key = |path: PathBuf| {
        if case_sensitive {
            path
        } else {
            PathBuf::from(path.to_string_lossy().to_lowercase())
        }
    };
    let target = key(real_location(fs, &file.abs_path).await);
    for (path, literal) in unsaved {
        let real = match fs.canonicalize(&path).await {
            Ok(real) => key(real),
            Err(_) => key(real_location(fs, &path).await),
        };
        if literal || real.starts_with(&target) {
            return true;
        }
    }
    false
}

/// Where `path` really is with the folders above it resolved, but not a
/// symlink at the end of it.
pub(super) async fn real_location(fs: &Arc<dyn Fs>, path: &Path) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    match fs.canonicalize(parent).await {
        Ok(parent) => parent.join(name),
        Err(_) => path.to_path_buf(),
    }
}
