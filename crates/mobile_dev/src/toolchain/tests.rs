use super::*;

#[test]
fn build_env_empty_without_status() {
    assert!(build_env(None).is_empty());
}

#[test]
fn build_env_skips_system_components() {
    let status = ToolchainStatus {
        jdk: ComponentStatus::System(PathBuf::from("/opt/jdk")),
        sdk: ComponentStatus::System(PathBuf::from("/opt/sdk")),
        platform_tools: ComponentStatus::System(PathBuf::from("/opt/sdk/platform-tools/adb")),
        licenses: ComponentStatus::Missing,
    };
    assert!(build_env(Some(&status)).is_empty());
}

#[test]
fn build_env_exports_managed_paths() {
    let status = ToolchainStatus {
        jdk: ComponentStatus::Managed(PathBuf::from("/managed/jdk/home")),
        sdk: ComponentStatus::Managed(PathBuf::from("/managed/sdk")),
        platform_tools: ComponentStatus::Managed(PathBuf::from("/managed/sdk/platform-tools/adb")),
        licenses: ComponentStatus::Managed(PathBuf::from(
            "/managed/sdk/licenses/android-sdk-license",
        )),
    };
    let env = build_env(Some(&status));
    let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    assert_eq!(get("JAVA_HOME"), Some("/managed/jdk/home"));
    assert_eq!(get("ANDROID_HOME"), Some("/managed/sdk"));
    assert_eq!(get("ANDROID_SDK_ROOT"), Some("/managed/sdk"));
    let path = get("PATH").expect("PATH should be exported");
    assert!(path.starts_with("/managed/jdk/home/bin:/managed/sdk/platform-tools"));
}

#[test]
fn all_present_requires_every_component() {
    let mut status = ToolchainStatus {
        jdk: ComponentStatus::System(PathBuf::from("/opt/jdk")),
        sdk: ComponentStatus::Managed(PathBuf::from("/managed/sdk")),
        platform_tools: ComponentStatus::Managed(PathBuf::from("/managed/adb")),
        licenses: ComponentStatus::Managed(PathBuf::from("/managed/license")),
    };
    assert!(status.all_present());
    status.licenses = ComponentStatus::Missing;
    assert!(!status.all_present());
}

#[test]
fn tool_names_carry_the_host_suffixes() {
    if cfg!(target_os = "windows") {
        assert_eq!(tool_script("sdkmanager"), "sdkmanager.bat");
        assert_eq!(tool_binary("adb"), "adb.exe");
        assert_eq!(tool_binary("java"), "java.exe");
    } else {
        assert_eq!(tool_script("sdkmanager"), "sdkmanager");
        assert_eq!(tool_binary("adb"), "adb");
        assert_eq!(tool_binary("java"), "java");
    }
}

#[test]
fn sdk_component_paths_use_the_suffixed_names() {
    assert_eq!(
        sdkmanager_relative(),
        format!("cmdline-tools/latest/bin/{}", tool_script("sdkmanager")),
    );
    assert_eq!(
        platform_tools_adb(),
        format!("platform-tools/{}", tool_binary("adb")),
    );
}
