use super::*;
use crate::mobile_project::{PackageManager, ProjectKind};

fn project(kind: ProjectKind) -> MobileProject {
    MobileProject {
        root: PathBuf::from("/tmp/app"),
        display_name: "App".to_string(),
        kind,
        package_manager: PackageManager::Yarn,
        android_package: None,
        ios_bundle_identifier: None,
        scripts: Vec::new(),
        ios_schemes: Vec::new(),
        android_variants: Vec::new(),
        android_flavor_application_ids: Default::default(),
        has_ios: true,
        has_android: true,
        has_podfile: true,
        has_gemfile: false,
        bundler_version: None,
        ruby_version: None,
        readme_run_hints: Vec::new(),
        has_node_modules: true,
        uses_eas: false,
    }
}

#[test]
fn run_script_uses_package_manager() {
    let command = run_script(&project(ProjectKind::BareReactNative), "lint", &[]);
    assert_eq!(command.program, "yarn");
    assert_eq!(command.args, vec!["lint"]);
}

#[test]
fn run_script_appends_extra_args() {
    let command = run_script(
        &project(ProjectKind::BareReactNative),
        "ios",
        &["tommys".to_string(), "staging".to_string()],
    );
    assert_eq!(command.args, vec!["ios", "tommys", "staging"]);
}

#[test]
fn bare_rn_run_ios_uses_scheme_and_udid() {
    let command = run_ios(
        &project(ProjectKind::BareReactNative),
        Some("TommysStaging"),
        Some("SIM-UDID"),
    );
    assert_eq!(command.program, "npx");
    assert!(command.args.iter().any(|a| a == "react-native"));
    assert!(command.args.iter().any(|a| a == "--scheme=TommysStaging"));
    let udid_idx = command.args.iter().position(|a| a == "--udid").unwrap();
    assert_eq!(
        command.args.get(udid_idx + 1).map(String::as_str),
        Some("SIM-UDID")
    );
}

#[test]
fn expo_run_ios_uses_expo_cli() {
    let command = run_ios(&project(ProjectKind::Expo), None, Some("SIM-UDID"));
    assert!(command.args.iter().any(|a| a == "expo"));
    assert!(command.args.iter().any(|a| a == "run:ios"));
}

#[test]
fn bare_rn_run_android_uses_mode() {
    let command = run_android(
        &project(ProjectKind::BareReactNative),
        Some("tommysStagingDebug"),
        None,
        None,
    );
    assert!(
        command
            .args
            .iter()
            .any(|a| a == "--mode=tommysStagingDebug")
    );
    assert!(command.wants_android_env);
}

#[test]
fn bare_rn_run_android_targets_the_serial() {
    let command = run_android(
        &project(ProjectKind::BareReactNative),
        None,
        Some("emulator-5554"),
        Some("Lathe_Pixel_API35"),
    );
    let idx = command.args.iter().position(|a| a == "--deviceId").unwrap();
    assert_eq!(
        command.args.get(idx + 1).map(String::as_str),
        Some("emulator-5554")
    );
}

#[test]
fn expo_run_android_targets_the_expo_device_name_not_the_serial() {
    let command = run_android(
        &project(ProjectKind::Expo),
        None,
        Some("emulator-5554"),
        Some("Lathe_Pixel_API35"),
    );
    let idx = command.args.iter().position(|a| a == "--device").unwrap();
    assert_eq!(
        command.args.get(idx + 1).map(String::as_str),
        Some("Lathe_Pixel_API35")
    );
    assert!(!command.args.iter().any(|a| a == "emulator-5554"));
}

#[test]
fn expo_run_android_omits_device_flag_without_a_name() {
    let command = run_android(&project(ProjectKind::Expo), None, None, None);
    assert_eq!(command.args, vec!["expo", "run:android"]);
}

#[test]
fn pod_install_uses_bundler_when_gemfile_present() {
    let mut project = project(ProjectKind::BareReactNative);
    project.has_gemfile = true;
    let command = pod_install(&project);
    assert_eq!(command.program, "bundle");
    assert_eq!(command.args, vec!["exec", "pod", "install"]);

    project.has_gemfile = false;
    let command = pod_install(&project);
    assert_eq!(command.args, vec!["install"]);
    assert!(command.program.ends_with("pod"));
}

#[test]
fn bundler_runs_under_rbenv_when_ruby_pinned() {
    let mut project = project(ProjectKind::BareReactNative);
    project.has_gemfile = true;

    // No Ruby pin: plain `bundle`.
    let command = pod_install(&project);
    assert_eq!(command.program, "bundle");
    assert_eq!(command.args, vec!["exec", "pod", "install"]);

    // Ruby pinned: wrapped in `rbenv exec bundle ...`.
    project.ruby_version = Some("3.3.4".to_string());
    let command = pod_install(&project);
    assert!(command.program.ends_with("rbenv"));
    assert_eq!(
        command.args,
        vec!["exec", "bundle", "exec", "pod", "install"]
    );
}

#[test]
fn install_ruby_uses_rbenv() {
    let command = install_ruby(&project(ProjectKind::BareReactNative), "3.3.4");
    assert!(command.program.ends_with("rbenv"));
    assert_eq!(command.args, vec!["install", "-s", "3.3.4"]);
}

#[test]
fn adb_reverse_scopes_to_serial() {
    let command = adb_reverse(&project(ProjectKind::BareReactNative), Some("ABC123"));
    assert!(command.args.windows(2).any(|w| w == ["-s", "ABC123"]));
    assert!(command.args.iter().any(|a| a == "reverse"));
}
