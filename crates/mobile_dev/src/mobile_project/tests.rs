use super::native_config::{
    parse_application_id, parse_bundle_identifier, parse_flavor_application_ids,
    parse_product_flavors,
};
use super::*;
use std::io::Write;

fn write(dir: &Path, relative: &str, body: &str) {
    let path = dir.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(body.as_bytes()).unwrap();
}

#[test]
fn returns_none_for_non_mobile_project() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "package.json", r#"{"name": "web-app"}"#);
    assert!(detect_at(tmp.path()).is_none());
}

#[test]
fn detects_expo_from_app_json() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "app.json",
        r#"{"expo": {"name": "UnBenched", "slug": "unbenched",
            "android": {"package": "com.example.unbenched"},
            "ios": {"bundleIdentifier": "com.example.unbenched"}}}"#,
    );
    let project = detect_at(tmp.path()).unwrap();
    assert_eq!(project.kind, ProjectKind::Expo);
    assert_eq!(project.display_name, "UnBenched");
    assert_eq!(
        project.android_package.as_deref(),
        Some("com.example.unbenched")
    );
    assert!(project.uses_eas);
}

#[test]
fn detects_every_project_in_a_parent_folder() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "second-app/package.json",
        r#"{"name": "second-app", "dependencies": {"expo": "54.0.0"}}"#,
    );
    write(
        tmp.path(),
        "first-app/package.json",
        r#"{"name": "first-app", "dependencies": {"expo": "54.0.0"}}"#,
    );
    write(tmp.path(), "docs/package.json", r#"{"name": "docs"}"#);
    write(
        tmp.path(),
        ".hidden/package.json",
        r#"{"name": "hidden", "dependencies": {"expo": "54.0.0"}}"#,
    );
    let names: Vec<String> = detect_in(tmp.path())
        .into_iter()
        .map(|project| project.display_name)
        .collect();
    assert_eq!(names, vec!["first-app", "second-app"]);
}

#[test]
fn detect_in_prefers_the_folder_itself() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "root-app", "dependencies": {"expo": "54.0.0"}}"#,
    );
    write(
        tmp.path(),
        "nested/package.json",
        r#"{"name": "nested", "dependencies": {"expo": "54.0.0"}}"#,
    );
    let projects = detect_in(tmp.path());
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].display_name, "root-app");
}

#[test]
fn detects_bare_react_native_from_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "TommysExpress",
            "scripts": {"ios": "./scripts/run-ios", "start": "yarn react-native start"},
            "dependencies": {"react-native": "0.85.3"}}"#,
    );
    write(tmp.path(), "yarn.lock", "");
    let project = detect_at(tmp.path()).unwrap();
    assert_eq!(project.kind, ProjectKind::BareReactNative);
    assert_eq!(project.package_manager, PackageManager::Yarn);
    assert!(!project.uses_eas);
    let script_names: Vec<&str> = project.scripts.iter().map(|s| s.name.as_str()).collect();
    assert!(script_names.contains(&"ios"));
    assert!(script_names.contains(&"start"));
}

#[test]
fn detects_bare_react_native_from_native_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "package.json", r#"{"name": "app"}"#);
    std::fs::create_dir_all(tmp.path().join("ios")).unwrap();
    std::fs::create_dir_all(tmp.path().join("android")).unwrap();
    let project = detect_at(tmp.path()).unwrap();
    assert_eq!(project.kind, ProjectKind::BareReactNative);
    assert!(project.has_ios);
    assert!(project.has_android);
}

#[test]
fn package_manager_detection_prefers_specific_lockfiles() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    assert_eq!(
        detect_at(tmp.path()).unwrap().package_manager,
        PackageManager::Npm
    );
    write(tmp.path(), "pnpm-lock.yaml", "");
    assert_eq!(
        detect_at(tmp.path()).unwrap().package_manager,
        PackageManager::Pnpm
    );
}

#[test]
fn parses_application_id() {
    assert_eq!(
        parse_application_id("android {\n  applicationId \"com.x.y\"\n}"),
        Some("com.x.y".to_string())
    );
    assert_eq!(
        parse_application_id("applicationId = 'com.a.b'"),
        Some("com.a.b".to_string())
    );
}

#[test]
fn parses_product_flavors() {
    let gradle = r#"
        android {
            productFlavors {
                tommys {
                    applicationId "com.tommys"
                }
                washclub {
                    applicationId "com.washclub"
                }
            }
        }
    "#;
    assert_eq!(
        parse_product_flavors(gradle),
        vec!["tommys".to_string(), "washclub".to_string()]
    );
}

#[test]
fn parses_bundle_identifier_skips_variables() {
    let pbxproj = "PRODUCT_BUNDLE_IDENTIFIER = \"$(SOMETHING)\";\n\
                   PRODUCT_BUNDLE_IDENTIFIER = com.tommys.app;";
    assert_eq!(
        parse_bundle_identifier(pbxproj),
        Some("com.tommys.app".to_string())
    );
}

#[test]
fn detects_ios_schemes() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    write(
        tmp.path(),
        "ios/TommysApp.xcodeproj/xcshareddata/xcschemes/TommysStaging.xcscheme",
        "<Scheme/>",
    );
    write(
        tmp.path(),
        "ios/TommysApp.xcodeproj/xcshareddata/xcschemes/TommysProd.xcscheme",
        "<Scheme/>",
    );
    let project = detect_at(tmp.path()).unwrap();
    assert_eq!(
        project.ios_schemes,
        vec!["TommysProd".to_string(), "TommysStaging".to_string()]
    );
}

#[test]
fn detects_bundler_version_and_gemfile() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    write(
        tmp.path(),
        "Gemfile",
        "source 'https://rubygems.org'\ngem 'cocoapods'\n",
    );
    write(
        tmp.path(),
        "Gemfile.lock",
        "GEM\n  specs:\n\nPLATFORMS\n  ruby\n\nBUNDLED WITH\n   2.1.4\n",
    );
    let project = detect_at(tmp.path()).unwrap();
    assert!(project.has_gemfile);
    assert_eq!(project.bundler_version.as_deref(), Some("2.1.4"));
}

#[test]
fn detects_ruby_version_from_dotfile() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    write(tmp.path(), ".ruby-version", "3.3.4\n");
    assert_eq!(
        detect_at(tmp.path()).unwrap().ruby_version.as_deref(),
        Some("3.3.4")
    );
}

#[test]
fn scrapes_readme_run_hints_from_code_blocks() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    write(
        tmp.path(),
        "README.md",
        "# App\n\nSome prose with `inline` text.\n\n## Development\n\n```sh\n$ yarn start\nyarn ios tommys staging\n# a comment\nadb reverse tcp:8081 tcp:8081\n```\n\nMore prose: run yarn foo (not in a block).\n",
    );
    let hints = detect_at(tmp.path()).unwrap().readme_run_hints;
    assert_eq!(
        hints,
        vec![
            "yarn start".to_string(),
            "yarn ios tommys staging".to_string(),
            "adb reverse tcp:8081 tcp:8081".to_string(),
        ]
    );
}

#[test]
fn parses_per_flavor_application_ids() {
    // Mirrors tommys: a signing-only productFlavors block, a
    // `productFlavors.all`, then the real block with applicationIds.
    let gradle = r#"
        android {
            buildTypes {
                release {
                    productFlavors {
                        tommysStaging { signingConfig signingConfigs.tommysStaging }
                        tommysProd { signingConfig signingConfigs.tommysProduction }
                    }
                }
            }
            productFlavors.all {
                buildConfigField "String", "x", "\"y\""
            }
            productFlavors {
                tommysStaging {
                    dimension "operatorGroup"
                    applicationId "com.tommycarwash.tommysexpress.staging"
                }
                tommysProd {
                    dimension "operatorGroup"
                    applicationId "com.superoperator.tommyexpress"
                }
            }
        }
    "#;
    let ids = parse_flavor_application_ids(gradle);
    assert_eq!(
        ids.get("tommysStaging").map(String::as_str),
        Some("com.tommycarwash.tommysexpress.staging")
    );
    assert_eq!(
        ids.get("tommysProd").map(String::as_str),
        Some("com.superoperator.tommyexpress")
    );
}

#[test]
fn variant_application_id_strips_build_type() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "package.json",
        r#"{"name": "app", "dependencies": {"react-native": "0.85.0"}}"#,
    );
    let mut project = detect_at(tmp.path()).unwrap();
    project.android_flavor_application_ids = BTreeMap::from([(
        "tommysStaging".to_string(),
        "com.tommycarwash.tommysexpress.staging".to_string(),
    )]);
    assert_eq!(
        project
            .variant_application_id("tommysStagingDebug")
            .as_deref(),
        Some("com.tommycarwash.tommysexpress.staging")
    );
}

#[test]
fn splits_scheme_and_variant_into_args() {
    assert_eq!(
        split_variant_config("TommysStaging"),
        vec!["tommys", "staging"]
    );
    assert_eq!(
        split_variant_config("tommysStagingDebug"),
        vec!["tommys", "staging"]
    );
    assert_eq!(
        split_variant_config("WashClubStaging"),
        vec!["washclub", "staging"]
    );
    assert_eq!(split_variant_config("TommysProd"), vec!["tommys", "prod"]);
    assert_eq!(split_variant_config("Tommys"), vec!["tommys"]);
}

#[test]
fn run_script_args_shape() {
    assert_eq!(PackageManager::Yarn.run_script_args("ios"), vec!["ios"]);
    assert_eq!(
        PackageManager::Npm.run_script_args("ios"),
        vec!["run", "ios"]
    );
}
