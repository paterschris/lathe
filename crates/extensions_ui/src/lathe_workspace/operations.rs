mod checks;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use extension_host::wasm_host::lathe::{LatheFileLocation, LatheFileOperation};
use fs::{CopyOptions, CreateOptions, Fs, RemoveOptions};
use gpui::{AnyWindowHandle, AsyncApp, Task};
use postage::prelude::Stream as _;
use project::Entry;
use worktree::CreatedEntry;

use super::paths::{ResolvedFile, check_on_disk};
#[cfg(test)]
pub(super) use checks::is_excluded;
use checks::{
    Removal, Target, check_removable, check_replaceable, check_same_window, check_target,
    check_unsaved_replaceable, fs_of, has_unsaved_changes, real_location, real_path_for,
    resolve_writable,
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
