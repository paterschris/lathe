use super::*;

fn task(arguments: &[&str]) -> TaskTemplate {
    TaskTemplate {
        label: "task".into(),
        command: "dotnet".into(),
        args: arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
        ..TaskTemplate::default()
    }
}

#[test]
fn run_becomes_build_with_profile_and_program_arguments() {
    let (build, config) = run_to_build(&task(&[
        "run",
        "--project",
        "src/Api/Api.csproj",
        "-c",
        "Release",
        "--launch-profile",
        "https",
        "--",
        "--seed",
        "4",
    ]))
    .unwrap();
    assert_eq!(build.args, ["build", "src/Api/Api.csproj", "-c", "Release"]);
    assert_eq!(build.env.get(LAUNCH_PROFILE_VARIABLE).unwrap(), "https");
    assert_eq!(config, json!({ "args": ["--seed", "4"] }));
}

#[test]
fn run_without_program_arguments_leaves_profile_arguments_alone() {
    let (_, config) = run_to_build(&task(&["run"])).unwrap();
    assert_eq!(config, Value::Null);
}

#[test]
fn test_keeps_only_build_options_for_the_build() {
    let (build, _) = test_to_build(&task(&[
        "test",
        "tests/Unit/Unit.csproj",
        "--filter",
        "FullyQualifiedName~Adds",
        "-c",
        "Debug",
        "--logger",
        "trx",
    ]))
    .unwrap();
    assert_eq!(
        build.args,
        ["build", "tests/Unit/Unit.csproj", "-c", "Debug"]
    );
    let original = build.env.get(TEST_ARGUMENTS_VARIABLE).unwrap();
    assert_eq!(
        original.split(ARGUMENT_SEPARATOR).collect::<Vec<_>>(),
        [
            "test",
            "tests/Unit/Unit.csproj",
            "--filter",
            "FullyQualifiedName~Adds",
            "-c",
            "Debug",
            "--logger",
            "trx"
        ]
    );
}

#[test]
fn parses_test_host_process_id() {
    assert_eq!(
        test_host_process_id("Process Id: 4242, Name: testhost"),
        Some(4242)
    );
    assert_eq!(
        test_host_process_id("Waiting for debugger to attach... Process Id: 77, Name: Unit"),
        Some(77)
    );
    assert_eq!(test_host_process_id("Starting test execution"), None);
}

#[test]
fn parses_launch_settings() {
    let profiles = launch_profiles(
        r#"{
            // VS templates allow comments here
            "profiles": {
                "http": {
                    "commandName": "Project",
                    "applicationUrl": "http://localhost:5080",
                    "environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" }
                },
                "IIS Express": { "commandName": "IISExpress" },
                "seeded": {
                    "commandName": "Project",
                    "commandLineArgs": "--seed \"two words\""
                }
            }
        }"#,
    )
    .unwrap();
    let names: Vec<_> = profiles
        .iter()
        .map(|profile| profile.name.as_str())
        .collect();
    assert_eq!(names, ["http", "IIS Express", "seeded"]);

    let default = ProfileSelection::Default
        .pick(&profiles, Path::new("launchSettings.json"))
        .unwrap()
        .unwrap();
    assert_eq!(default.name, "http");

    let mut request = LaunchRequest {
        program: "Api.dll".into(),
        cwd: None,
        args: Vec::new(),
        env: Default::default(),
    };
    default.apply(Path::new("/src/Api"), &mut request);
    assert_eq!(request.env["ASPNETCORE_URLS"], "http://localhost:5080");
    assert_eq!(request.env["ASPNETCORE_ENVIRONMENT"], "Development");

    profiles[2].apply(Path::new("/src/Api"), &mut request);
    assert_eq!(request.args, ["--seed", "two words"]);
}
