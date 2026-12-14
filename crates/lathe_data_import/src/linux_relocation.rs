//! Moving data out of the folder older Linux builds shared with Zed.

use super::*;

/// Every platform puts the app's directories in a folder named after
/// `APP_NAME` (or its lowercase form), so Zed's folder is the sibling with
/// Zed's name. Deriving it this way keeps the platform logic in one place.
pub(super) fn legacy_sibling(directory: &Path) -> Option<PathBuf> {
    let name = directory.file_name()?.to_str()?;
    let legacy_name = if name == paths::APP_NAME {
        LEGACY_APP_NAME
    } else if name == paths::APP_NAME_LOWERCASE || name == paths::LINUX_DATA_DIR_NAME {
        LEGACY_APP_NAME_LOWERCASE
    } else {
        return None;
    };
    if legacy_name == name {
        return None;
    }
    Some(directory.with_file_name(legacy_name))
}

/// What script/package-fork-linux puts in an installation. Everything else in
/// the old data folder is data.
const LINUX_INSTALL_ENTRIES: &[&str] = &["bin", "libexec", "lib", "share", "licenses.md"];

/// Lathe 1.11.0 and 1.11.1 kept Linux data in `~/.local/share/lathe`, the
/// folder script/install-fork-linux and auto-update install Lathe Stable into
/// and clear on every update. This moves that data to
/// [`paths::LINUX_DATA_DIR_NAME`], leaving the installation's files behind.
/// Entries are renamed one at a time, and the import marker last, so an
/// interrupted move resumes on the next launch.
pub(super) fn relocate_linux_data(roots: &Roots, report: &mut ImportReport) -> Result<()> {
    if roots.data.file_name().and_then(|name| name.to_str()) != Some(paths::LINUX_DATA_DIR_NAME) {
        return Ok(());
    }
    let old = roots.data.with_file_name(paths::APP_NAME_LOWERCASE);
    let holds_data = old.join(MARKER_FILE_NAME).exists() || old.join("db").is_dir();
    if !holds_data || roots.data.join(MARKER_FILE_NAME).exists() {
        return Ok(());
    }
    fs::create_dir_all(&roots.data)
        .with_context(|| format!("creating {}", roots.data.display()))?;

    let mut entries = Vec::new();
    for entry in fs::read_dir(&old).with_context(|| format!("reading {}", old.display()))? {
        let name = entry?.file_name();
        let is_install_entry = name
            .to_str()
            .is_some_and(|name| LINUX_INSTALL_ENTRIES.contains(&name));
        if !is_install_entry && name != MARKER_FILE_NAME && name != LOCK_FILE_NAME {
            entries.push(name);
        }
    }
    if old.join(MARKER_FILE_NAME).exists() {
        entries.push(MARKER_FILE_NAME.into());
    }

    for name in entries {
        let source = old.join(&name);
        let destination = roots.data.join(&name);
        if destination.exists() {
            report.warn(format!(
                "not moving {} because {} already exists",
                source.display(),
                destination.display()
            ));
            continue;
        }
        match fs::rename(&source, &destination) {
            Ok(()) => {}
            // Another instance moved it first.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(anyhow!(error).context(format!(
                    "moving {} to {}",
                    source.display(),
                    destination.display()
                )));
            }
        }
    }

    rewrite_ai_account_dirs(&roots.config.join("ai_accounts.json"), &old, &roots.data)?;
    report.info(format!(
        "moved Lathe's data from {} to {}",
        old.display(),
        roots.data.display()
    ));
    Ok(())
}

/// Accounts record their config folder as an absolute path, so the ones Lathe
/// created under the old data folder have to follow it.
fn rewrite_ai_account_dirs(index_path: &Path, old: &Path, new: &Path) -> Result<()> {
    let contents = match fs::read(index_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut index: serde_json::Value =
        serde_json::from_slice(&contents).context("parsing ai_accounts.json")?;
    let mut changed = false;
    for account in index
        .get_mut("accounts")
        .and_then(|accounts| accounts.as_array_mut())
        .into_iter()
        .flatten()
    {
        let Some(config_dir) = account.get_mut("config_dir") else {
            continue;
        };
        let Some(relative) = config_dir
            .as_str()
            .and_then(|path| Path::new(path).strip_prefix(old).ok())
        else {
            continue;
        };
        *config_dir = serde_json::Value::String(new.join(relative).to_string_lossy().into_owned());
        changed = true;
    }
    if changed {
        write_atomically(index_path, &serde_json::to_vec_pretty(&index)?)?;
    }
    Ok(())
}
