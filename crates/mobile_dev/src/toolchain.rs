//! Managed Android toolchain: detection and first-run install of JDK 17
//! (Azul Zulu) and the Android SDK into a Lathe-managed directory, so local
//! Android builds work without an Android Studio install or shell profile
//! setup. Mirrors how `node_runtime` manages its Node.js download.
//!
//! Layout under [`managed_root`] (`~/.lathe/android_toolchain`):
//! - `jdk/<zulu release>/` (JAVA_HOME is the folder containing `bin/java`;
//!   on macOS that's the tarball's `Contents/Home`)
//! - `sdk/` (ANDROID_HOME: `cmdline-tools/latest/`, `platform-tools/`,
//!   `platforms/`, `build-tools/`, `licenses/`)

use std::env::consts;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use async_compression::futures::bufread::GzipDecoder;
use async_tar::Archive;
use futures::io::{AsyncBufReadExt, BufReader};
use futures::stream::StreamExt as _;
use futures::{AsyncReadExt as _, AsyncWriteExt as _};
use gpui::SharedString;
use http_client::HttpClient;
use serde::Deserialize;
use smol::channel;
use util::archive::extract_zip;
use util::command::{Stdio, new_command};

mod install_steps;

use install_steps::{accept_licenses, install_cmdline_tools, install_jdk, install_sdk_packages};

/// Pinned Android command-line tools build (the `_latest` alias moves, the
/// numbered artifact does not). https://developer.android.com/studio
const CMDLINE_TOOLS_BUILD: &str = "11076708";

/// Matches the component table in docs/mobile-development.md. The NDK is
/// deliberately absent: with licenses accepted, gradle fetches the exact NDK
/// revision the project pins on first build.
const SDK_PACKAGES: &[&str] = &[
    "platform-tools",
    "platforms;android-35",
    "build-tools;35.0.0",
];

/// Android's command-line tools ship as `.bat` launchers on Windows and as
/// extensionless shell scripts everywhere else, while the SDK's own binaries
/// take the host's executable suffix. Every lookup here probes the file on
/// disk, so a missing suffix does not fail loudly: the component simply reads
/// as absent and the panel reports an uninstalled toolchain.
pub(crate) fn tool_script(name: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{name}.bat")
    } else {
        name.to_string()
    }
}

pub(crate) fn tool_binary(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn sdkmanager_relative() -> String {
    format!("cmdline-tools/latest/bin/{}", tool_script("sdkmanager"))
}

fn platform_tools_adb() -> String {
    format!("platform-tools/{}", tool_binary("adb"))
}

pub fn managed_root() -> PathBuf {
    // NOT under data_dir(): on macOS that is "~/Library/Application Support",
    // and the Android SDK does not work from a path containing spaces (the
    // sdkmanager launcher mis-splits its own classpath and dies with
    // "Could not find or load main class Support....").
    paths::home_dir().join(".lathe/android_toolchain")
}

fn managed_sdk_root() -> PathBuf {
    managed_root().join("sdk")
}

/// The managed adb binary, when the managed platform-tools are installed.
/// Callers fall back to `adb` on PATH.
pub fn managed_adb_path() -> Option<PathBuf> {
    let adb = managed_sdk_root().join(platform_tools_adb());
    adb.is_file().then_some(adb)
}

/// The Android SDK directory that has the command-line tools (`sdkmanager` /
/// `avdmanager`): the Lathe-managed SDK if present, else a system SDK. Used to
/// install packages and create AVDs.
pub fn sdk_dir() -> Option<PathBuf> {
    let managed = managed_sdk_root();
    if managed.join(sdkmanager_relative()).is_file() {
        return Some(managed);
    }
    system_sdk_dir()
}

/// Every known Android SDK directory (managed first, then system), for callers
/// that want to locate a binary in whichever SDK actually has it (e.g. the
/// `emulator`, which may live in the managed SDK, a system SDK, or neither).
pub fn sdk_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let managed = managed_sdk_root();
    if managed.is_dir() {
        dirs.push(managed);
    }
    if let Some(system) = system_sdk_dir()
        && !dirs.contains(&system)
    {
        dirs.push(system);
    }
    // The default Android Studio location, even when it isn't a "complete"
    // SDK yet (system_sdk_dir requires cmdline-tools or adb to be present).
    if let Some(home) = std::env::var_os("HOME") {
        let default = PathBuf::from(home).join("Library/Android/sdk");
        if default.is_dir() && !dirs.contains(&default) {
            dirs.push(default);
        }
    }
    dirs
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentStatus {
    /// Installed in the Lathe-managed directory; the path is the component's
    /// root (JAVA_HOME, ANDROID_HOME, binary, or license file).
    Managed(PathBuf),
    /// Found outside the managed directory (env var or platform default).
    System(PathBuf),
    Missing,
}

impl ComponentStatus {
    pub fn is_present(&self) -> bool {
        !matches!(self, ComponentStatus::Missing)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainStatus {
    pub jdk: ComponentStatus,
    pub sdk: ComponentStatus,
    pub platform_tools: ComponentStatus,
    pub licenses: ComponentStatus,
}

impl ToolchainStatus {
    pub fn all_present(&self) -> bool {
        self.jdk.is_present()
            && self.sdk.is_present()
            && self.platform_tools.is_present()
            && self.licenses.is_present()
    }
}

/// Synchronous filesystem probing; call from a background thread.
pub fn detect() -> ToolchainStatus {
    let jdk = if let Some(home) = find_java_home(&managed_root().join("jdk")) {
        ComponentStatus::Managed(home)
    } else if let Some(home) = std::env::var_os("JAVA_HOME")
        .map(PathBuf::from)
        .filter(|home| home.join(format!("bin/{}", tool_binary("java"))).is_file())
    {
        ComponentStatus::System(home)
    } else {
        ComponentStatus::Missing
    };

    let managed_sdk = managed_sdk_root();
    let managed_sdk_present = managed_sdk.join(sdkmanager_relative()).is_file();
    let (sdk_dir, managed) = if managed_sdk_present {
        (Some(managed_sdk), true)
    } else {
        (system_sdk_dir(), false)
    };

    let sdk = match &sdk_dir {
        Some(dir) if dir.join(sdkmanager_relative()).is_file() => {
            if managed {
                ComponentStatus::Managed(dir.clone())
            } else {
                ComponentStatus::System(dir.clone())
            }
        }
        _ => ComponentStatus::Missing,
    };

    let component_in_sdk = |relative: &str| -> ComponentStatus {
        match &sdk_dir {
            Some(dir) if dir.join(relative).exists() => {
                if managed {
                    ComponentStatus::Managed(dir.join(relative))
                } else {
                    ComponentStatus::System(dir.join(relative))
                }
            }
            _ => ComponentStatus::Missing,
        }
    };

    ToolchainStatus {
        jdk,
        sdk,
        platform_tools: component_in_sdk(&platform_tools_adb()),
        licenses: component_in_sdk("licenses/android-sdk-license"),
    }
}

fn system_sdk_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|var| std::env::var_os(var).map(PathBuf::from))
        .collect();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Library/Android/sdk"));
        candidates.push(home.join("Android/Sdk"));
    }
    candidates.into_iter().find(|dir| {
        dir.join(sdkmanager_relative()).is_file() || dir.join(platform_tools_adb()).is_file()
    })
}

fn find_java_home(jdk_dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(jdk_dir).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        for candidate in [path.join("Contents/Home"), path.clone()] {
            if candidate
                .join(format!("bin/{}", tool_binary("java")))
                .is_file()
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// Env for build subprocesses so gradle/expo use the managed toolchain
/// without any shell profile setup. Empty when nothing is managed (system
/// toolchains are assumed to already be wired up by the user's shell).
pub fn build_env(status: Option<&ToolchainStatus>) -> Vec<(String, String)> {
    let Some(status) = status else {
        return Vec::new();
    };
    let mut env = Vec::new();
    let mut path_prepends: Vec<PathBuf> = Vec::new();

    if let ComponentStatus::Managed(home) = &status.jdk {
        env.push(("JAVA_HOME".to_string(), home.to_string_lossy().into_owned()));
        path_prepends.push(home.join("bin"));
    }
    if let ComponentStatus::Managed(sdk) = &status.sdk {
        let sdk_str = sdk.to_string_lossy().into_owned();
        env.push(("ANDROID_HOME".to_string(), sdk_str.clone()));
        env.push(("ANDROID_SDK_ROOT".to_string(), sdk_str));
        path_prepends.push(sdk.join("platform-tools"));
        path_prepends.push(sdk.join("cmdline-tools/latest/bin"));
    }
    if !path_prepends.is_empty() {
        let path = path_prepends
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .chain(std::env::var("PATH").ok())
            .collect::<Vec<_>>()
            .join(":");
        env.push(("PATH".to_string(), path));
    }
    env
}

#[derive(Clone, Debug)]
pub enum InstallEvent {
    Line(SharedString),
    Finished(InstallOutcome),
}

#[derive(Clone, Debug)]
pub enum InstallOutcome {
    Success,
    Failure(SharedString),
}

/// One running toolchain install plus a receiver for its progress lines.
/// The work is a sequence of steps
/// (two downloads, then sdkmanager runs), so a single task drives it all.
pub struct InstallSession {
    events: channel::Receiver<InstallEvent>,
}

impl InstallSession {
    pub fn spawn(http: Arc<dyn HttpClient>) -> Self {
        let (tx, rx) = channel::unbounded::<InstallEvent>();
        smol::spawn(async move {
            let outcome = match run_install(http, &tx).await {
                Ok(()) => InstallOutcome::Success,
                Err(err) => InstallOutcome::Failure(SharedString::from(format!("{err:#}"))),
            };
            tx.send(InstallEvent::Finished(outcome)).await.ok();
        })
        .detach();
        Self { events: rx }
    }

    pub fn events(&self) -> channel::Receiver<InstallEvent> {
        self.events.clone()
    }
}

pub(crate) async fn send_line(tx: &channel::Sender<InstallEvent>, line: impl Into<SharedString>) {
    tx.send(InstallEvent::Line(line.into())).await.ok();
}

async fn run_install(http: Arc<dyn HttpClient>, tx: &channel::Sender<InstallEvent>) -> Result<()> {
    let root = managed_root();
    smol::fs::create_dir_all(&root)
        .await
        .context("creating managed toolchain directory")?;

    let java_home = match detect().jdk {
        ComponentStatus::Managed(home) | ComponentStatus::System(home) => {
            send_line(tx, format!("JDK 17: found at {}", home.display())).await;
            home
        }
        ComponentStatus::Missing => install_jdk(&http, &root, tx).await?,
    };

    let sdk = managed_sdk_root();
    if sdk.join(sdkmanager_relative()).is_file() {
        send_line(tx, "Command-line tools: already installed").await;
    } else if system_sdk_dir().is_some_and(|dir| dir.join(sdkmanager_relative()).is_file()) {
        // A full system SDK exists; installing a second managed one would
        // just waste disk and shadow it.
        send_line(
            tx,
            "Command-line tools: found in system SDK; skipping managed install",
        )
        .await;
    } else {
        install_cmdline_tools(&http, &sdk, tx).await?;
    }

    // Re-detect: the sdkmanager we drive below may be the system one.
    let status = detect();
    let Some(sdk_root) = (match &status.sdk {
        ComponentStatus::Managed(dir) | ComponentStatus::System(dir) => Some(dir.clone()),
        ComponentStatus::Missing => None,
    }) else {
        bail!("sdkmanager unavailable after command-line tools install");
    };
    let sdkmanager = sdk_root.join(sdkmanager_relative());

    accept_licenses(&sdkmanager, &sdk_root, &java_home, tx).await?;
    install_sdk_packages(&sdkmanager, &sdk_root, &java_home, tx).await?;

    send_line(
        tx,
        "NDK: not preinstalled; gradle downloads the project's pinned revision on first build",
    )
    .await;
    send_line(tx, "Toolchain install complete").await;
    Ok(())
}

#[derive(Deserialize)]
struct ZuluPackage {
    name: String,
    download_url: String,
}

#[cfg(test)]
mod tests;
