//! Copying, cloning and merging folders and files from Zed's data.

use super::*;

pub(super) fn copy_config(roots: &Roots, report: &mut ImportReport) -> Result<()> {
    if !roots.legacy_config.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(&roots.config)
        .with_context(|| format!("creating {}", roots.config.display()))?;
    merge_directory(&roots.legacy_config, &roots.config)?;
    expire_unreachable_ai_accounts(&roots.config.join("ai_accounts.json"), report)
}

/// Copies files from `source` that don't exist yet in `destination`, one file
/// at a time, so a crash never leaves a half-written settings file.
fn merge_directory(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source).with_context(|| format!("reading {}", source.display()))? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if is_temporary(&source_path) {
            continue;
        }
        let file_type = entry.file_type()?;
        // An existing real directory is merged into rather than skipped, so a
        // folder a failed attempt only partly copied gets finished.
        let destination_is_directory = destination_path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir());
        if file_type.is_dir() && destination_is_directory {
            merge_directory(&source_path, &destination_path)?;
            continue;
        }
        if destination_path.symlink_metadata().is_ok() {
            continue;
        }
        if file_type.is_symlink() {
            copy_symlink(&source_path, &destination_path)?;
        } else if file_type.is_dir() {
            fs::create_dir_all(&destination_path)?;
            merge_directory(&source_path, &destination_path)?;
        } else {
            let temporary = temporary_path(&destination_path);
            fs::copy(&source_path, &temporary)
                .with_context(|| format!("copying {}", source_path.display()))?;
            fs::rename(&temporary, &destination_path)?;
        }
    }
    Ok(())
}

/// Accounts are carried over by reference: `ai_accounts.json` keeps pointing at
/// each account's existing directory. If that directory is gone, its sign-in is
/// too, so flag just that account instead of leaving it looking signed in.
pub(super) fn expire_unreachable_ai_accounts(
    index_path: &Path,
    report: &mut ImportReport,
) -> Result<()> {
    let contents = match fs::read(index_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut index: serde_json::Value = serde_json::from_slice(&contents)?;
    let Some(accounts) = index
        .get_mut("accounts")
        .and_then(|accounts| accounts.as_array_mut())
    else {
        return Ok(());
    };

    let mut changed = false;
    for account in accounts {
        let is_authenticated =
            account.get("state").and_then(|state| state.as_str()) == Some("authenticated");
        let directory_exists = account
            .get("config_dir")
            .and_then(|directory| directory.as_str())
            .is_some_and(|directory| Path::new(directory).is_dir());
        if is_authenticated && !directory_exists {
            if let Some(name) = account.get("display_name").and_then(|name| name.as_str()) {
                report.accounts_needing_sign_in.push(name.to_string());
            }
            account["state"] = serde_json::Value::from("expired");
            changed = true;
        }
    }

    if changed {
        write_atomically(index_path, &serde_json::to_vec_pretty(&index)?)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyMode {
    Always,
    OnlyIfFree,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Copied {
    Yes,
    NothingToCopy,
    SkippedNotFree,
}

/// Copies a file or directory into place via a temporary name, so the
/// destination either has the whole entry or nothing.
pub(super) fn copy_entry(source: &Path, destination: &Path, mode: CopyMode) -> Result<Copied> {
    let Ok(metadata) = source.symlink_metadata() else {
        return Ok(Copied::NothingToCopy);
    };
    if destination.symlink_metadata().is_ok() {
        return Ok(Copied::NothingToCopy);
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(destination);
    remove_if_exists(&temporary)?;

    let copied = if clone_tree(source, &temporary)? {
        Copied::Yes
    } else if mode == CopyMode::OnlyIfFree {
        remove_if_exists(&temporary)?;
        return Ok(Copied::SkippedNotFree);
    } else {
        if metadata.is_dir() {
            copy_tree(source, &temporary)?;
        } else {
            fs::copy(source, &temporary)
                .with_context(|| format!("copying {}", source.display()))?;
        }
        Copied::Yes
    };
    fs::rename(&temporary, destination)
        .with_context(|| format!("moving {} into place", destination.display()))?;
    Ok(copied)
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source).with_context(|| format!("reading {}", source.display()))? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            copy_symlink(&source_path, &destination_path)?;
        } else if file_type.is_dir() {
            copy_tree(&source_path, &destination_path)?;
        } else {
            fs::copy(&source_path, &destination_path)
                .with_context(|| format!("copying {}", source_path.display()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(source: &Path, destination: &Path) -> Result<()> {
    std::os::unix::fs::symlink(fs::read_link(source)?, destination)?;
    Ok(())
}

#[cfg(not(unix))]
fn copy_symlink(source: &Path, destination: &Path) -> Result<()> {
    if source.is_dir() {
        copy_tree(source, destination)
    } else {
        fs::copy(source, destination)?;
        Ok(())
    }
}

/// Copy-on-write clone of a whole tree. Returns false if the filesystem can't
/// clone, leaving nothing at `destination`.
#[cfg(target_os = "macos")]
fn clone_tree(source: &Path, destination: &Path) -> Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _};

    // From <sys/clonefile.h>; not exported by the libc crate.
    const CLONE_NOFOLLOW: u32 = 0x0001;

    let source_path = CString::new(source.as_os_str().as_bytes())?;
    let destination_path = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: both arguments are valid NUL-terminated paths. clonefile copies a
    // directory hierarchy as if each item were cloned individually.
    let result = unsafe {
        libc::clonefile(
            source_path.as_ptr(),
            destination_path.as_ptr(),
            CLONE_NOFOLLOW,
        )
    };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOTSUP) | Some(libc::EXDEV) => {
            remove_if_exists(destination)?;
            Ok(false)
        }
        _ => Err(anyhow!(error).context(format!("cloning {}", source.display()))),
    }
}

#[cfg(target_os = "linux")]
fn clone_tree(source: &Path, destination: &Path) -> Result<bool> {
    fn clone_recursively(source: &Path, destination: &Path) -> Result<bool> {
        use std::os::unix::io::AsRawFd as _;

        let metadata = source.symlink_metadata()?;
        if metadata.is_symlink() {
            copy_symlink(source, destination)?;
            return Ok(true);
        }
        if metadata.is_dir() {
            fs::create_dir_all(destination)?;
            fs::set_permissions(destination, metadata.permissions())?;
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                if !clone_recursively(&entry.path(), &destination.join(entry.file_name()))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let source_file = fs::File::open(source)?;
        let destination_file = fs::File::create(destination)?;
        // SAFETY: both descriptors are open for the duration of the call.
        let result = unsafe {
            libc::ioctl(
                destination_file.as_raw_fd(),
                libc::FICLONE,
                source_file.as_raw_fd(),
            )
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::EOPNOTSUPP)
                | Some(libc::EXDEV)
                | Some(libc::EINVAL)
                | Some(libc::ENOTTY) => Ok(false),
                _ => Err(anyhow!(error).context(format!("cloning {}", source.display()))),
            };
        }
        fs::set_permissions(destination, metadata.permissions())?;
        Ok(true)
    }

    if clone_recursively(source, destination)? {
        Ok(true)
    } else {
        remove_if_exists(destination)?;
        Ok(false)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn clone_tree(_source: &Path, _destination: &Path) -> Result<bool> {
    Ok(false)
}
