//! Refreshing items Lathe shares with Zed, and the database scopes they live in.

use super::*;

/// Copies every config and data file Zed changed after Lathe's copy was made,
/// setting Lathe's version aside first. Databases are compared by their newest
/// file, since recent writes may only be in the `-wal`.
pub(super) fn refresh_shared_items_from_zed(
    roots: &Roots,
    database_scopes: &[String],
    report: &mut ImportReport,
) -> Result<()> {
    let mut refreshed = Vec::new();
    if roots.legacy_config.is_dir() {
        refresh_directory(&roots.legacy_config, &roots.config, &mut refreshed)?;
        expire_unreachable_ai_accounts(&roots.config.join("ai_accounts.json"), report)?;
    }
    for entry in DATA_ENTRIES {
        let source = roots.legacy_data.join(entry);
        let destination = roots.data.join(entry);
        if source.is_dir() {
            refresh_directory(&source, &destination, &mut refreshed)?;
        } else if source.is_file() {
            refresh_file(&source, &destination, &mut refreshed)?;
        }
    }

    let shared_databases = std::iter::once(PathBuf::from("threads/threads.db")).chain(
        database_scopes
            .iter()
            .filter(|scope| !LATHE_CHANNEL_SCOPES.contains(&scope.as_str()))
            .map(|scope| database_relative_path(scope)),
    );
    for relative in shared_databases {
        let source = roots.legacy_data.join(&relative);
        let destination = roots.data.join(&relative);
        if source.exists() && newest_database_write(&source)? > newest_database_write(&destination)?
        {
            copy_database(&source, &destination, true)?;
            refreshed.push(destination);
        }
    }

    #[cfg(target_os = "windows")]
    copy_windows_credentials(report)?;

    for path in refreshed {
        report.info(format!(
            "updated {} with Lathe Stable's newer copy",
            path.display()
        ));
    }
    Ok(())
}

fn refresh_directory(
    source: &Path,
    destination: &Path,
    refreshed: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(source).with_context(|| format!("reading {}", source.display()))? {
        let entry = entry?;
        let source_path = entry.path();
        if is_temporary(&source_path) {
            continue;
        }
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            refresh_directory(&source_path, &destination_path, refreshed)?;
        } else if file_type.is_file() {
            refresh_file(&source_path, &destination_path, refreshed)?;
        }
    }
    Ok(())
}

fn refresh_file(source: &Path, destination: &Path, refreshed: &mut Vec<PathBuf>) -> Result<()> {
    if let Ok(metadata) = destination.symlink_metadata() {
        if !metadata.is_file()
            || fs::metadata(source)?.modified()? <= metadata.modified()?
            || fs::read(source)? == fs::read(destination)?
        {
            return Ok(());
        }
        let set_aside = path_with_suffix(destination, &format!(".{STABLE_REFRESH_BACKUP_SUFFIX}"));
        remove_if_exists(&set_aside)?;
        fs::rename(destination, &set_aside)
            .with_context(|| format!("setting aside {}", destination.display()))?;
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(destination);
    fs::copy(source, &temporary).with_context(|| format!("copying {}", source.display()))?;
    fs::rename(&temporary, destination)?;
    refreshed.push(destination.to_path_buf());
    Ok(())
}

fn newest_database_write(path: &Path) -> Result<Option<SystemTime>> {
    let mut newest = None;
    for suffix in ["", "-wal"] {
        match fs::metadata(path_with_suffix(path, suffix)) {
            Ok(metadata) => newest = newest.max(Some(metadata.modified()?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(newest)
}

/// Scopes under Zed's `db/`, from directories named `0-<scope>`. The Dev
/// channel's scope is skipped because Dev builds never import.
pub(super) fn legacy_database_scopes(legacy_data: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(legacy_data.join("db")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut scopes = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        if let Some(scope) = name.to_str().and_then(|name| name.strip_prefix("0-"))
            && scope != "dev"
        {
            scopes.push(scope.to_string());
        }
    }
    scopes.sort();
    Ok(scopes)
}

pub(super) fn owned_by_other_channel(scope: &str, release_channel: &str) -> bool {
    scope != release_channel && LATHE_CHANNEL_SCOPES.contains(&scope)
}

// Lathe Beta 1.11.0 copied and repaired the stable scope while Lathe Stable
// still used Zed's folders, and recorded both under the plain keys. The stable
// scope's keys differ so Lathe Stable's own import redoes that work.
pub(super) fn database_key(scope: &str) -> String {
    if scope == "stable" {
        format!("db/0-{scope}/stable")
    } else {
        format!("db/0-{scope}")
    }
}

pub(super) fn repair_key(scope: &str) -> String {
    if scope == "stable" {
        format!("repair_zed_db/0-{scope}/stable")
    } else {
        format!("repair_zed_db/0-{scope}")
    }
}

pub(super) fn database_relative_path(scope: &str) -> PathBuf {
    Path::new("db").join(format!("0-{scope}")).join("db.sqlite")
}
