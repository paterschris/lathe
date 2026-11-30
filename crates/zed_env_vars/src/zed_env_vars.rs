pub use env_var::{EnvVar, bool_env_var, env_var};
use std::sync::LazyLock;

/// Whether Zed is running in stateless mode.
/// When true, Zed will use in-memory databases instead of persistent storage.
pub static ZED_STATELESS: LazyLock<bool> = bool_env_var!("ZED_STATELESS");

/// Set by release smoke tests and CI launches so they are not counted as installs.
pub static LATHE_NO_USAGE_PING: LazyLock<bool> = bool_env_var!("LATHE_NO_USAGE_PING");
