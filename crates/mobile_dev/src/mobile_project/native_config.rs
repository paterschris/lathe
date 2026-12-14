//! Reading Android and iOS native project files: schemes, application ids, flavors and bundle identifiers.

use super::*;

/// Shared schemes only (under `xcshareddata`), which is what
/// `react-native run-ios --scheme` needs; per-user schemes live in
/// `xcuserdata` and aren't portable.
pub(super) fn detect_ios_schemes(root: &Path) -> Vec<String> {
    let ios = root.join("ios");
    let Ok(entries) = std::fs::read_dir(&ios) else {
        return Vec::new();
    };
    let mut schemes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_container = path
            .extension()
            .is_some_and(|ext| ext == "xcodeproj" || ext == "xcworkspace");
        if !is_container {
            continue;
        }
        let schemes_dir = path.join("xcshareddata/xcschemes");
        let Ok(scheme_entries) = std::fs::read_dir(&schemes_dir) else {
            continue;
        };
        for scheme in scheme_entries.flatten() {
            let scheme_path = scheme.path();
            if scheme_path.extension().is_some_and(|ext| ext == "xcscheme")
                && let Some(stem) = scheme_path.file_stem()
            {
                let name = stem.to_string_lossy().into_owned();
                if !schemes.contains(&name) {
                    schemes.push(name);
                }
            }
        }
    }
    schemes.sort();
    schemes
}

pub(super) fn detect_android_application_id(root: &Path) -> Option<String> {
    let contents = read_first_existing(
        root,
        &["android/app/build.gradle", "android/app/build.gradle.kts"],
    )?;
    parse_application_id(&contents)
}

pub(super) fn parse_application_id(gradle: &str) -> Option<String> {
    for line in gradle.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("applicationId") {
            // Skip `applicationIdSuffix` etc.: the id must be followed by
            // whitespace or `=`, not more identifier characters.
            if rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            if let Some(value) = extract_quoted(rest) {
                return Some(value);
            }
        }
    }
    None
}

/// Gradle flavors paired with the debug build type, e.g.
/// `productFlavors { tommys { ... } }` -> `["tommysDebug"]`. Best-effort:
/// returns empty when the block can't be found so the panel simply omits the
/// Android variant picker.
pub(super) fn detect_android_variants(root: &Path) -> Vec<String> {
    let Some(contents) = read_first_existing(
        root,
        &["android/app/build.gradle", "android/app/build.gradle.kts"],
    ) else {
        return Vec::new();
    };
    parse_product_flavors(&contents)
        .into_iter()
        .map(|flavor| format!("{flavor}Debug"))
        .collect()
}

pub(super) fn parse_product_flavors(gradle: &str) -> Vec<String> {
    let Some(start) = gradle.find("productFlavors") else {
        return Vec::new();
    };
    let after = &gradle[start..];
    let Some(open) = after.find('{') else {
        return Vec::new();
    };
    let mut depth = 0i32;
    let mut flavors = Vec::new();
    let body = &after[open..];
    for line in body.lines() {
        let trimmed = line.trim();
        // A flavor declaration opens its own block at depth 1:
        // `productFlavors {` is depth 0->1, `<flavor> {` is depth 1->2.
        if depth == 1
            && let Some(name) = trimmed.strip_suffix('{')
        {
            let name = name.trim();
            if is_gradle_identifier(name) {
                flavors.push(name.to_string());
            }
        }
        depth += trimmed.matches('{').count() as i32;
        depth -= trimmed.matches('}').count() as i32;
        if depth <= 0 {
            break;
        }
    }
    flavors
}

fn is_gradle_identifier(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && token
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
}

pub(super) fn detect_flavor_application_ids(root: &Path) -> BTreeMap<String, String> {
    read_first_existing(
        root,
        &["android/app/build.gradle", "android/app/build.gradle.kts"],
    )
    .map(|gradle| parse_flavor_application_ids(&gradle))
    .unwrap_or_default()
}

/// Map each product flavor to its `applicationId`, scanning every
/// `productFlavors { ... }` block (a flavor's id may be declared in the
/// top-level block while another block only sets its signing config).
pub(super) fn parse_flavor_application_ids(gradle: &str) -> BTreeMap<String, String> {
    let mut ids = BTreeMap::new();
    let mut offset = 0;
    while let Some(pos) = gradle[offset..].find("productFlavors") {
        let start = offset + pos + "productFlavors".len();
        offset = start;
        let rest = &gradle[start..];
        // Skip `productFlavors.all { ... }` and similar (not a flavor container).
        if rest.trim_start().starts_with('.') {
            continue;
        }
        let Some(open) = rest.find('{') else { break };
        let mut depth = 1i32;
        let mut current_flavor: Option<String> = None;
        for line in rest[open + 1..].lines() {
            let trimmed = line.trim();
            // A `<flavor> {` opens a flavor block at productFlavors depth (1).
            if depth == 1
                && let Some(name) = trimmed.strip_suffix('{')
                && is_gradle_identifier(name.trim())
            {
                current_flavor = Some(name.trim().to_string());
            }
            if let Some(flavor) = current_flavor.clone()
                && let Some(after) = trimmed.strip_prefix("applicationId")
                && !after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                && let Some(app_id) = extract_quoted(after)
            {
                ids.entry(flavor).or_insert(app_id);
            }
            depth += trimmed.matches('{').count() as i32;
            depth -= trimmed.matches('}').count() as i32;
            // Back at productFlavors level: the current flavor block closed.
            if depth <= 1 {
                current_flavor = None;
            }
            if depth <= 0 {
                break;
            }
        }
    }
    ids
}

pub(super) fn detect_ios_bundle_identifier(root: &Path) -> Option<String> {
    let ios = root.join("ios");
    let entries = std::fs::read_dir(&ios).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "xcodeproj") {
            let pbxproj = path.join("project.pbxproj");
            if let Ok(contents) = std::fs::read_to_string(&pbxproj)
                && let Some(id) = parse_bundle_identifier(&contents)
            {
                return Some(id);
            }
        }
    }
    None
}

pub(super) fn parse_bundle_identifier(pbxproj: &str) -> Option<String> {
    for line in pbxproj.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("PRODUCT_BUNDLE_IDENTIFIER") {
            let value = rest
                .trim()
                .trim_start_matches('=')
                .trim()
                .trim_end_matches(';')
                .trim()
                .trim_matches('"')
                .trim();
            // Xcode often points this at a build-setting variable; skip those,
            // they aren't a usable bundle id on their own.
            if !value.is_empty() && !value.contains("$(") {
                return Some(value.to_string());
            }
        }
    }
    None
}
