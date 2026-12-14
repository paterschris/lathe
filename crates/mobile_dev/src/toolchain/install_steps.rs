//! The steps of the managed Android install: JDK, command-line tools, licenses and SDK packages.

use super::*;

pub(super) async fn install_jdk(
    http: &Arc<dyn HttpClient>,
    root: &Path,
    tx: &channel::Sender<InstallEvent>,
) -> Result<PathBuf> {
    let os = match consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        other => bail!("managed JDK install is not supported on {other}"),
    };
    let arch = match consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x64",
        other => bail!("managed JDK install is not supported on {other}"),
    };

    send_line(tx, "JDK 17: resolving latest Azul Zulu release...").await;
    let metadata_url = format!(
        "https://api.azul.com/metadata/v1/zulu/packages/?java_version=17&os={os}&arch={arch}\
         &archive_type=tar.gz&java_package_type=jdk&javafx_bundled=false\
         &latest=true&release_status=ga"
    );
    let mut response = http
        .get(&metadata_url, Default::default(), true)
        .await
        .context("querying Azul metadata API")?;
    if !response.status().is_success() {
        bail!("Azul metadata API returned {}", response.status());
    }
    let mut body = String::new();
    response
        .body_mut()
        .read_to_string(&mut body)
        .await
        .context("reading Azul metadata response")?;
    let mut packages: Vec<ZuluPackage> =
        serde_json::from_str(&body).context("parsing Azul metadata response")?;
    // `latest=true` can surface Azul's CRaC-enabled builds first; prefer the
    // standard JDK when one is in the result set.
    packages.sort_by_key(|package| package.name.contains("-crac-"));
    let package = packages
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Azul metadata API returned no JDK 17 packages"))?;

    send_line(tx, format!("JDK 17: downloading {}...", package.name)).await;
    let mut response = http
        .get(&package.download_url, Default::default(), true)
        .await
        .context("downloading Zulu JDK tarball")?;
    if !response.status().is_success() {
        bail!("JDK download returned {}", response.status());
    }

    let jdk_dir = root.join("jdk");
    // Clear any partial extraction from an earlier failed attempt.
    smol::fs::remove_dir_all(&jdk_dir).await.ok();
    smol::fs::create_dir_all(&jdk_dir)
        .await
        .context("creating jdk directory")?;

    send_line(tx, "JDK 17: extracting...").await;
    let decompressed = GzipDecoder::new(BufReader::new(response.body_mut()));
    Archive::new(decompressed)
        .unpack(&jdk_dir)
        .await
        .context("extracting Zulu JDK tarball")?;

    let home = find_java_home(&jdk_dir)
        .ok_or_else(|| anyhow!("extracted JDK has no bin/java under {}", jdk_dir.display()))?;
    send_line(tx, format!("JDK 17: installed at {}", home.display())).await;
    Ok(home)
}

pub(super) async fn install_cmdline_tools(
    http: &Arc<dyn HttpClient>,
    sdk: &Path,
    tx: &channel::Sender<InstallEvent>,
) -> Result<()> {
    let os = match consts::OS {
        "macos" => "mac",
        "linux" => "linux",
        other => bail!("managed SDK install is not supported on {other}"),
    };
    let url = format!(
        "https://dl.google.com/android/repository/commandlinetools-{os}-{CMDLINE_TOOLS_BUILD}_latest.zip"
    );

    send_line(tx, "Command-line tools: downloading...").await;
    let mut response = http
        .get(&url, Default::default(), true)
        .await
        .context("downloading Android command-line tools")?;
    if !response.status().is_success() {
        bail!("command-line tools download returned {}", response.status());
    }

    let staging = sdk.join("cmdline-tools-staging");
    smol::fs::remove_dir_all(&staging).await.ok();
    smol::fs::create_dir_all(&staging)
        .await
        .context("creating cmdline-tools staging directory")?;

    send_line(tx, "Command-line tools: extracting...").await;
    extract_zip(&staging, response.body_mut())
        .await
        .context("extracting command-line tools zip")?;

    // The zip's single root folder is `cmdline-tools/`; sdkmanager insists on
    // living at `cmdline-tools/latest/`.
    let latest = sdk.join("cmdline-tools/latest");
    smol::fs::remove_dir_all(&latest).await.ok();
    smol::fs::create_dir_all(
        latest
            .parent()
            .context("cmdline-tools path has no parent")?,
    )
    .await
    .context("creating cmdline-tools directory")?;
    smol::fs::rename(staging.join("cmdline-tools"), &latest)
        .await
        .context("moving command-line tools into place")?;
    smol::fs::remove_dir_all(&staging).await.ok();

    send_line(
        tx,
        format!("Command-line tools: installed at {}", latest.display()),
    )
    .await;
    Ok(())
}

pub(super) async fn accept_licenses(
    sdkmanager: &Path,
    sdk_root: &Path,
    java_home: &Path,
    tx: &channel::Sender<InstallEvent>,
) -> Result<()> {
    send_line(tx, "Licenses: accepting SDK package licenses...").await;
    let mut child = new_command(sdkmanager)
        .arg(format!("--sdk_root={}", sdk_root.display()))
        .arg("--licenses")
        .env("JAVA_HOME", java_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning sdkmanager --licenses")?;

    if let Some(mut stdin) = child.stdin.take() {
        // One "y" per license prompt; extras are ignored once the prompt
        // stream ends.
        stdin.write_all("y\n".repeat(100).as_bytes()).await.ok();
        stdin.close().await.ok();
    }

    // Drain both pipes so the child never blocks on a full pipe; the license
    // text itself is noise, so it isn't forwarded to the panel.
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let drain = smol::spawn(async move {
        if let Some(mut stdout) = stdout {
            let mut sink = String::new();
            stdout.read_to_string(&mut sink).await.ok();
        }
        let mut stderr_text = String::new();
        if let Some(mut stderr) = stderr {
            stderr.read_to_string(&mut stderr_text).await.ok();
        }
        stderr_text
    });

    let status = child
        .status()
        .await
        .context("waiting for sdkmanager --licenses")?;
    let stderr_text = drain.await;
    if status.success() {
        send_line(tx, "Licenses: accepted").await;
        Ok(())
    } else {
        bail!(
            "sdkmanager --licenses exited with {status}: {}",
            stderr_text.trim()
        );
    }
}

pub(super) async fn install_sdk_packages(
    sdkmanager: &Path,
    sdk_root: &Path,
    java_home: &Path,
    tx: &channel::Sender<InstallEvent>,
) -> Result<()> {
    send_line(
        tx,
        format!("SDK packages: installing {}...", SDK_PACKAGES.join(", ")),
    )
    .await;
    let mut child = new_command(sdkmanager)
        .arg(format!("--sdk_root={}", sdk_root.display()))
        .args(SDK_PACKAGES)
        .env("JAVA_HOME", java_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning sdkmanager")?;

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
            // sdkmanager redraws a `[==== ] NN%` bar with carriage returns;
            // forward only the final state of each redraw to keep the panel
            // log readable.
            let line = line.rsplit('\r').next().unwrap_or(&line).trim().to_string();
            if !line.is_empty() {
                send_line(tx, line).await;
            }
        }
    }

    let status = child.status().await.context("waiting for sdkmanager")?;
    let stderr_text = stderr_task.await;
    if status.success() {
        send_line(tx, "SDK packages: installed").await;
        Ok(())
    } else {
        bail!("sdkmanager exited with {status}: {}", stderr_text.trim());
    }
}
