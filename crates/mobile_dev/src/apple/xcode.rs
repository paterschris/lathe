//! Detecting Xcode, iOS simulator runtimes and CocoaPods, and installing the iOS runtime.

use super::*;

/// What the Apple toolchain probe found. Everything here is Apple-managed
/// (there is no Lathe-managed install like the Android side), so present
/// components always report [`ComponentStatus::System`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppleToolchainStatus {
    /// Full Xcode. The standalone Command Line Tools also answer
    /// `xcode-select -p` but cannot build iOS apps, so they count as missing.
    pub xcode: ComponentStatus,
    /// First line of `xcodebuild -version`, e.g. "Xcode 26.6".
    pub xcode_version: Option<SharedString>,
    /// At least one installed iOS simulator runtime.
    pub ios_runtime: ComponentStatus,
    /// CocoaPods, which `expo run:ios` invokes during prebuild.
    pub cocoapods: ComponentStatus,
}

impl AppleToolchainStatus {
    pub fn all_present(&self) -> bool {
        self.xcode.is_present() && self.ios_runtime.is_present() && self.cocoapods.is_present()
    }
}

pub async fn detect() -> AppleToolchainStatus {
    let xcode = detect_xcode().await;
    let (xcode_version, ios_runtime) = match &xcode {
        ComponentStatus::Missing => (None, ComponentStatus::Missing),
        _ => (xcodebuild_version().await, detect_ios_runtime().await),
    };
    AppleToolchainStatus {
        xcode,
        xcode_version,
        ios_runtime,
        cocoapods: detect_cocoapods(),
    }
}

async fn detect_xcode() -> ComponentStatus {
    let Ok(output) = new_command("xcode-select").arg("-p").output().await else {
        return ComponentStatus::Missing;
    };
    if !output.status.success() {
        return ComponentStatus::Missing;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if path.join("Platforms/iPhoneOS.platform").is_dir() {
        ComponentStatus::System(path)
    } else {
        ComponentStatus::Missing
    }
}

async fn xcodebuild_version() -> Option<SharedString> {
    let output = new_command("xcodebuild")
        .arg("-version")
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .map(|line| SharedString::from(line.trim().to_string()))
}

#[derive(Deserialize)]
struct SimctlRuntimes {
    runtimes: Vec<SimctlRuntime>,
}

#[derive(Deserialize)]
struct SimctlRuntime {
    pub(super) name: String,
    #[serde(default, rename = "isAvailable")]
    pub(super) is_available: bool,
    #[serde(rename = "runtimeRoot")]
    runtime_root: Option<String>,
}

async fn detect_ios_runtime() -> ComponentStatus {
    let Ok(output) = new_command("xcrun")
        .arg("simctl")
        .arg("list")
        .arg("runtimes")
        .arg("--json")
        .output()
        .await
    else {
        return ComponentStatus::Missing;
    };
    if !output.status.success() {
        return ComponentStatus::Missing;
    }
    let Ok(parsed) = serde_json::from_slice::<SimctlRuntimes>(&output.stdout) else {
        return ComponentStatus::Missing;
    };
    parsed
        .runtimes
        .into_iter()
        .find(|runtime| runtime.is_available && runtime.name.starts_with("iOS"))
        .map(|runtime| {
            ComponentStatus::System(PathBuf::from(runtime.runtime_root.unwrap_or_default()))
        })
        .unwrap_or(ComponentStatus::Missing)
}

fn detect_cocoapods() -> ComponentStatus {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("pod"))
                .collect()
        })
        .unwrap_or_default();
    // Homebrew's install dirs, in case Lathe was launched with a minimal
    // GUI-app PATH that doesn't include them.
    candidates.push(PathBuf::from("/opt/homebrew/bin/pod"));
    candidates.push(PathBuf::from("/usr/local/bin/pod"));
    candidates
        .into_iter()
        .find(|pod| pod.is_file())
        .map(ComponentStatus::System)
        .unwrap_or(ComponentStatus::Missing)
}

/// One running `xcodebuild -downloadPlatform iOS` plus a receiver for its
/// progress lines. Xcode itself cannot be installed this way (it comes from
/// the App Store or developer.apple.com), but the simulator runtime can.
/// Like [`crate::toolchain::InstallSession`], the download keeps running if
/// the panel is dropped mid-way so a nearly-finished multi-GB fetch isn't
/// thrown away.
pub struct RuntimeInstallSession {
    pub(super) events: channel::Receiver<InstallEvent>,
}

impl RuntimeInstallSession {
    pub fn spawn() -> Self {
        let (tx, rx) = channel::unbounded::<InstallEvent>();
        smol::spawn(async move {
            let outcome = match run_runtime_install(&tx).await {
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

async fn run_runtime_install(tx: &channel::Sender<InstallEvent>) -> Result<()> {
    send_line(tx, "iOS runtime: starting download via xcodebuild...").await;
    let mut child = new_command("xcodebuild")
        .arg("-downloadPlatform")
        .arg("iOS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning xcodebuild -downloadPlatform iOS")?;

    let stderr = child.stderr.take();
    let stderr_task = smol::spawn(async move {
        let mut collected = String::new();
        if let Some(mut stderr) = stderr {
            stderr.read_to_string(&mut collected).await.ok();
        }
        collected
    });

    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next().await {
            let Ok(line) = line else { break };
            // xcodebuild redraws its progress line with carriage returns;
            // forward only the final state of each redraw.
            let line = line.rsplit('\r').next().unwrap_or(&line).trim().to_string();
            if !line.is_empty() {
                send_line(tx, line).await;
            }
        }
    }

    let status = child
        .status()
        .await
        .context("waiting for xcodebuild -downloadPlatform")?;
    let stderr_text = stderr_task.await;
    if status.success() {
        send_line(tx, "iOS runtime: installed").await;
        Ok(())
    } else {
        bail!(
            "xcodebuild -downloadPlatform exited with {status}: {}",
            stderr_text.trim()
        );
    }
}
