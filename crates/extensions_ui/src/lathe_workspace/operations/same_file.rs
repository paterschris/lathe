//! Whether two paths name the same file or folder on disk.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use fs::Fs;
use gpui::AsyncApp;

use super::super::paths::ResolvedFile;
use super::checks::real_location;

/// `path` in lower case on a case-insensitive disk, for comparing.
pub(super) fn folded(file: &ResolvedFile, path: PathBuf, cx: &mut AsyncApp) -> PathBuf {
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

/// Whether `source` and `target` name the same entry, the folders above them
/// resolved but not a symlink at the end. Returns `None` when they don't, or
/// whether the names differ when they do.
///
/// Names are compared ignoring letter case on a case-insensitive disk, and
/// what they lead to is compared too, since a disk can treat names that
/// differ in other ways as one, such as APFS with the two ways of writing
/// `é` in Unicode.
pub(super) async fn same_entry(
    fs: &Arc<dyn Fs>,
    source: &ResolvedFile,
    target: &ResolvedFile,
    cx: &mut AsyncApp,
) -> Result<Option<bool>> {
    let source_real = real_location(fs, &source.abs_path).await;
    let target_real = real_location(fs, &target.abs_path).await;
    if source_real == target_real {
        return Ok(Some(false));
    }
    if folded(source, source_real.clone(), cx) == folded(target, target_real.clone(), cx) {
        return Ok(Some(true));
    }
    // Metadata follows a symlink at the end, so two links to one file would
    // look the same: those are told apart by their names alone.
    let (Some(source_metadata), Some(target_metadata)) = (
        fs.metadata(&source.abs_path).await?,
        fs.metadata(&target.abs_path).await?,
    ) else {
        return Ok(None);
    };
    if source_metadata.is_symlink
        || target_metadata.is_symlink
        || source_metadata.inode != target_metadata.inode
    {
        return Ok(None);
    }
    // Inodes are only unique within one disk; the folders above them being
    // the same rules out two disks.
    let (Some(source_parent), Some(target_parent)) = (source_real.parent(), target_real.parent())
    else {
        return Ok(None);
    };
    let (Some(source_parent), Some(target_parent)) = (
        fs.metadata(source_parent).await?,
        fs.metadata(target_parent).await?,
    ) else {
        return Ok(None);
    };
    if source_parent.inode != target_parent.inode {
        return Ok(None);
    }
    // Two names in one folder for one file are hard links, not one entry.
    if !source_metadata.is_dir && fs.hard_link_count(&source_real).await? > 1 {
        bail!(
            "{} has other names (hard links), so extensions can't move it",
            source.location.abs_path
        );
    }
    Ok(Some(true))
}

/// Whether `source` is a symlink that leads to `target`, directly, through
/// other links, or to the same file under a name the disk treats as the same.
pub(super) async fn leads_to(
    fs: &Arc<dyn Fs>,
    source: &ResolvedFile,
    target: &ResolvedFile,
    cx: &mut AsyncApp,
) -> Result<bool> {
    if !fs.is_symlink(&source.abs_path).await? {
        return Ok(false);
    }
    if let (Some(source_metadata), Some(target_metadata)) = (
        fs.metadata(&source.abs_path).await?,
        fs.metadata(&target.abs_path).await?,
    ) && !target_metadata.is_symlink
        && source_metadata.inode == target_metadata.inode
    {
        return Ok(true);
    }
    let target_real = folded(target, real_location(fs, &target.abs_path).await, cx);
    let mut link = source.abs_path.clone();
    // As many links as the OS follows before giving up.
    for _ in 0..40 {
        let Ok(points_to) = fs.read_link(&link).await else {
            return Ok(false);
        };
        let points_to = match link.parent() {
            Some(parent) => parent.join(points_to),
            None => points_to,
        };
        if folded(target, real_location(fs, &points_to).await, cx) == target_real {
            return Ok(true);
        }
        link = points_to;
    }
    Ok(false)
}
