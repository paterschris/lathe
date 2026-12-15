//! Creating, copying, moving and deleting files and folders.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use extension_host::wasm_host::lathe::{LatheFileLocation, LatheFileOperation};
use fs::{CopyOptions, CreateOptions, Fs, RemoveOptions};
use futures::StreamExt as _;
use gpui::{AnyWindowHandle, AsyncApp, Entity, Task};
use postage::prelude::Stream as _;
use project::{Entry, Project, Worktree};
use util::paths::PathStyle;
use util::rel_path::RelPath;
use worktree::CreatedEntry;

use super::paths::{
    RealFileError, ResolvedFile, check_on_disk, is_private, local_projects, resolve,
};

pub fn file_operation(
    operation: LatheFileOperation,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Task<Result<Option<LatheFileLocation>>> {
    cx.spawn(async move |cx| match operation {
        LatheFileOperation::CreateFile {
            path,
            text,
            overwrite,
        } => create_file(&path, text, overwrite, window, cx)
            .await
            .map(Some),
        LatheFileOperation::CreateFolder { path } => {
            create_folder(&path, window, cx).await.map(Some)
        }
        LatheFileOperation::CopyFile {
            source,
            target,
            overwrite,
        } => copy_file(&source, &target, overwrite, window, cx)
            .await
            .map(Some),
        LatheFileOperation::Rename {
            source,
            target,
            overwrite,
        } => rename(&source, &target, overwrite, window, cx)
            .await
            .map(Some),
        LatheFileOperation::Delete { path, permanently } => {
            delete(&path, permanently, window, cx).await.map(|()| None)
        }
    })
}

/// What is at a path something is about to be created at.
enum Target {
    Free,
    /// A file, or a symlink to one inside the folder.
    File,
    Folder,
}

async fn create_file(
    path: &str,
    text: String,
    overwrite: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<LatheFileLocation> {
    let file = resolve_writable(path, window, cx).await?;
    let fs = fs_of(&file.project, cx);
    match check_target(&fs, &file, cx).await? {
        Target::Folder => bail!("{} is a folder", file.location.abs_path),
        Target::File => {
            check_replaceable(&fs, &file, overwrite, cx).await?;
            fs.write(&file.abs_path, text.as_bytes())
                .await
                .with_context(|| format!("writing {}", file.location.abs_path))?;
        }
        Target::Free => {
            create_parent(&fs, &file.abs_path).await?;
            // Claims the name, so a file that appeared since the check isn't
            // overwritten.
            fs.create_file(
                &file.abs_path,
                CreateOptions {
                    overwrite: false,
                    ignore_if_exists: false,
                },
            )
            .await
            .with_context(|| format!("creating {}", file.location.abs_path))?;
            fs.write(&file.abs_path, text.as_bytes())
                .await
                .with_context(|| format!("writing {}", file.location.abs_path))?;
        }
    }
    refresh(&file, cx).await?;
    Ok(file.location)
}

async fn create_folder(
    path: &str,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<LatheFileLocation> {
    let folder = resolve_writable(path, window, cx).await?;
    let fs = fs_of(&folder.project, cx);
    match check_target(&fs, &folder, cx).await? {
        Target::Folder => return Ok(folder.location),
        Target::File => bail!("{} is a file", folder.location.abs_path),
        Target::Free => {}
    }
    let created = folder
        .project
        .update(cx, |project, cx| {
            project.create_entry(folder.project_path.clone(), true, cx)
        })
        .await
        .with_context(|| format!("creating {}", folder.location.abs_path))?;
    if let CreatedEntry::Excluded { .. } = created {
        bail!(
            "{} isn't scanned by Lathe (see the `file_scan_exclusions` setting)",
            folder.location.abs_path
        );
    }
    Ok(folder.location)
}

async fn copy_file(
    source: &str,
    target: &str,
    overwrite: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<LatheFileLocation> {
    let source = resolve_writable(source, window, cx).await?;
    let target = resolve_writable(target, window, cx).await?;
    check_same_window(&source, &target)?;
    let fs = fs_of(&source.project, cx);
    let real_source = check_on_disk(&fs, &source, cx)
        .await
        .map_err(anyhow::Error::from)?;
    match check_target(&fs, &target, cx).await? {
        Target::Folder => bail!("{} is a folder", target.location.abs_path),
        Target::File => {
            let real_target = check_on_disk(&fs, &target, cx)
                .await
                .map_err(anyhow::Error::from)?;
            if real_target.key == real_source.key {
                bail!("{} is the file being copied", target.location.abs_path);
            }
            check_replaceable(&fs, &target, overwrite, cx).await?;
        }
        Target::Free => create_parent(&fs, &target.abs_path).await?,
    }
    // The real source, so a symlink swapped in since the check isn't
    // followed somewhere else.
    fs.copy_file(
        &real_source.path,
        &target.abs_path,
        CopyOptions {
            overwrite,
            ignore_if_exists: false,
        },
    )
    .await
    .with_context(|| format!("copying to {}", target.location.abs_path))?;
    refresh(&target, cx).await?;
    Ok(target.location)
}

async fn rename(
    source: &str,
    target: &str,
    overwrite: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<LatheFileLocation> {
    let source = resolve_writable(source, window, cx).await?;
    let target = resolve_writable(target, window, cx).await?;
    check_same_window(&source, &target)?;
    let fs = fs_of(&source.project, cx);
    let source_is_folder = check_removable(&fs, &source, Removal::Move(&target), cx).await?;
    let entry = entry_for(&source, cx).await?;
    // The same entry under another name: only a change of letter case on a
    // case-insensitive disk is a move. Anything else would replace, and so
    // trash, the source itself.
    let case_only = match same_entry(&fs, &source, &target, cx).await {
        Some(true) => true,
        Some(false) => bail!("{} is already there", target.location.abs_path),
        None => false,
    };
    if source_is_folder && !case_only {
        let real_source = folded(&source, real_location(&fs, &source.abs_path).await, cx);
        let real_target = folded(&target, real_path_for(&fs, &target.abs_path).await, cx);
        if real_target.starts_with(&real_source) {
            bail!(
                "{} is inside {}, which can't be moved into itself",
                target.location.abs_path,
                source.location.abs_path
            );
        }
    }
    if !case_only {
        match check_target(&fs, &target, cx).await? {
            Target::Folder => bail!("{} is a folder", target.location.abs_path),
            Target::File => {
                check_unsaved_replaceable(&fs, &target, overwrite, cx).await?;
                if source_is_folder {
                    bail!(
                        "{} is a file, and a folder can't replace it",
                        target.location.abs_path
                    );
                }
                let replaced = entry_for(&target, cx).await?;
                target
                    .project
                    .update(cx, |project, cx| project.trash_entry(replaced.id, cx))
                    .with_context(|| format!("{} is gone", target.location.abs_path))?
                    .await
                    .with_context(|| format!("moving {} to the trash", target.location.abs_path))?;
            }
            Target::Free => {}
        }
    }
    let moved = source
        .project
        .update(cx, |project, cx| {
            project.rename_entry(entry.id, target.project_path.clone(), cx)
        })
        .await
        .with_context(|| {
            format!(
                "moving {} to {}",
                source.location.abs_path, target.location.abs_path
            )
        })?;
    if let CreatedEntry::Excluded { .. } = moved {
        log::warn!(
            "{} was moved where Lathe doesn't scan it",
            target.location.abs_path
        );
    }
    Ok(target.location)
}

/// `path` in lower case on a case-insensitive disk, for comparing.
fn folded(file: &ResolvedFile, path: PathBuf, cx: &mut AsyncApp) -> PathBuf {
    let case_sensitive = cx.update(|cx| {
        file.worktree
            .read(cx)
            .as_local()
            .is_none_or(|local| local.fs_is_case_sensitive())
    });
    if case_sensitive {
        path
    } else {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    }
}

/// Whether `source` and `target` name the same entry: with the folders above
/// them resolved but not a symlink at the end, and ignoring letter case on a
/// case-insensitive disk. Returns `None` when they don't, or whether the
/// names differ (only in letter case) when they do.
async fn same_entry(
    fs: &Arc<dyn Fs>,
    source: &ResolvedFile,
    target: &ResolvedFile,
    cx: &mut AsyncApp,
) -> Option<bool> {
    let case_sensitive = cx.update(|cx| {
        source
            .worktree
            .read(cx)
            .as_local()
            .is_none_or(|local| local.fs_is_case_sensitive())
    });
    let source_real = real_location(fs, &source.abs_path).await;
    let target_real = real_location(fs, &target.abs_path).await;
    let fold = |path: &Path| path.to_string_lossy().to_lowercase();
    let same = if case_sensitive {
        source_real == target_real
    } else {
        fold(&source_real) == fold(&target_real)
    };
    same.then(|| source_real != target_real)
}

async fn delete(
    path: &str,
    permanently: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let file = resolve_writable(path, window, cx).await?;
    let fs = fs_of(&file.project, cx);
    check_removable(&fs, &file, Removal::Delete { permanently }, cx).await?;
    // Only the path the extension asked for is named: the file with the
    // changes, inside a symlinked folder or under another name, may be
    // private.
    if has_unsaved_changes(&fs, &file, cx).await {
        bail!(
            "{} has unsaved changes, or holds a file that does",
            file.location.abs_path
        );
    }
    let name = &file.location.abs_path;
    // The worktree treats a symlink to a folder as the folder, so remove the
    // link itself here.
    if fs.is_symlink(&file.abs_path).await? {
        if permanently {
            fs.remove_file(&file.abs_path, RemoveOptions::default())
                .await
                .with_context(|| format!("deleting {name}"))?;
        } else {
            fs.trash(&file.abs_path, RemoveOptions::default())
                .await
                .with_context(|| format!("moving {name} to the trash"))?;
        }
        let refreshed = file.worktree.update(cx, |worktree, _| {
            worktree
                .as_local()
                .map(|local| local.refresh_entries_for_paths(vec![file.project_path.path.clone()]))
        });
        if let Some(mut refreshed) = refreshed {
            refreshed.recv().await;
        }
        return Ok(());
    }
    let entry = entry_for(&file, cx).await?;
    if permanently {
        file.project
            .update(cx, |project, cx| project.delete_entry(entry.id, cx))
            .with_context(|| format!("{name} is gone"))?
            .await
            .with_context(|| format!("deleting {name}"))?;
    } else {
        file.project
            .update(cx, |project, cx| project.trash_entry(entry.id, cx))
            .with_context(|| format!("{name} is gone"))?
            .await
            .with_context(|| format!("moving {name} to the trash"))?;
    }
    Ok(())
}

/// Resolves a path to change, refusing ones Lathe doesn't scan, whose
/// changes nobody would see and which hold things like git's hooks. The
/// check is on the path as given and where it really leads, ignoring letter
/// case on a case-insensitive disk, so a symlinked folder or `.GIT` isn't a
/// way in.
async fn resolve_writable(
    path: &str,
    window: Option<AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<ResolvedFile> {
    let file = cx.update(|cx| resolve(path, window, cx))?;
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

/// Whether Lathe doesn't scan `path` (the `file_scan_exclusions` setting).
/// The setting's patterns match letter case exactly, so on a
/// case-insensitive disk the path in lower case is tried too, or `.GIT`
/// would get past `**/.git`.
pub(super) fn is_excluded(worktree: &Worktree, path: &RelPath) -> bool {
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
async fn real_path_for(fs: &Arc<dyn Fs>, path: &Path) -> PathBuf {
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

fn fs_of(project: &Entity<Project>, cx: &mut AsyncApp) -> Arc<dyn Fs> {
    cx.update(|cx| project.read(cx).fs().clone())
}

fn check_same_window(source: &ResolvedFile, target: &ResolvedFile) -> Result<()> {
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
async fn check_target(fs: &Arc<dyn Fs>, file: &ResolvedFile, cx: &mut AsyncApp) -> Result<Target> {
    // Following a symlink at the end can lead back inside from a folder
    // that's outside, and it's the entry in that folder that would be
    // replaced, so the folder above must be inside on its own. One that
    // doesn't exist yet is checked through its nearest existing folder.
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
async fn check_real_folder(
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
async fn check_replaceable(
    fs: &Arc<dyn Fs>,
    file: &ResolvedFile,
    overwrite: bool,
    cx: &mut AsyncApp,
) -> Result<()> {
    check_unsaved_replaceable(fs, file, overwrite, cx).await?;
    if fs.is_symlink(&file.abs_path).await.unwrap_or(false) {
        bail!(
            "{} is a symlink; delete it first to put a file there",
            file.location.abs_path
        );
    }
    Ok(())
}

/// A file is at `file`'s path, about to be replaced: only allowed with
/// `overwrite`, and not over unsaved changes.
async fn check_unsaved_replaceable(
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
enum Removal<'a> {
    Move(&'a ResolvedFile),
    Delete { permanently: bool },
}

/// Checks that what's at `file`'s path, itself rather than what a symlink
/// there points to, may be moved or deleted: it exists, the folders above
/// it really are inside its open folder, and nothing in it is private.
/// Returns whether it's a folder.
async fn check_removable(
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

/// Refuses a folder holding a private file at any depth: moving one could
/// make it not private, and deleting one isn't the extension's call. Also
/// refuses moving a folder when that changes whether Lathe scans something
/// in it, which would let the extension reach it after, and deleting one
/// for good when it holds a folder Lathe doesn't scan, such as a nested
/// repository's `.git`. Symlinks inside aren't followed.
async fn check_folder_contents(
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
    while let Some((folder, relative)) = folders.pop() {
        let mut children = fs.read_dir(&folder).await?;
        let mut names = Vec::new();
        while let Some(child) = children.next().await {
            let child = child?;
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
async fn has_unsaved_changes(fs: &Arc<dyn Fs>, file: &ResolvedFile, cx: &mut AsyncApp) -> bool {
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
async fn real_location(fs: &Arc<dyn Fs>, path: &Path) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    match fs.canonicalize(parent).await {
        Ok(parent) => parent.join(name),
        Err(_) => path.to_path_buf(),
    }
}

/// The worktree's entry for `file`, scanning it first if it's in a folder
/// Lathe hasn't scanned yet, such as an ignored one.
async fn entry_for(file: &ResolvedFile, cx: &mut AsyncApp) -> Result<Entry> {
    let found = cx.update(|cx| {
        file.worktree
            .read(cx)
            .entry_for_path(&file.project_path.path)
            .cloned()
    });
    if let Some(entry) = found {
        return Ok(entry);
    }
    let refresh = file.worktree.update(cx, |worktree, cx| {
        worktree
            .as_local()
            .map(|local| local.refresh_entry(file.project_path.path.clone(), None, cx))
    });
    refresh
        .context("files in remote projects aren't available to extensions yet")?
        .await?
        .with_context(|| {
            format!(
                "{} isn't scanned by Lathe (see the `file_scan_exclusions` setting)",
                file.location.abs_path
            )
        })
}

/// Has the worktree pick up a file just written, so it shows in the project
/// panel and tabs straight away.
async fn refresh(file: &ResolvedFile, cx: &mut AsyncApp) -> Result<()> {
    let refresh = file.worktree.update(cx, |worktree, cx| {
        worktree
            .as_local()
            .map(|local| local.refresh_entry(file.project_path.path.clone(), None, cx))
    });
    refresh
        .context("files in remote projects aren't available to extensions yet")?
        .await?
        .with_context(|| format!("{} isn't scanned by Lathe", file.location.abs_path))?;
    Ok(())
}

async fn create_parent(fs: &Arc<dyn Fs>, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs.create_dir(parent)
            .await
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    Ok(())
}
