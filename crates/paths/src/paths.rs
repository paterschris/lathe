//! Paths to locations used by Zed.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use util::paths::SanitizedPath;
pub use util::paths::home_dir;
use util::rel_path::RelPath;

/// A default editorconfig file name to use when resolving project settings.
pub const EDITORCONFIG_NAME: &str = ".editorconfig";

/// The application name, used to derive platform-specific data, config, cache,
/// and state directory paths.
///
/// Forks should change this to avoid colliding with Zed's user data.
pub const APP_NAME: &str = "Lathe";

/// Lowercased form of [`APP_NAME`], for use in XDG-style paths on
/// Linux/FreeBSD and the macOS `~/.config` fallback.
pub const APP_NAME_LOWERCASE: &str = {
    assert!(!APP_NAME.is_empty(), "APP_NAME must not be empty");
    assert!(APP_NAME.as_bytes().is_ascii(), "APP_NAME must be ASCII");
    const BYTES: [u8; APP_NAME.len()] = {
        let mut bytes = [0u8; APP_NAME.len()];
        let mut i = 0;
        while i < APP_NAME.len() {
            assert!(
                APP_NAME.as_bytes()[i] != b'/' && APP_NAME.as_bytes()[i] != b'\\',
                "APP_NAME must not contain path separators",
            );
            assert!(
                APP_NAME.as_bytes()[i] >= 0x20,
                "APP_NAME must not contain control characters"
            );
            bytes[i] = APP_NAME.as_bytes()[i];
            i += 1;
        }
        bytes.make_ascii_lowercase();
        bytes
    };
    match std::str::from_utf8(&BYTES) {
        Ok(s) => s,
        Err(_) => unreachable!(),
    }
};

/// A custom data directory override, set only by `set_custom_data_dir`.
/// This is used to override the default data directory location.
/// The directory will be created if it doesn't exist when set.
static CUSTOM_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The resolved data directory, combining custom override or platform defaults.
/// This is set once and cached for subsequent calls.
/// On macOS, this is `~/Library/Application Support/Zed`.
/// On Linux/FreeBSD, this is `$XDG_DATA_HOME/zed`.
/// On Windows, this is `%LOCALAPPDATA%\Zed`.
static CURRENT_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The resolved config directory, combining custom override or platform defaults.
/// This is set once and cached for subsequent calls.
/// On macOS, this is `~/.config/zed`.
/// On Linux/FreeBSD, this is `$XDG_CONFIG_HOME/zed`.
/// On Windows, this is `%APPDATA%\Zed`.
static CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Returns the relative path to the zed_server directory on the ssh host.
pub fn remote_server_dir_relative() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".zed_server").unwrap());
    *CACHED
}

// Remove this once 223 goes stable
/// Returns the relative path to the zed_wsl_server directory on the wsl host.
pub fn remote_wsl_server_dir_relative() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".zed_wsl_server").unwrap());
    *CACHED
}

/// Sets a custom directory for all user data, overriding the default data directory.
/// This function must be called before any other path operations that depend on the data directory.
/// The directory's path will be canonicalized to an absolute path by a blocking FS operation.
/// The directory will be created if it doesn't exist.
///
/// # Arguments
///
/// * `dir` - The path to use as the custom data directory. This will be used as the base
///   directory for all user data, including databases, extensions, and logs.
///
/// # Returns
///
/// A reference to the static `PathBuf` containing the custom data directory path.
///
/// # Panics
///
/// Panics if:
/// * Called after the data directory has been initialized (e.g., via `data_dir` or `config_dir`)
/// * The directory's path cannot be canonicalized to an absolute path
/// * The directory cannot be created
pub fn set_custom_data_dir(dir: &str) -> &'static PathBuf {
    if CURRENT_DATA_DIR.get().is_some() || CONFIG_DIR.get().is_some() {
        panic!("set_custom_data_dir called after data_dir or config_dir was initialized");
    }
    CUSTOM_DATA_DIR.get_or_init(|| {
        let path = PathBuf::from(dir);
        std::fs::create_dir_all(&path).expect("failed to create custom data directory");
        let canonicalized = path
            .canonicalize()
            .expect("failed to canonicalize custom data directory's path to an absolute path");
        // On Windows, `canonicalize` produces extended-length paths prefixed
        // with `\\?\`. Strip that prefix so downstream consumers (e.g.
        // Node.js language servers) that receive derived paths as arguments
        // don't choke on the verbatim syntax.
        SanitizedPath::new(&canonicalized).as_path().to_path_buf()
    })
}

/// Whether this launch was given its own data directory (`--user-data-dir`).
pub fn has_custom_data_dir() -> bool {
    CUSTOM_DATA_DIR.get().is_some()
}

/// The release-channel namespace applied to [`node_dir`], set only by
/// [`set_node_dir_namespace`].
static NODE_DIR_NAMESPACE: OnceLock<String> = OnceLock::new();

/// The resolved Node.js scratch directory, cached after the first call.
static NODE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The namespace [`node_dir`] falls back to when [`set_node_dir_namespace`] was
/// never called, such as in tests and standalone CLI tools.
const DEFAULT_NODE_DIR_NAMESPACE: &str = "stable";

/// Namespaces [`node_dir`] for the running build so that builds from different
/// release channels never share one Node.js installation and npm cache.
///
/// Both are reset from scratch every time a build starts, so sharing them lets
/// the launch of one channel delete packages that another channel's already
/// running language servers and agent servers are executing from.
///
/// Only the first call takes effect. Characters that are not safe in a single
/// path component are replaced.
///
/// # Panics
///
/// Panics if called after [`node_dir`] has been initialized.
pub fn set_node_dir_namespace(namespace: &str) {
    if NODE_DIR.get().is_some() {
        panic!("set_node_dir_namespace called after node_dir was initialized");
    }
    NODE_DIR_NAMESPACE.get_or_init(|| {
        let sanitized = sanitize_path_component(namespace);
        if sanitized.is_empty() {
            DEFAULT_NODE_DIR_NAMESPACE.to_string()
        } else {
            sanitized
        }
    });
}

/// Replaces every character of `value` that isn't safe in a single path
/// component or file name with `-`.
fn sanitize_path_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Returns the directory holding the Node.js installation and npm cache used by
/// the running build, namespaced by [`set_node_dir_namespace`].
pub fn node_dir() -> &'static PathBuf {
    NODE_DIR.get_or_init(|| {
        let namespace = NODE_DIR_NAMESPACE
            .get()
            .map_or(DEFAULT_NODE_DIR_NAMESPACE, String::as_str);
        data_dir().join("node").join(namespace)
    })
}

/// Returns the directory holding Lathe's account indexes (collab, AI and git
/// host accounts).
///
/// Test builds get a scratch directory per test process instead. Tests sign
/// in fake users, and writing those to the real config directory put them in
/// the user's account menus.
pub fn account_indexes_dir() -> &'static PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        static TEST_ACCOUNT_INDEXES_DIR: OnceLock<PathBuf> = OnceLock::new();
        TEST_ACCOUNT_INDEXES_DIR.get_or_init(|| {
            env::temp_dir().join(format!("lathe-test-accounts-{}", std::process::id()))
        })
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        config_dir()
    }
}

/// Writes an account index through a temporary file and a rename. The indexes
/// are shared by every running Lathe instance, and one that read a half-written
/// file would parse it as empty and could save that over everyone's accounts.
pub fn write_account_index(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        std::fs::remove_file(&temporary).ok();
    })
}

/// Returns the path to the configuration directory used by Zed.
pub fn config_dir() -> &'static PathBuf {
    CONFIG_DIR.get_or_init(|| {
        if let Some(custom_dir) = CUSTOM_DATA_DIR.get() {
            custom_dir.join("config")
        } else if cfg!(target_os = "windows") {
            dirs::config_dir()
                .expect("failed to determine RoamingAppData directory")
                .join(APP_NAME)
        } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            if let Ok(flatpak_xdg_config) = std::env::var("FLATPAK_XDG_CONFIG_HOME") {
                flatpak_xdg_config.into()
            } else {
                dirs::config_dir().expect("failed to determine XDG_CONFIG_HOME directory")
            }
            .join(APP_NAME_LOWERCASE)
        } else {
            home_dir().join(".config").join(APP_NAME_LOWERCASE)
        }
    })
}

/// The data directory's name under `$XDG_DATA_HOME` outside Flatpak.
/// `~/.local/share/lathe` (and `lathe-beta`, ...) is where
/// script/install-fork-linux and auto-update put the app itself, and both
/// clear that folder on every reinstall or update.
pub const LINUX_DATA_DIR_NAME: &str = "lathe-data";

/// Returns the path to the data directory used by Zed.
pub fn data_dir() -> &'static PathBuf {
    CURRENT_DATA_DIR.get_or_init(|| {
        if let Some(custom_dir) = CUSTOM_DATA_DIR.get() {
            custom_dir.clone()
        } else if cfg!(target_os = "macos") {
            home_dir()
                .join("Library/Application Support")
                .join(APP_NAME)
        } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            if let Ok(flatpak_xdg_data) = std::env::var("FLATPAK_XDG_DATA_HOME") {
                PathBuf::from(flatpak_xdg_data).join(APP_NAME_LOWERCASE)
            } else {
                dirs::data_local_dir()
                    .expect("failed to determine XDG_DATA_HOME directory")
                    .join(LINUX_DATA_DIR_NAME)
            }
        } else if cfg!(target_os = "windows") {
            dirs::data_local_dir()
                .expect("failed to determine LocalAppData directory")
                .join(APP_NAME)
        } else {
            config_dir().clone() // Fallback
        }
    })
}

pub fn state_dir() -> &'static PathBuf {
    static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();
    STATE_DIR.get_or_init(|| {
        if cfg!(target_os = "macos") {
            return home_dir().join(".local").join("state").join(APP_NAME);
        }

        if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            return if let Ok(flatpak_xdg_state) = std::env::var("FLATPAK_XDG_STATE_HOME") {
                flatpak_xdg_state.into()
            } else {
                dirs::state_dir().expect("failed to determine XDG_STATE_HOME directory")
            }
            .join(APP_NAME_LOWERCASE);
        } else {
            // Windows
            return dirs::data_local_dir()
                .expect("failed to determine LocalAppData directory")
                .join(APP_NAME);
        }
    })
}

/// Returns the path to the temp directory used by Zed.
pub fn temp_dir() -> &'static PathBuf {
    static TEMP_DIR: OnceLock<PathBuf> = OnceLock::new();
    TEMP_DIR.get_or_init(|| {
        if cfg!(target_os = "macos") {
            return dirs::cache_dir()
                .expect("failed to determine cachesDirectory directory")
                .join(APP_NAME);
        }

        if cfg!(target_os = "windows") {
            return dirs::cache_dir()
                .expect("failed to determine LocalAppData directory")
                .join(APP_NAME);
        }

        if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            return if let Ok(flatpak_xdg_cache) = std::env::var("FLATPAK_XDG_CACHE_HOME") {
                flatpak_xdg_cache.into()
            } else {
                dirs::cache_dir().expect("failed to determine XDG_CACHE_HOME directory")
            }
            .join(APP_NAME_LOWERCASE);
        }

        home_dir().join(".cache").join(APP_NAME_LOWERCASE)
    })
}

/// Returns the path to the hang traces directory.
pub fn hang_traces_dir() -> &'static PathBuf {
    static LOGS_DIR: OnceLock<PathBuf> = OnceLock::new();
    LOGS_DIR.get_or_init(|| data_dir().join("hang_traces"))
}

/// Returns the path to the logs directory.
pub fn logs_dir() -> &'static PathBuf {
    static LOGS_DIR: OnceLock<PathBuf> = OnceLock::new();
    LOGS_DIR.get_or_init(|| {
        if cfg!(target_os = "macos") {
            home_dir().join("Library/Logs").join(APP_NAME)
        } else {
            data_dir().join("logs")
        }
    })
}

/// Returns the path to the Zed server directory on this SSH host.
pub fn remote_server_state_dir() -> &'static PathBuf {
    static REMOTE_SERVER_STATE: OnceLock<PathBuf> = OnceLock::new();
    REMOTE_SERVER_STATE.get_or_init(|| data_dir().join("server_state"))
}

/// The release channel the log file names are suffixed with. Fixed by
/// [`set_log_file_channel`], or as unsuffixed by the first log file path
/// lookup if that comes first, so every path handed out agrees.
static LOG_FILE_CHANNEL: OnceLock<String> = OnceLock::new();

/// The channel whose log files keep their unsuffixed names.
const UNSUFFIXED_LOG_FILE_CHANNEL: &str = "stable";

/// Gives the log files of the running build names of their own when it isn't
/// a Stable build: `Lathe-beta.log` and `telemetry-beta.log` rather than
/// `Lathe.log` and `telemetry.log`.
///
/// Builds of every channel share [`logs_dir`]. Two running builds writing one
/// log file overwrite each other's lines, and each launch rotates the log and
/// truncates the telemetry log out from under the other build.
///
/// Characters that are not safe in a file name are replaced. Calling it again
/// with the same channel does nothing.
///
/// # Panics
///
/// Panics if the log file names were already fixed for another channel, by an
/// earlier call or by a log file path lookup made before any call.
pub fn set_log_file_channel(channel: &str) {
    fix_log_file_channel(&LOG_FILE_CHANNEL, channel);
}

fn fix_log_file_channel(channel_lock: &OnceLock<String>, channel: &str) {
    let sanitized = sanitize_path_component(channel);
    // `set` and the lookup's `get_or_init` race on the same `OnceLock`, so a
    // lookup on another thread either sees this channel or makes `set` fail
    // here; it can never cache a name that disagrees with later lookups.
    if let Err(sanitized) = channel_lock.set(sanitized) {
        let current = channel_lock.get().map_or("", String::as_str);
        if current != sanitized {
            panic!(
                "set_log_file_channel({sanitized:?}) called after the log file names were \
                 fixed for channel {current:?}"
            );
        }
    }
}

/// `stem` with the channel suffix from [`set_log_file_channel`], if any.
fn log_file_stem(stem: &str) -> String {
    log_file_stem_with_lock(&LOG_FILE_CHANNEL, stem)
}

fn log_file_stem_with_lock(channel_lock: &OnceLock<String>, stem: &str) -> String {
    log_file_stem_for_channel(stem, channel_lock.get_or_init(String::new))
}

fn log_file_stem_for_channel(stem: &str, channel: &str) -> String {
    match channel {
        "" | UNSUFFIXED_LOG_FILE_CHANNEL => stem.to_string(),
        channel => format!("{stem}-{channel}"),
    }
}

/// Returns the path to the log file, `Lathe.log` for Stable builds.
pub fn log_file() -> &'static PathBuf {
    static LOG_FILE: OnceLock<PathBuf> = OnceLock::new();
    LOG_FILE.get_or_init(|| logs_dir().join(format!("{}.log", log_file_stem(APP_NAME))))
}

/// Returns the path the previous log is rotated to, `Lathe.log.old` for
/// Stable builds.
pub fn old_log_file() -> &'static PathBuf {
    static OLD_LOG_FILE: OnceLock<PathBuf> = OnceLock::new();
    OLD_LOG_FILE.get_or_init(|| logs_dir().join(format!("{}.log.old", log_file_stem(APP_NAME))))
}

/// Returns the path to the telemetry log, `telemetry.log` for Stable builds.
pub fn telemetry_log_file() -> &'static PathBuf {
    static TELEMETRY_LOG_FILE: OnceLock<PathBuf> = OnceLock::new();
    TELEMETRY_LOG_FILE
        .get_or_init(|| logs_dir().join(format!("{}.log", log_file_stem("telemetry"))))
}

/// Returns the path to the database directory.
pub fn database_dir() -> &'static PathBuf {
    static DATABASE_DIR: OnceLock<PathBuf> = OnceLock::new();
    DATABASE_DIR.get_or_init(|| data_dir().join("db"))
}

/// Returns the path to the `settings.json` file.
pub fn settings_file() -> &'static PathBuf {
    static SETTINGS_FILE: OnceLock<PathBuf> = OnceLock::new();
    SETTINGS_FILE.get_or_init(|| config_dir().join("settings.json"))
}

/// Returns the path to the global settings file.
pub fn global_settings_file() -> &'static PathBuf {
    static GLOBAL_SETTINGS_FILE: OnceLock<PathBuf> = OnceLock::new();
    GLOBAL_SETTINGS_FILE.get_or_init(|| config_dir().join("global_settings.json"))
}

/// Returns the path to the `settings_backup.json` file.
pub fn settings_backup_file() -> &'static PathBuf {
    static SETTINGS_FILE: OnceLock<PathBuf> = OnceLock::new();
    SETTINGS_FILE.get_or_init(|| config_dir().join("settings_backup.json"))
}

/// Returns the path to the `keymap.json` file.
pub fn keymap_file() -> &'static PathBuf {
    static KEYMAP_FILE: OnceLock<PathBuf> = OnceLock::new();
    KEYMAP_FILE.get_or_init(|| config_dir().join("keymap.json"))
}

/// Returns the path to the `keymap_backup.json` file.
pub fn keymap_backup_file() -> &'static PathBuf {
    static KEYMAP_FILE: OnceLock<PathBuf> = OnceLock::new();
    KEYMAP_FILE.get_or_init(|| config_dir().join("keymap_backup.json"))
}

/// Returns the path to the `tasks.json` file.
pub fn tasks_file() -> &'static PathBuf {
    static TASKS_FILE: OnceLock<PathBuf> = OnceLock::new();
    TASKS_FILE.get_or_init(|| config_dir().join("tasks.json"))
}

/// Returns the path to the `debug.json` file.
pub fn debug_scenarios_file() -> &'static PathBuf {
    static DEBUG_SCENARIOS_FILE: OnceLock<PathBuf> = OnceLock::new();
    DEBUG_SCENARIOS_FILE.get_or_init(|| config_dir().join("debug.json"))
}

/// Returns the path to the user-global `AGENTS.md` file.
///
/// This file holds personal agent instructions that apply to every project the
/// user opens, and is loaded into the native Zed agent's system prompt.
pub fn agents_file() -> &'static PathBuf {
    static AGENTS_FILE: OnceLock<PathBuf> = OnceLock::new();
    AGENTS_FILE.get_or_init(|| config_dir().join("AGENTS.md"))
}

/// User-facing display form of the user-global `AGENTS.md` file path —
/// i.e. what a human should see in messages and prompts, with the
/// platform's native path separator and home/config directory shorthand.
///
/// Windows doesn't recognize `~` as the home directory, so the env-var
/// form (`%APPDATA%`) is used there instead. Note that this is the
/// *typical* location: a user with `XDG_CONFIG_HOME` set or running in a
/// Flatpak sandbox would see a different `agents_file()` at runtime than
/// this displays. The display string trades that precision for
/// readability in announcement copy.
#[cfg(target_os = "windows")]
pub const GLOBAL_AGENTS_FILE_DISPLAY: &str =
    const_format::concatcp!("%APPDATA%\\", APP_NAME, "\\AGENTS.md");
#[cfg(not(target_os = "windows"))]
pub const GLOBAL_AGENTS_FILE_DISPLAY: &str =
    const_format::concatcp!("~/.config/", APP_NAME_LOWERCASE, "/AGENTS.md");

/// Returns the path to the extensions directory.
///
/// This is where installed extensions are stored.
pub fn extensions_dir() -> &'static PathBuf {
    static EXTENSIONS_DIR: OnceLock<PathBuf> = OnceLock::new();
    EXTENSIONS_DIR.get_or_init(|| data_dir().join("extensions"))
}

/// Returns the path to the extensions directory.
///
/// This is where installed extensions are stored on a remote.
pub fn remote_extensions_dir() -> &'static PathBuf {
    static EXTENSIONS_DIR: OnceLock<PathBuf> = OnceLock::new();
    EXTENSIONS_DIR.get_or_init(|| data_dir().join("remote_extensions"))
}

/// Returns the path to the extensions directory.
///
/// This is where installed extensions are stored on a remote.
pub fn remote_extensions_uploads_dir() -> &'static PathBuf {
    static UPLOAD_DIR: OnceLock<PathBuf> = OnceLock::new();
    UPLOAD_DIR.get_or_init(|| remote_extensions_dir().join("uploads"))
}

/// Returns the path to the themes directory.
///
/// This is where themes that are not provided by extensions are stored.
pub fn themes_dir() -> &'static PathBuf {
    static THEMES_DIR: OnceLock<PathBuf> = OnceLock::new();
    THEMES_DIR.get_or_init(|| config_dir().join("themes"))
}

/// Returns the path to the snippets directory.
pub fn snippets_dir() -> &'static PathBuf {
    static SNIPPETS_DIR: OnceLock<PathBuf> = OnceLock::new();
    SNIPPETS_DIR.get_or_init(|| config_dir().join("snippets"))
}

/// Returns the path to the contexts directory.
///
/// This is where the prompts for use with the Assistant are stored.
pub fn prompts_dir() -> &'static PathBuf {
    static PROMPTS_DIR: OnceLock<PathBuf> = OnceLock::new();
    PROMPTS_DIR.get_or_init(|| {
        if cfg!(target_os = "macos") {
            config_dir().join("prompts")
        } else {
            data_dir().join("prompts")
        }
    })
}

/// Returns the path to the prompt templates directory.
///
/// This is where the prompt templates for core features can be overridden with templates.
///
/// # Arguments
///
/// * `dev_mode` - If true, assumes the current working directory is the Zed repository.
pub fn prompt_overrides_dir(repo_path: Option<&Path>) -> PathBuf {
    if let Some(path) = repo_path {
        let dev_path = path.join("assets").join("prompts");
        if dev_path.exists() {
            return dev_path;
        }
    }

    static PROMPT_TEMPLATES_DIR: OnceLock<PathBuf> = OnceLock::new();
    PROMPT_TEMPLATES_DIR
        .get_or_init(|| {
            if cfg!(target_os = "macos") {
                config_dir().join("prompt_overrides")
            } else {
                data_dir().join("prompt_overrides")
            }
        })
        .clone()
}

/// Returns the path to the languages directory.
///
/// This is where language servers are downloaded to for languages built-in to Zed.
pub fn languages_dir() -> &'static PathBuf {
    static LANGUAGES_DIR: OnceLock<PathBuf> = OnceLock::new();
    LANGUAGES_DIR.get_or_init(|| data_dir().join("languages"))
}

/// Returns the path to the debug adapters directory
///
/// This is where debug adapters are downloaded to for DAPs that are built-in to Zed.
pub fn debug_adapters_dir() -> &'static PathBuf {
    static DEBUG_ADAPTERS_DIR: OnceLock<PathBuf> = OnceLock::new();
    DEBUG_ADAPTERS_DIR.get_or_init(|| data_dir().join("debug_adapters"))
}

/// Returns the path to the external agents directory
///
/// This is where agent servers are downloaded to
pub fn external_agents_dir() -> &'static PathBuf {
    static EXTERNAL_AGENTS_DIR: OnceLock<PathBuf> = OnceLock::new();
    EXTERNAL_AGENTS_DIR.get_or_init(|| data_dir().join("external_agents"))
}

/// Returns the path to the Copilot directory.
pub fn copilot_dir() -> &'static PathBuf {
    static COPILOT_DIR: OnceLock<PathBuf> = OnceLock::new();
    COPILOT_DIR.get_or_init(|| data_dir().join("copilot"))
}

/// Returns the path to the default Prettier directory.
pub fn default_prettier_dir() -> &'static PathBuf {
    static DEFAULT_PRETTIER_DIR: OnceLock<PathBuf> = OnceLock::new();
    DEFAULT_PRETTIER_DIR.get_or_init(|| data_dir().join("prettier"))
}

/// Returns the path to the remote server binaries directory.
pub fn remote_servers_dir() -> &'static PathBuf {
    static REMOTE_SERVERS_DIR: OnceLock<PathBuf> = OnceLock::new();
    REMOTE_SERVERS_DIR.get_or_init(|| data_dir().join("remote_servers"))
}

/// Returns the relative path to a `.zed` folder within a project.
pub fn local_settings_folder_name() -> &'static str {
    ".zed"
}

/// Returns the relative path to a `.vscode` folder within a project.
pub fn local_vscode_folder_name() -> &'static str {
    ".vscode"
}

/// Returns the relative path to a `settings.json` file within a project.
pub fn local_settings_file_relative_path() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".zed/settings.json").unwrap());
    *CACHED
}

/// Returns the relative path to a `tasks.json` file within a project.
pub fn local_tasks_file_relative_path() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".zed/tasks.json").unwrap());
    *CACHED
}

/// Returns the relative path to a `.vscode/tasks.json` file within a project.
pub fn local_vscode_tasks_file_relative_path() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".vscode/tasks.json").unwrap());
    *CACHED
}

pub fn debug_task_file_name() -> &'static str {
    "debug.json"
}

pub fn task_file_name() -> &'static str {
    "tasks.json"
}

/// Returns the relative path to a `debug.json` file within a project.
/// .zed/debug.json
pub fn local_debug_file_relative_path() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".zed/debug.json").unwrap());
    *CACHED
}

/// Returns the relative path to a `.vscode/launch.json` file within a project.
pub fn local_vscode_launch_file_relative_path() -> &'static RelPath {
    static CACHED: LazyLock<&'static RelPath> =
        LazyLock::new(|| RelPath::from_unix_str(".vscode/launch.json").unwrap());
    *CACHED
}

pub fn user_ssh_config_file() -> PathBuf {
    home_dir().join(".ssh/config")
}

pub fn global_ssh_config_file() -> Option<&'static Path> {
    if cfg!(windows) {
        None
    } else {
        Some(Path::new("/etc/ssh/ssh_config"))
    }
}

/// Returns candidate paths for the vscode user settings file
pub fn vscode_settings_file_paths() -> Vec<PathBuf> {
    let mut paths = vscode_user_data_paths();
    for path in paths.iter_mut() {
        path.push("User/settings.json");
    }
    paths
}

/// Returns candidate paths for the cursor user settings file
pub fn cursor_settings_file_paths() -> Vec<PathBuf> {
    let mut paths = cursor_user_data_paths();
    for path in paths.iter_mut() {
        path.push("User/settings.json");
    }
    paths
}

fn vscode_user_data_paths() -> Vec<PathBuf> {
    // https://github.com/microsoft/vscode/blob/23e7148cdb6d8a27f0109ff77e5b1e019f8da051/src/vs/platform/environment/node/userDataPath.ts#L45
    const VSCODE_PRODUCT_NAMES: &[&str] = &[
        "Code",
        "Code - Insiders",
        "Code - OSS",
        "VSCodium",
        "VSCodium - Insiders",
        "Code Dev",
        "Code - OSS Dev",
        "code-oss-dev",
    ];
    let mut paths = Vec::new();
    if let Ok(portable_path) = env::var("VSCODE_PORTABLE") {
        paths.push(Path::new(&portable_path).join("user-data"));
    }
    if let Ok(vscode_appdata) = env::var("VSCODE_APPDATA") {
        for product_name in VSCODE_PRODUCT_NAMES {
            paths.push(Path::new(&vscode_appdata).join(product_name));
        }
    }
    for product_name in VSCODE_PRODUCT_NAMES {
        add_vscode_user_data_paths(&mut paths, product_name);
    }
    paths
}

fn cursor_user_data_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    add_vscode_user_data_paths(&mut paths, "Cursor");
    paths
}

fn add_vscode_user_data_paths(paths: &mut Vec<PathBuf>, product_name: &str) {
    if cfg!(target_os = "macos") {
        paths.push(
            home_dir()
                .join("Library/Application Support")
                .join(product_name),
        );
    } else if cfg!(target_os = "windows") {
        if let Some(data_local_dir) = dirs::data_local_dir() {
            paths.push(data_local_dir.join(product_name));
        }
        if let Some(data_dir) = dirs::data_dir() {
            paths.push(data_dir.join(product_name));
        }
    } else {
        paths.push(
            dirs::config_dir()
                .unwrap_or(home_dir().join(".config"))
                .join(product_name),
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn global_gitignore_path() -> Option<PathBuf> {
    Some(home_dir().join(".config").join("git").join("ignore"))
}

#[cfg(not(any(test, feature = "test-support")))]
pub fn global_gitignore_path() -> Option<PathBuf> {
    static GLOBAL_GITIGNORE_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    GLOBAL_GITIGNORE_PATH
        .get_or_init(::ignore::gitignore::gitconfig_excludes_path)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_account_indexes_stay_out_of_config_dir_in_tests() {
        assert_ne!(account_indexes_dir(), config_dir());
        assert!(account_indexes_dir().starts_with(env::temp_dir()));
    }

    #[test]
    fn test_log_file_names_are_suffixed_except_on_stable() {
        assert_eq!(log_file_stem_for_channel("Lathe", ""), "Lathe");
        assert_eq!(log_file_stem_for_channel("Lathe", "stable"), "Lathe");
        assert_eq!(log_file_stem_for_channel("Lathe", "beta"), "Lathe-beta");
        assert_eq!(
            log_file_stem_for_channel("telemetry", "nightly"),
            "telemetry-nightly"
        );
    }

    #[test]
    fn test_log_file_channel_set_before_lookup_suffixes_every_log_file() {
        let channel_lock = OnceLock::new();
        fix_log_file_channel(&channel_lock, "beta");
        assert_eq!(
            log_file_stem_with_lock(&channel_lock, APP_NAME),
            "Lathe-beta"
        );
        assert_eq!(
            log_file_stem_with_lock(&channel_lock, "telemetry"),
            "telemetry-beta"
        );

        let stable_lock = OnceLock::new();
        fix_log_file_channel(&stable_lock, "stable");
        assert_eq!(log_file_stem_with_lock(&stable_lock, APP_NAME), "Lathe");
        assert_eq!(
            log_file_stem_with_lock(&stable_lock, "telemetry"),
            "telemetry"
        );
    }

    #[test]
    fn test_log_file_channel_is_sanitized() {
        let channel_lock = OnceLock::new();
        fix_log_file_channel(&channel_lock, "../beta");
        assert_eq!(
            log_file_stem_with_lock(&channel_lock, APP_NAME),
            "Lathe----beta"
        );
    }

    #[test]
    fn test_setting_the_same_log_file_channel_again_is_allowed() {
        let channel_lock = OnceLock::new();
        fix_log_file_channel(&channel_lock, "beta");
        log_file_stem_with_lock(&channel_lock, APP_NAME);
        fix_log_file_channel(&channel_lock, "beta");
        assert_eq!(
            log_file_stem_with_lock(&channel_lock, APP_NAME),
            "Lathe-beta"
        );
    }

    #[test]
    #[should_panic(expected = "fixed for channel \"\"")]
    fn test_setting_log_file_channel_after_a_lookup_panics() {
        let channel_lock = OnceLock::new();
        assert_eq!(log_file_stem_with_lock(&channel_lock, APP_NAME), "Lathe");
        fix_log_file_channel(&channel_lock, "beta");
    }

    #[test]
    #[should_panic(expected = "fixed for channel \"beta\"")]
    fn test_changing_log_file_channel_panics() {
        let channel_lock = OnceLock::new();
        fix_log_file_channel(&channel_lock, "beta");
        fix_log_file_channel(&channel_lock, "nightly");
    }

    #[test]
    fn test_sanitize_path_component_replaces_unsafe_characters() {
        assert_eq!(sanitize_path_component("beta"), "beta");
        assert_eq!(sanitize_path_component("my_channel-2"), "my_channel-2");
        assert_eq!(sanitize_path_component("../beta"), "---beta");
        assert_eq!(sanitize_path_component("a/b\\c d"), "a-b-c-d");
        assert_eq!(sanitize_path_component(""), "");
    }
}
