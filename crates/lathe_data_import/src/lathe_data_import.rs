//! One-time import of a user's data from stock Zed's folders into Lathe's.
//!
//! Lathe used to share Zed's config and data directories, which let the two
//! apps break each other: diverged database migrations, language servers
//! deleting each other's downloads, and a shared CLI socket on Linux. Lathe now
//! has its own directories, and on first launch this copies the user's data
//! over so nothing appears to change for them.
//!
//! Zed's folders are only read, with one deliberate exception: databases that
//! Lathe wrote its own migration rows into are repaired so stock Zed can open
//! them again (see [`repair_zed_database`]).

use anyhow::{Context as _, Result, anyhow};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

mod copying;
mod database;
mod linux_relocation;
mod refresh;

use copying::{Copied, CopyMode, copy_config, copy_entry, expire_unreachable_ai_accounts};
use database::{copy_database, repair_zed_database};
use linux_relocation::{legacy_sibling, relocate_linux_data};
use refresh::{
    database_key, database_relative_path, legacy_database_scopes, owned_by_other_channel,
    refresh_shared_items_from_zed, repair_key,
};

/// The Cargo binary keeps upstream's name so upstream's packaging scripts keep
/// working; see the assert in `crates/zed/src/main.rs`.
pub const EXPECTED_CARGO_BIN_NAME: &str = "zed";

/// Checked against `paths::APP_NAME` at compile time, so an upstream merge that
/// resets it to "Zed" fails the build instead of pointing Lathe at Zed's data.
pub const EXPECTED_APP_NAME: &str = "Lathe";

const LEGACY_APP_NAME: &str = "Zed";
const LEGACY_APP_NAME_LOWERCASE: &str = "zed";

const MARKER_FILE_NAME: &str = ".imported_from_zed";
const LOCK_FILE_NAME: &str = ".import.lock";
const TEMPORARY_SUFFIX: &str = "lathe-import-tmp";
const ZED_DATABASE_BACKUP_SUFFIX: &str = "before-lathe-repair";
const FAILED_IMPORT_BACKUP_SUFFIX: &str = "before-lathe-import";
const STABLE_REFRESH_BACKUP_SUFFIX: &str = "before-stable-import";
const STABLE_REFRESH_KEY: &str = "refresh_from_zed/stable";
const MAX_ATTEMPTS: u32 = 3;
const STALE_LOCK_AGE: Duration = Duration::from_secs(120);
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Database scopes stock Zed opens. Lathe-only channels (beta) are left alone:
/// Zed never reads them, and an older Lathe build may still be using them.
const ZED_DATABASE_SCOPES: &[&str] = &["stable", "preview", "nightly", "global"];

/// Database scopes owned by a Lathe channel. Older builds of that channel keep
/// using Zed's copy until they update, so only the channel's own import copies
/// or repairs it: copying earlier leaves Lathe a stale copy, and repairing
/// earlier makes the older build fail with "Migration changed".
const LATHE_CHANNEL_SCOPES: &[&str] = &["stable", "beta"];

/// Migrations Lathe added to domains it shares with upstream. Each entry is the
/// domain and a fragment of the migration's SQL. Upstream's own steps follow
/// Lathe's in the stored list, so removing these rows (and renumbering) gives
/// stock Zed back the list it expects. Keep in sync with
/// `crates/workspace/src/persistence.rs` and
/// `crates/agent_ui/src/thread_metadata_store.rs`.
const LATHE_ONLY_MIGRATIONS: &[(&str, &str)] = &[
    (
        "WorkspaceDb",
        "ALTER TABLE workspaces ADD COLUMN collab_account_id",
    ),
    (
        "ThreadMetadataDb",
        "ALTER TABLE sidebar_threads ADD COLUMN workspace_id",
    ),
];

/// Data-dir entries copied with a plain copy (or a clone, where the filesystem
/// makes that free).
const DATA_ENTRIES: &[&str] = &[
    "extensions/installed",
    "extensions/index.json",
    "prompts",
    "embeddings",
];

/// Downloads that are re-fetched on demand. They are only copied when the
/// filesystem can clone them for free; copying gigabytes at launch would be
/// slower than downloading what's needed later.
const CLONE_ONLY_ENTRIES: &[&str] = &[
    "extensions/work",
    "languages",
    "debug_adapters",
    "prettier",
    "external_agents",
    "copilot",
];

#[cfg(target_os = "windows")]
const LEGACY_WINDOWS_CREDENTIAL_PREFIX: &str = "zed:url=";
/// Must match `windows_credentials_target_name` in `gpui/crates/gpui_platform_windows/src/util.rs`.
#[cfg(target_os = "windows")]
const WINDOWS_CREDENTIAL_PREFIX: &str = "lathe:url=";

/// What the import did, for logging once logging is up and for telling the
/// user about anything they need to act on.
#[derive(Default, Debug)]
pub struct ImportReport {
    pub messages: Vec<(log::Level, String)>,
    /// Display names of AI accounts whose credentials could not be carried
    /// over and need a fresh sign-in.
    pub accounts_needing_sign_in: Vec<String>,
}

impl ImportReport {
    fn info(&mut self, message: impl Into<String>) {
        self.messages.push((log::Level::Info, message.into()));
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.messages.push((log::Level::Warn, message.into()));
    }
}

static REPORT: Mutex<Option<ImportReport>> = Mutex::new(None);

/// Returns the report from [`import_from_zed`], once. The import runs before
/// logging is initialized, so the caller logs these messages.
pub fn take_report() -> Option<ImportReport> {
    REPORT.lock().take()
}

/// Zed's data directory, if Lathe uses a different one. Lathe-managed AI
/// accounts created before the import still live under it.
pub fn legacy_data_dir() -> Option<PathBuf> {
    legacy_sibling(paths::data_dir())
}

/// Runs the import. Call once at startup, after any `--user-data-dir` override
/// is applied and before anything creates Lathe's directories.
pub fn import_from_zed(release_channel: &str, has_custom_data_dir: bool) {
    if has_custom_data_dir || release_channel == "dev" || *zed_env_vars::ZED_STATELESS {
        return;
    }
    let Some(roots) = Roots::current() else {
        return;
    };
    let mut report = ImportReport::default();
    if cfg!(any(target_os = "linux", target_os = "freebsd"))
        && let Err(error) = relocate_linux_data(&roots, &mut report)
    {
        report.warn(format!(
            "moving Lathe's data out of its install folder failed: {error:#}"
        ));
    }
    if let Err(error) = import(&roots, release_channel, &mut report) {
        report.warn(format!("importing data from Zed failed: {error:#}"));
    }
    *REPORT.lock() = Some(report);
}

#[derive(Clone, Debug)]
struct Roots {
    legacy_config: PathBuf,
    legacy_data: PathBuf,
    config: PathBuf,
    data: PathBuf,
}

impl Roots {
    fn current() -> Option<Self> {
        let config = paths::config_dir().clone();
        let data = paths::data_dir().clone();
        Some(Self {
            legacy_config: legacy_sibling(&config)?,
            legacy_data: legacy_sibling(&data)?,
            config,
            data,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Marker {
    /// Lathe's folders already held data when the import first ran, so nothing
    /// was copied over them.
    adopted_existing: bool,
    completed: BTreeSet<String>,
    attempts: BTreeMap<String, u32>,
}

impl Marker {
    fn load(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(contents) => Ok(Some(serde_json::from_slice(&contents)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        write_atomically(path, &serde_json::to_vec_pretty(self)?)
    }

    fn should_attempt(&self, key: &str) -> bool {
        !self.completed.contains(key) && self.attempts.get(key).copied().unwrap_or(0) < MAX_ATTEMPTS
    }

    fn record(&mut self, key: &str, result: Result<()>, report: &mut ImportReport) {
        match result {
            Ok(()) => {
                self.completed.insert(key.to_string());
                self.attempts.remove(key);
            }
            Err(error) => {
                let attempts = self.attempts.entry(key.to_string()).or_default();
                *attempts += 1;
                report.warn(format!(
                    "importing {key} from Zed failed (attempt {attempts} of {MAX_ATTEMPTS}): {error:#}"
                ));
            }
        }
    }
}

fn import(roots: &Roots, release_channel: &str, report: &mut ImportReport) -> Result<()> {
    if !roots.legacy_config.exists() && !roots.legacy_data.exists() {
        return Ok(());
    }

    fs::create_dir_all(&roots.data)
        .with_context(|| format!("creating {}", roots.data.display()))?;
    let Some(_lock) = ImportLock::acquire(&roots.data.join(LOCK_FILE_NAME))? else {
        report.info("another Lathe instance is importing data from Zed; skipping");
        return Ok(());
    };

    let marker_path = roots.data.join(MARKER_FILE_NAME);
    let loaded_marker = Marker::load(&marker_path)?;
    let imported_on_earlier_launch = loaded_marker.is_some();
    let mut marker = match loaded_marker {
        Some(marker) => marker,
        None => {
            let marker = Marker {
                adopted_existing: roots.config.join("settings.json").exists()
                    || roots.data.join("db").exists(),
                ..Marker::default()
            };
            // Saved before copying anything, so a crash halfway through is
            // retried next launch instead of being mistaken for existing data.
            marker.save(&marker_path)?;
            if !marker.adopted_existing {
                report.info(format!(
                    "importing data from {} and {}",
                    roots.legacy_config.display(),
                    roots.legacy_data.display()
                ));
            }
            marker
        }
    };

    // Scopes no Lathe channel owns are copied by whichever channel imports
    // first, so that repairing Zed's copy never strips rows Lathe still needs.
    let database_scopes: Vec<String> = legacy_database_scopes(&roots.legacy_data)?
        .into_iter()
        .filter(|scope| !owned_by_other_channel(scope, release_channel))
        .collect();
    if !marker.adopted_existing {
        if marker.should_attempt("config") {
            let result = copy_config(roots, report);
            marker.record("config", result, report);
            marker.save(&marker_path)?;
        }

        for entry in DATA_ENTRIES {
            if marker.should_attempt(entry) {
                let result = copy_entry(
                    &roots.legacy_data.join(entry),
                    &roots.data.join(entry),
                    CopyMode::Always,
                )
                .map(|_| ());
                marker.record(entry, result, report);
                marker.save(&marker_path)?;
            }
        }

        for entry in CLONE_ONLY_ENTRIES {
            if marker.should_attempt(entry) {
                let result = copy_entry(
                    &roots.legacy_data.join(entry),
                    &roots.data.join(entry),
                    CopyMode::OnlyIfFree,
                )
                .map(|copied| {
                    if copied == Copied::SkippedNotFree {
                        report.info(format!(
                            "{entry} not copied from Zed because this filesystem can't clone it; \
                             it will be downloaded when needed"
                        ));
                    }
                });
                marker.record(entry, result, report);
                marker.save(&marker_path)?;
            }
        }

        let threads = "threads/threads.db";
        if marker.should_attempt(threads) {
            let result = copy_database(
                &roots.legacy_data.join(threads),
                &roots.data.join(threads),
                marker.attempts.contains_key(threads),
            );
            marker.record(threads, result, report);
            marker.save(&marker_path)?;
        }

        for scope in &database_scopes {
            let key = database_key(scope);
            if marker.should_attempt(&key) {
                let relative = database_relative_path(scope);
                let destination = roots.data.join(&relative);
                // Lathe Beta 1.11.0's copy predates everything Lathe Stable
                // wrote since, and nothing has opened it yet.
                let result = if scope == "stable" && marker.completed.contains("db/0-stable") {
                    ["", "-wal", "-shm", "-journal"]
                        .into_iter()
                        .try_for_each(|suffix| {
                            remove_if_exists(&path_with_suffix(&destination, suffix))
                        })
                } else {
                    Ok(())
                };
                let after_failed_attempt = marker.attempts.contains_key(&key);
                let result = result.and_then(|()| {
                    copy_database(
                        &roots.legacy_data.join(&relative),
                        &destination,
                        after_failed_attempt,
                    )
                });
                marker.record(&key, result, report);
                marker.save(&marker_path)?;
            }
        }

        #[cfg(target_os = "windows")]
        if marker.should_attempt("windows_credentials") {
            let result = copy_windows_credentials(report);
            marker.record("windows_credentials", result, report);
            marker.save(&marker_path)?;
        }
    }

    // Lathe Beta imports the items no channel owns (config, extensions,
    // threads, the global database) while Lathe Stable may still be on Zed's
    // folders and writing to them. Stable's first import catches Lathe's copy
    // up with anything it changed since. A first import by Stable itself
    // already has the latest, so this is recorded as done.
    if release_channel == "stable" && marker.should_attempt(STABLE_REFRESH_KEY) {
        let result = if imported_on_earlier_launch {
            refresh_shared_items_from_zed(roots, &database_scopes, report)
        } else {
            Ok(())
        };
        marker.record(STABLE_REFRESH_KEY, result, report);
        marker.save(&marker_path)?;
    }

    for scope in ZED_DATABASE_SCOPES {
        if owned_by_other_channel(scope, release_channel) {
            continue;
        }
        // Repairing removes Lathe's rows from Zed's copy, so only do it once
        // Lathe has its own copy of that scope.
        let lathe_copy_pending = database_scopes.iter().any(|copied| copied == scope)
            && !marker.adopted_existing
            && !marker.completed.contains(&database_key(scope));
        let key = repair_key(scope);
        if lathe_copy_pending || !marker.should_attempt(&key) {
            continue;
        }
        let result = repair_zed_database(&roots.legacy_data.join(database_relative_path(scope)))
            .map(|repaired| {
                if repaired {
                    report.info(format!(
                        "repaired stock Zed's {scope} database so Zed can open it again"
                    ));
                }
            });
        marker.record(&key, result, report);
        marker.save(&marker_path)?;
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn copy_windows_credentials(report: &mut ImportReport) -> Result<()> {
    use windows::{
        Win32::Security::Credentials::{
            CREDENTIALW, CredEnumerateW, CredFree, CredReadW, CredWriteW,
        },
        core::{PCWSTR, PWSTR},
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    let filter = wide(&format!("{LEGACY_WINDOWS_CREDENTIAL_PREFIX}*"));
    let mut count = 0u32;
    let mut credentials: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: the out-pointers are valid; on success `credentials` holds
    // `count` entries until `CredFree`.
    if let Err(error) =
        unsafe { CredEnumerateW(PCWSTR(filter.as_ptr()), None, &mut count, &mut credentials) }
    {
        // ERROR_NOT_FOUND: nothing stored under Zed's prefix.
        if error.code() == windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult() {
            return Ok(());
        }
        return Err(anyhow!("enumerating Windows credentials: {error}"));
    }

    let mut result = Ok(());
    // SAFETY: CredEnumerateW succeeded, so this is an array of `count` valid
    // pointers until `CredFree` below.
    let entries = unsafe { std::slice::from_raw_parts(credentials, count as usize) };
    for &entry in entries {
        // SAFETY: each entry is a valid CREDENTIALW.
        let credential = unsafe { &*entry };
        // SAFETY: TargetName is a valid NUL-terminated string.
        let Ok(target) = (unsafe { credential.TargetName.to_string() }) else {
            continue;
        };
        let Some(url) = target.strip_prefix(LEGACY_WINDOWS_CREDENTIAL_PREFIX) else {
            continue;
        };
        let mut new_target = wide(&format!("{WINDOWS_CREDENTIAL_PREFIX}{url}"));

        let mut existing: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: valid target and out-pointer.
        if unsafe {
            CredReadW(
                PCWSTR(new_target.as_ptr()),
                credential.Type,
                None,
                &mut existing,
            )
        }
        .is_ok()
        {
            // SAFETY: CredReadW succeeded.
            unsafe { CredFree(existing as *const _) };
            continue;
        }

        let copy = CREDENTIALW {
            TargetName: PWSTR::from_raw(new_target.as_mut_ptr()),
            TargetAlias: PWSTR::null(),
            ..*credential
        };
        // SAFETY: `copy` borrows the enumerated credential's buffers, which
        // stay valid until `CredFree`.
        if let Err(error) = unsafe { CredWriteW(&copy, 0) } {
            report.warn(format!("copying the Windows credential for {url}: {error}"));
            result = Err(anyhow!("some Windows credentials could not be copied"));
        }
    }
    // SAFETY: frees the array returned by CredEnumerateW.
    unsafe { CredFree(credentials as *const _) };
    result
}

/// Held while importing so two Lathe channels launching together don't both
/// import into the same folders.
struct ImportLock {
    path: PathBuf,
}

impl ImportLock {
    fn acquire(path: &Path) -> Result<Option<Self>> {
        let deadline = SystemTime::now() + LOCK_WAIT;
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => {
                    return Ok(Some(Self {
                        path: path.to_path_buf(),
                    }));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let is_stale = fs::metadata(path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > STALE_LOCK_AGE);
                    if is_stale {
                        remove_if_exists(path)?;
                        continue;
                    }
                    if SystemTime::now() > deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => {
                    return Err(anyhow!(error).context(format!("creating {}", path.display())));
                }
            }
        }
    }
}

impl Drop for ImportLock {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.path) {
            log::warn!("removing {}: {error}", self.path.display());
        }
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    path_with_suffix(path, &format!(".{TEMPORARY_SUFFIX}"))
}

fn is_temporary(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == TEMPORARY_SUFFIX)
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_if_exists(path: &Path) -> Result<()> {
    let Ok(metadata) = path.symlink_metadata() else {
        return Ok(());
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .with_context(|| format!("removing {}", path.display()))
}

fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    let temporary = temporary_path(path);
    fs::write(&temporary, contents).with_context(|| format!("writing {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// The few SQLite calls the import needs. `sqlez` isn't used because its
/// `open_file` silently falls back to an in-memory database and its backup
/// ignores busy errors, both of which would turn a failed import into a quiet
/// empty one.
mod sqlite;

#[cfg(test)]
mod tests;
