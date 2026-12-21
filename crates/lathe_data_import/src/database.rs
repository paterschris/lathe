use super::*;

/// Copies a SQLite database with the online backup API. A plain file copy can
/// miss committed data still in the `-wal` file, or catch a write halfway.
/// Copies one database. `after_failed_attempt` means an earlier attempt
/// failed, so any file at `destination` is one Lathe created empty when it
/// started without the import. It is set aside, not kept, otherwise the retry
/// would see it and record the import as done.
pub(super) fn copy_database(
    source: &Path,
    destination: &Path,
    after_failed_attempt: bool,
) -> Result<()> {
    if !source.exists() || (destination.exists() && !after_failed_attempt) {
        return Ok(());
    }
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", destination.display()))?;
    fs::create_dir_all(parent)?;
    let lathe_identity = identity_rows(destination)?;
    if destination.exists() {
        for suffix in ["", "-wal", "-shm"] {
            let path = path_with_suffix(destination, suffix);
            if path.exists() {
                let set_aside = path_with_suffix(
                    destination,
                    &format!(".{FAILED_IMPORT_BACKUP_SUFFIX}{suffix}"),
                );
                remove_if_exists(&set_aside)?;
                fs::rename(&path, &set_aside)
                    .with_context(|| format!("setting aside {}", path.display()))?;
            }
        }
    }
    // Leftovers from a crashed attempt would be applied to the new file.
    for suffix in ["-wal", "-shm", "-journal"] {
        remove_if_exists(&path_with_suffix(destination, suffix))?;
    }
    let temporary = temporary_path(destination);
    remove_if_exists(&temporary)?;

    {
        let source_database = sqlite::Database::open(source, sqlite::OpenMode::ReadOnly)?;
        let destination_database =
            sqlite::Database::open(&temporary, sqlite::OpenMode::ReadWriteCreate)?;
        source_database.backup_to(&destination_database)?;
        replace_identity(&destination_database, &lathe_identity)?;
    }
    fs::rename(&temporary, destination)
        .with_context(|| format!("moving {} into place", destination.display()))?;
    Ok(())
}

/// Key-value entries that identify stock Zed's installation (`installation_id`,
/// and `device_id`, its older name) or the machine as Zed saw it (`system_id`).
const ZED_IDENTITY_KEYS: &[&str] = &["installation_id", "device_id", "system_id"];

fn identity_key_list() -> String {
    ZED_IDENTITY_KEYS
        .iter()
        .map(|key| format!("'{key}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The identity rows of a database Lathe already has, which a copy is about to
/// replace. That's Lathe's own identity: one it generated, and possibly already
/// reported, on a launch before a retried import, or one Stable's refresh would
/// otherwise swap for Zed's.
fn identity_rows(path: &Path) -> Result<Vec<(String, String)>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let database = sqlite::Database::open(path, sqlite::OpenMode::ReadOnly)?;
    if !database.has_table("kv_store")? {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    database.query(
        &format!(
            "SELECT key, value FROM kv_store WHERE key IN ({})",
            identity_key_list()
        ),
        |row| rows.push((row.text(0), row.text(1))),
    )?;
    Ok(rows)
}

/// Swaps Zed's identifiers in Lathe's copy of a database for `lathe_identity`,
/// before the copy is moved into place. Zed's are always dropped: kept, Lathe and
/// Zed would share one ID and a new Lathe install would report itself as
/// returning. With no identity of its own yet, Lathe makes one on first launch.
fn replace_identity(
    database: &sqlite::Database,
    lathe_identity: &[(String, String)],
) -> Result<()> {
    if !database.has_table("kv_store")? {
        return Ok(());
    }
    database.execute(&format!(
        "DELETE FROM kv_store WHERE key IN ({})",
        identity_key_list()
    ))?;
    for (key, value) in lathe_identity {
        database.execute(&format!(
            "INSERT OR REPLACE INTO kv_store (key, value) VALUES ('{}', '{}')",
            key.replace('\'', "''"),
            value.replace('\'', "''")
        ))?;
    }
    Ok(())
}

/// Removes Lathe's migration rows from one of stock Zed's databases, so Zed
/// stops failing with "Migration changed" and falling back to an in-memory
/// database. Only the `migrations` table changes: Lathe's extra columns are
/// harmless to Zed, and upstream's steps are already applied. A backup is
/// written next to the file first. Returns whether anything was changed.
pub(super) fn repair_zed_database(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let database = sqlite::Database::open(path, sqlite::OpenMode::ReadWrite)?;
    if !database.has_table("migrations")? {
        return Ok(false);
    }
    let lathe_rows = database.lathe_only_migration_rows()?;
    if lathe_rows.is_empty() {
        return Ok(false);
    }

    let backup_path = path_with_suffix(path, &format!(".{ZED_DATABASE_BACKUP_SUFFIX}"));
    if !backup_path.exists() {
        let temporary = temporary_path(&backup_path);
        remove_if_exists(&temporary)?;
        {
            let backup = sqlite::Database::open(&temporary, sqlite::OpenMode::ReadWriteCreate)?;
            database.backup_to(&backup)?;
        }
        fs::rename(&temporary, &backup_path)?;
    }

    database.execute("BEGIN IMMEDIATE")?;
    let result = (|| {
        // Highest step first, so the later rows' numbers are still right when
        // each one is removed.
        for (domain, step) in lathe_rows.iter().rev() {
            database.execute(&format!(
                "DELETE FROM migrations WHERE domain = '{domain}' AND step = {step}"
            ))?;
            for later_step in database.steps_after(domain, *step)? {
                database.execute(&format!(
                    "UPDATE migrations SET step = {} WHERE domain = '{domain}' AND step = {later_step}",
                    later_step - 1
                ))?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => database.execute("COMMIT")?,
        Err(error) => {
            database.execute("ROLLBACK").ok();
            return Err(error);
        }
    }
    Ok(true)
}
