//! The desktop's identity, name and paired devices, as stored between launches.

use super::*;

/// "Lathe Beta on Chris's MacBook Pro". Each channel pairs separately, so the
/// app shows which one this is.
pub(crate) fn desktop_name(channel: ReleaseChannel) -> String {
    let computer = computer_name().unwrap_or_else(|| "this computer".into());
    format!("{} on {computer}", channel.display_name())
}

pub(super) static COMPUTER_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The name people gave this computer, as Finder and AirDrop show it. The
/// network hostname can be whatever DHCP or a VPN assigned.
fn computer_name() -> Option<String> {
    COMPUTER_NAME.get().cloned()
}

/// Looks the name up once, off the main thread, ahead of the first pairing.
pub(super) fn prefetch_computer_name(cx: &App) {
    cx.background_spawn(async {
        #[cfg(target_os = "macos")]
        let name = util::command::new_command("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
            .await
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
        #[cfg(not(target_os = "macos"))]
        let name = host_name();
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            COMPUTER_NAME.set(name).ok();
        }
    })
    .detach();
}

#[cfg(not(target_os = "macos"))]
fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is valid for its full length, and gethostname
        // writes at most that many bytes.
        let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if result != 0 {
            return None;
        }
        let end = buffer.iter().position(|byte| *byte == 0)?;
        Some(String::from_utf8_lossy(&buffer[..end]).into_owned()).filter(|name| !name.is_empty())
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME").ok()
    }
}

fn keychain_url(channel: ReleaseChannel) -> String {
    format!("lathe-companion://{}", channel.dev_name())
}

pub(super) async fn load_or_create_identity(
    channel: ReleaseChannel,
    cx: &mut AsyncApp,
) -> Result<Identity> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let url = keychain_url(channel);
    if let Some((_, bytes)) = provider.read_credentials(&url, cx).await? {
        return Identity::from_bytes(&bytes);
    }
    let identity = Identity::generate();
    // The username must be non-empty for the macOS keychain read to find it.
    provider
        .write_credentials(&url, "desktop", &identity.to_bytes(), cx)
        .await?;
    log::info!(
        "companion: created desktop identity {}",
        identity.desktop_id()
    );
    Ok(identity)
}

pub(super) fn load_devices(channel: ReleaseChannel, cx: &App) -> Vec<PairedDevice> {
    KeyValueStore::global(cx)
        .scoped(DEVICES_NAMESPACE)
        .read(channel.dev_name())
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).log_err())
        .unwrap_or_default()
}

pub(super) fn save_devices(channel: ReleaseChannel, devices: &[PairedDevice], cx: &App) {
    let Some(json) = serde_json::to_string(devices).log_err() else {
        return;
    };
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move {
        store
            .scoped(DEVICES_NAMESPACE)
            .write(channel.dev_name().to_string(), json)
            .await
            .log_err();
    })
    .detach();
}
