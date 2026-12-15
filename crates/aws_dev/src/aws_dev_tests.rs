use super::*;

#[test]
fn parses_profiles_and_detects_sso() {
    let config = r#"
[default]
region = us-east-1

[profile work]
sso_session = my-org
region = us-west-2

[profile s3-test]
region = eu-west-1

[profile staging]
credential_process = aws configure export-credentials --profile default --format process
region = us-east-1

[profile lathe-s3-test]
credential_process = aws configure export-credentials --profile s3-test --format process
"#;
    let profiles = parse_profiles(config);
    assert_eq!(
        profiles
            .iter()
            .map(|profile| (
                profile.name.as_ref(),
                profile.sso,
                profile.chained_to.as_deref()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("default", false, None),
            ("s3-test", false, None),
            ("staging", false, Some("default")),
            ("work", true, None),
        ],
    );
}

#[test]
fn parses_sso_from_either_marker_key() {
    let config = r#"
[profile via-session]
sso_session = my-org

[profile via-start-url]
sso_start_url = https://example.awsapps.com/start

[profile plain]
region = us-east-1
"#;
    let profiles = parse_profiles(config);
    assert_eq!(
        profiles
            .iter()
            .map(|profile| (profile.name.as_ref(), profile.sso))
            .collect::<Vec<_>>(),
        vec![
            ("plain", false),
            ("via-session", true),
            ("via-start-url", true)
        ],
    );
}

#[test]
fn ignores_sections_that_are_not_profiles() {
    // Only `[default]` and `[profile <name>]` name a profile. `[sso-session
    // my-org]` and a bare `[work]` are valid config sections but are not
    // profiles, and keys before any section belong to no profile at all.
    let config = r#"
region = us-east-1

[sso-session my-org]
sso_start_url = https://example.awsapps.com/start

[work]
sso_session = my-org

[services my-services]
s3 =

[default]
region = eu-west-1
"#;
    let profiles = parse_profiles(config);
    assert_eq!(
        profiles
            .iter()
            .map(|profile| profile.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["default"],
    );
    assert!(!profiles[0].sso);
}

#[test]
fn sorts_default_first_then_alphabetically() {
    let config = "[profile zulu]\n[profile alpha]\n[default]\n[profile Mike]\n";
    assert_eq!(
        parse_profiles(config)
            .iter()
            .map(|profile| profile.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["default", "Mike", "alpha", "zulu"],
    );
}

#[test]
fn hides_the_lathe_wrapper_profiles_it_writes() {
    let config = "[profile work]\n[profile lathe-work]\ncredential_process = aws configure export-credentials --profile work --format process\n";
    assert_eq!(
        parse_profiles(config)
            .iter()
            .map(|profile| profile.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["work"],
    );
}

#[test]
fn a_repeated_section_is_dropped_rather_than_merged() {
    // The AWS CLI merges duplicate sections; this parser keeps the first
    // and ignores the second, including its keys. Pinned so a change in
    // this behavior is deliberate rather than incidental.
    let config = r#"
[profile work]
region = us-east-1

[profile work]
sso_session = my-org
"#;
    let profiles = parse_profiles(config);
    assert_eq!(profiles.len(), 1);
    assert!(!profiles[0].sso, "the repeated section's keys are ignored");
}

#[test]
fn parses_nothing_from_empty_or_malformed_input() {
    for config in [
        "",
        "\n\n",
        "[unclosed\n",
        "]backwards[\n",
        "= no key\n",
        "[]\n",
        "[profile ]\n",
    ] {
        assert!(
            parse_profiles(config).is_empty(),
            "expected no profiles from {config:?}",
        );
    }
}

#[test]
fn credential_process_target_requires_the_exact_export_command() {
    assert_eq!(
        parse_export_credentials_target(
            " aws configure export-credentials --profile work --format process"
        ),
        Some("work".to_string()),
    );
    for value in [
        "aws configure list --profile work",
        "aws sso login --profile work",
        "some-helper --profile work",
        "aws configure",
        "",
    ] {
        assert_eq!(
            parse_export_credentials_target(value),
            None,
            "expected no target from {value:?}",
        );
    }
}

#[test]
fn credential_process_target_handles_a_missing_or_dangling_profile_flag() {
    assert_eq!(
        parse_export_credentials_target("aws configure export-credentials --format process"),
        None,
    );
    assert_eq!(
        parse_export_credentials_target("aws configure export-credentials --profile"),
        None,
    );
    assert_eq!(
        parse_export_credentials_target(
            "aws configure export-credentials --format process --profile work"
        ),
        Some("work".to_string()),
    );
}

#[test]
fn project_config_path_takes_the_first_root_that_has_one() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir_all(first.join(".aws")).expect("creating the first root");
    std::fs::create_dir_all(second.join(".aws")).expect("creating the second root");
    std::fs::write(second.join(".aws").join("config"), "[default]\n")
        .expect("writing the second config");

    // Only the second root has one, so it wins despite the ordering.
    assert_eq!(
        project_config_path(&[first.clone(), second.clone()]),
        Some(second.join(".aws").join("config")),
    );

    // Once both have one, worktree order decides.
    std::fs::write(first.join(".aws").join("config"), "[default]\n")
        .expect("writing the first config");
    assert_eq!(
        project_config_path(&[first.clone(), second.clone()]),
        Some(first.join(".aws").join("config")),
    );
    assert_eq!(
        project_config_path(&[second.clone(), first]),
        Some(second.join(".aws").join("config")),
    );
}

#[test]
fn project_config_path_ignores_roots_without_a_config_file() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("creating the root");
    assert_eq!(project_config_path(std::slice::from_ref(&root)), None);
    assert_eq!(project_config_path(&[]), None);

    // A directory named `config` is not a config file.
    std::fs::create_dir_all(root.join(".aws").join("config")).expect("creating the decoy");
    assert_eq!(project_config_path(&[root]), None);
}

#[test]
fn v2_wrapper_appends_without_disturbing_existing_contents() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("config");
    let original = "[default]\nregion = us-east-1\n\n[profile work]\nsso_session = my-org\n";
    std::fs::write(&path, original).expect("writing the config");

    ensure_v2_wrapper("work", path.clone()).expect("adding the wrapper");

    let contents = std::fs::read_to_string(&path).expect("reading the config back");
    assert!(
        contents.starts_with(original),
        "the original config must be preserved byte for byte",
    );
    assert!(contents.contains("[profile lathe-work]"));
    assert!(contents.contains(
        "credential_process = aws configure export-credentials --profile work --format process"
    ));
}

#[test]
fn v2_wrapper_is_idempotent() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("config");
    std::fs::write(&path, "[profile work]\n").expect("writing the config");

    ensure_v2_wrapper("work", path.clone()).expect("adding the wrapper");
    let after_first = std::fs::read_to_string(&path).expect("reading the config back");
    ensure_v2_wrapper("work", path.clone()).expect("re-running the wrapper");
    let after_second = std::fs::read_to_string(&path).expect("reading the config back");

    assert_eq!(
        after_first, after_second,
        "a second call must not append a duplicate block",
    );
    assert_eq!(after_second.matches("[profile lathe-work]").count(), 1);
}

#[test]
fn v2_wrapper_separates_the_block_from_an_unterminated_last_line() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("config");
    // No trailing newline: appending naively would splice the comment onto
    // the end of `region = us-east-1` and corrupt the profile.
    std::fs::write(&path, "[profile work]\nregion = us-east-1").expect("writing the config");

    ensure_v2_wrapper("work", path.clone()).expect("adding the wrapper");

    let contents = std::fs::read_to_string(&path).expect("reading the config back");
    assert!(contents.contains("region = us-east-1\n"));
    assert_eq!(
        parse_profiles(&contents)
            .iter()
            .map(|profile| profile.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["work"],
    );
}

#[test]
fn v2_wrapper_creates_a_missing_config_and_its_parents() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("nested").join(".aws").join("config");

    ensure_v2_wrapper("work", path.clone()).expect("adding the wrapper");

    let contents = std::fs::read_to_string(&path).expect("reading the new config");
    assert!(contents.contains("[profile lathe-work]"));
}

#[test]
fn v2_wrapper_refuses_names_that_would_corrupt_the_config() {
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("config");
    let original = "[default]\nregion = us-east-1\n";

    // This file is the user's own `~/.aws/config` in the common case, so a
    // name carrying a newline or a bracket must be refused before any write
    // rather than escaping the block it is meant to stay inside.
    for name in [
        "work]\n[profile injected",
        "work\nregion = elsewhere",
        "with space",
        "semi;colon",
        "quote\"mark",
        "",
    ] {
        std::fs::write(&path, original).expect("writing the config");
        let result = ensure_v2_wrapper(name, path.clone());
        assert!(result.is_err(), "expected {name:?} to be refused");
        assert_eq!(
            std::fs::read_to_string(&path).expect("reading the config back"),
            original,
            "a refused name must leave the file untouched",
        );
    }
}

#[test]
fn v2_wrapper_writes_a_block_its_own_parser_understands() {
    // The writer and the parser have to agree: the wrapper is what makes
    // `chained_to` resolve, and it is what the picker filters out by name.
    let dir = tempfile::tempdir().expect("creating a temp dir");
    let path = dir.path().join("config");
    std::fs::write(&path, "[profile work]\nsso_session = my-org\n").expect("writing the config");

    ensure_v2_wrapper("work", path.clone()).expect("adding the wrapper");

    let contents = std::fs::read_to_string(&path).expect("reading the config back");
    let visible = parse_profiles(&contents);
    assert_eq!(
        visible
            .iter()
            .map(|profile| profile.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["work"],
        "the wrapper must stay hidden from the picker",
    );

    let wrapper_line = contents
        .lines()
        .find(|line| line.trim_start().starts_with("credential_process"))
        .expect("the wrapper writes a credential_process line");
    let (_, value) = wrapper_line
        .split_once('=')
        .expect("the credential_process line is a key/value pair");
    assert_eq!(
        parse_export_credentials_target(value),
        Some("work".to_string()),
        "the parser must recover the target the writer put in",
    );
}
