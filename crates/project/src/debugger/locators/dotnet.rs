use anyhow::{Context as _, Result};
use async_trait::async_trait;
use collections::HashMap;
use dap::{DapLocator, DebugRequest, adapters::DebugAdapterName};
use futures::{AsyncBufReadExt as _, StreamExt as _};
use gpui::{BackgroundExecutor, SharedString};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::{io::BufReader, process::Stdio};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use task::{
    AttachRequest, BuildTaskDefinition, DebugScenario, LaunchRequest, ShellBuilder,
    SpawnInTerminal, TaskTemplate,
};
use util::ResultExt as _;

/// Turns `dotnet run` and `dotnet test` tasks into debug sessions for netcoredbg.
///
/// `dotnet run` becomes `dotnet build`, after which MSBuild is asked for the
/// assembly it produced and the project's launch profile is applied the way
/// `dotnet run` would apply it. `dotnet test` becomes `dotnet build`, after which
/// the tests run with the test host paused until netcoredbg attaches to it.
pub struct DotnetLocator;

pub const ADAPTER_NAME: &str = "netcoredbg";

// The locator only sees the build task when it runs, so whatever it needs from
// the original `dotnet run`/`dotnet test` command travels in the build task's
// environment. Both variables are stripped before anything is launched.
const LAUNCH_PROFILE_VARIABLE: &str = "LATHE_DOTNET_LAUNCH_PROFILE";
const NO_LAUNCH_PROFILE_VARIABLE: &str = "LATHE_DOTNET_NO_LAUNCH_PROFILE";
const TEST_ARGUMENTS_VARIABLE: &str = "LATHE_DOTNET_TEST_ARGS";
// ASCII unit separator: cannot appear in a shell argument by accident, so the
// test arguments survive the round trip without any quoting rules.
const ARGUMENT_SEPARATOR: char = '\u{1f}';

const TEST_HOST_ATTACH_TIMEOUT: Duration = Duration::from_secs(120);

/// `dotnet build` options that change which assembly gets built. Everything
/// else given to `dotnet test` (filters, loggers, settings) only matters when
/// the tests run.
const BUILD_OPTIONS_WITH_VALUE: &[&str] = &[
    "-c",
    "--configuration",
    "-f",
    "--framework",
    "-r",
    "--runtime",
    "-a",
    "--arch",
    "--os",
];

#[async_trait]
impl DapLocator for DotnetLocator {
    fn name(&self) -> SharedString {
        SharedString::new_static("dotnet")
    }

    async fn create_scenario(
        &self,
        build_config: &TaskTemplate,
        resolved_label: &str,
        adapter: &DebugAdapterName,
    ) -> Option<DebugScenario> {
        if build_config.command != "dotnet" || adapter.as_ref() != ADAPTER_NAME {
            return None;
        }
        let (task_template, config) = match build_config.args.first()?.as_str() {
            "run" => run_to_build(build_config)?,
            "test" => test_to_build(build_config)?,
            _ => return None,
        };

        Some(DebugScenario {
            adapter: adapter.0.clone(),
            label: resolved_label.to_string().into(),
            build: Some(BuildTaskDefinition::Template {
                task_template,
                locator_name: Some(self.name()),
            }),
            config,
            tcp_connection: None,
        })
    }

    async fn run(
        &self,
        build_config: SpawnInTerminal,
        executor: BackgroundExecutor,
    ) -> Result<DebugRequest> {
        let cwd = build_config
            .cwd
            .clone()
            .context("the dotnet build task has no working directory")?;
        let mut env = build_config.env.clone();
        let test_arguments = env.remove(TEST_ARGUMENTS_VARIABLE);
        let launch_profile = match (
            env.remove(LAUNCH_PROFILE_VARIABLE),
            env.remove(NO_LAUNCH_PROFILE_VARIABLE),
        ) {
            (_, Some(_)) => ProfileSelection::None,
            (Some(name), None) => ProfileSelection::Named(name),
            (None, None) => ProfileSelection::Default,
        };

        if let Some(test_arguments) = test_arguments {
            let arguments = test_arguments
                .split(ARGUMENT_SEPARATOR)
                .map(str::to_owned)
                .collect();
            return attach_to_test_host(&build_config, arguments, &cwd, env, executor).await;
        }

        let project = project_argument(&build_config.args, &cwd);
        let program = target_path(&build_config, &build_config.args, &cwd, &env).await?;
        let mut request = LaunchRequest {
            program,
            cwd: Some(cwd.clone()),
            args: Vec::new(),
            env: env.into_iter().collect(),
        };

        if let Some(project_dir) = project_directory(&project) {
            let settings_path = project_dir.join("Properties").join("launchSettings.json");
            if let Ok(contents) = smol::fs::read_to_string(&settings_path).await {
                let profiles = launch_profiles(&contents)
                    .with_context(|| format!("parsing {}", settings_path.display()))?;
                if let Some(profile) = launch_profile.pick(&profiles, &settings_path)? {
                    profile.apply(&project_dir, &mut request);
                }
            }
        }

        Ok(DebugRequest::Launch(request))
    }
}

fn run_to_build(run: &TaskTemplate) -> Option<(TaskTemplate, Value)> {
    let mut arguments = run.args.iter().skip(1).cloned();
    let mut project = None;
    let mut build_arguments = Vec::new();
    let mut env = run.env.clone();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--" => break,
            // `dotnet build` takes the project positionally.
            "--project" => project = arguments.next(),
            "--launch-profile" | "-lp" => {
                env.insert(LAUNCH_PROFILE_VARIABLE.to_owned(), arguments.next()?);
            }
            "--no-launch-profile" => {
                env.insert(NO_LAUNCH_PROFILE_VARIABLE.to_owned(), "1".to_owned());
            }
            // Options `dotnet build` would reject.
            "--no-build" => {}
            _ => match argument
                .strip_prefix("--project=")
                .or_else(|| argument.strip_prefix("--project:"))
            {
                Some(path) => project = Some(path.to_owned()),
                None => build_arguments.push(argument),
            },
        }
    }
    let program_arguments: Vec<String> = arguments.collect();

    let template = TaskTemplate {
        args: std::iter::once("build".to_owned())
            .chain(project)
            .chain(build_arguments)
            .collect(),
        env,
        ..run.clone()
    };
    // Merged over the launch request, so only set `args` when there are some:
    // an empty array would erase the launch profile's `commandLineArgs`.
    let config = if program_arguments.is_empty() {
        Value::Null
    } else {
        json!({ "args": program_arguments })
    };
    Some((template, config))
}

fn test_to_build(test: &TaskTemplate) -> Option<(TaskTemplate, Value)> {
    let test_arguments = &test.args[1..];
    let mut build_arguments = vec!["build".to_owned()];
    let mut arguments = test_arguments.iter();
    if let Some(first) = test_arguments.first()
        && !first.starts_with('-')
    {
        build_arguments.push(first.clone());
        arguments.next();
    }
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            break;
        }
        if BUILD_OPTIONS_WITH_VALUE.contains(&argument.as_str()) {
            build_arguments.push(argument.clone());
            build_arguments.push(arguments.next()?.clone());
        } else if argument.starts_with("-p:") || argument.starts_with("--property:") {
            build_arguments.push(argument.clone());
        }
    }

    let mut env = test.env.clone();
    env.insert(
        TEST_ARGUMENTS_VARIABLE.to_owned(),
        test.args.join(&ARGUMENT_SEPARATOR.to_string()),
    );
    let template = TaskTemplate {
        args: build_arguments,
        env,
        ..test.clone()
    };
    Some((template, Value::Null))
}

/// The project a `dotnet build`/`dotnet test` command line refers to: its
/// first positional argument, or the working directory when there is none.
fn project_argument(arguments: &[String], cwd: &Path) -> PathBuf {
    match arguments.get(1) {
        Some(project) if !project.starts_with('-') => cwd.join(project),
        _ => cwd.to_path_buf(),
    }
}

fn project_directory(project: &Path) -> Option<PathBuf> {
    let extension = project.extension().and_then(|extension| extension.to_str());
    match extension {
        Some("csproj" | "fsproj" | "vbproj") => project.parent().map(Path::to_path_buf),
        // A solution has no single launch profile to apply.
        Some("sln" | "slnx" | "slnf") => None,
        _ => Some(project.to_path_buf()),
    }
}

async fn target_path(
    build_config: &SpawnInTerminal,
    build_arguments: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<String> {
    let target_path =
        msbuild_property(build_config, build_arguments, "TargetPath", cwd, env).await?;
    if !target_path.is_empty() {
        return Ok(target_path);
    }

    // A multi-targeted project has no single TargetPath until a framework is
    // chosen; pick the first one, which is what `dotnet run` asks you to do.
    let frameworks =
        msbuild_property(build_config, build_arguments, "TargetFrameworks", cwd, env).await?;
    let framework = frameworks
        .split(';')
        .map(str::trim)
        .find(|framework| !framework.is_empty())
        .context("MSBuild reported no TargetPath; pass `-f <framework>` to the task")?;
    let mut arguments = build_arguments.to_vec();
    arguments.extend(["-f".to_owned(), framework.to_owned()]);
    let target_path = msbuild_property(build_config, &arguments, "TargetPath", cwd, env).await?;
    anyhow::ensure!(
        !target_path.is_empty(),
        "MSBuild reported no TargetPath for framework {framework}"
    );
    Ok(target_path)
}

async fn msbuild_property(
    build_config: &SpawnInTerminal,
    build_arguments: &[String],
    property: &str,
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<String> {
    let mut arguments = build_arguments.to_vec();
    arguments.push(format!("-getProperty:{property}"));
    arguments.push("-nologo".to_owned());
    let builder = ShellBuilder::new(&build_config.shell, cfg!(windows)).non_interactive();
    let output = builder
        .build_smol_command(Some("dotnet".into()), &arguments)
        .envs(env)
        .current_dir(cwd)
        .output()
        .await
        .context("running dotnet")?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() {
        // MSBuild reports most errors on stdout.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = if stderr.trim().is_empty() {
            stdout.as_str()
        } else {
            stderr.trim()
        };
        anyhow::bail!("`dotnet {}` failed: {reason}", arguments.join(" "));
    }
    Ok(stdout)
}

/// Runs the tests with the test host waiting for a debugger, and returns its
/// process id so netcoredbg can attach. The test run keeps going in the
/// background; its output goes to the log.
async fn attach_to_test_host(
    build_config: &SpawnInTerminal,
    mut arguments: Vec<String>,
    cwd: &Path,
    env: HashMap<String, String>,
    executor: BackgroundExecutor,
) -> Result<DebugRequest> {
    let delimiter = arguments
        .iter()
        .position(|argument| argument == "--")
        .unwrap_or(arguments.len());
    if !arguments[..delimiter]
        .iter()
        .any(|argument| argument == "--no-build")
    {
        arguments.insert(delimiter, "--no-build".to_owned());
    }
    // Microsoft.Testing.Platform can't pause for a debugger outside Windows (its
    // only switch calls `Debugger.Launch`). MTP projects built with MSTest.Sdk
    // and similar also ship the VSTest bridge, so route them through VSTest,
    // whose test host does pause.
    arguments.insert(
        delimiter,
        "-p:TestingPlatformDotnetTestSupport=false".to_owned(),
    );

    let builder = ShellBuilder::new(&build_config.shell, cfg!(windows)).non_interactive();
    let mut child = builder
        .build_smol_command(Some("dotnet".into()), &arguments)
        .envs(&env)
        // Makes the test host print its process id and wait for a debugger.
        .env("VSTEST_HOST_DEBUG", "1")
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running dotnet test")?;

    let stdout = child.stdout.take().context("dotnet test has no stdout")?;
    let stderr = child.stderr.take().context("dotnet test has no stderr")?;
    let mut lines = futures::stream::select(
        BufReader::new(stdout).lines(),
        BufReader::new(stderr).lines(),
    );

    let mut output = Vec::new();
    let process_id = smol::future::or(
        async {
            while let Some(line) = lines.next().await {
                let line = line?;
                if let Some(process_id) = test_host_process_id(&line) {
                    return Ok(Some(process_id));
                }
                output.push(line);
            }
            anyhow::Ok(None)
        },
        async {
            executor.timer(TEST_HOST_ATTACH_TIMEOUT).await;
            anyhow::bail!(
                "timed out after {}s waiting for the test host to start",
                TEST_HOST_ATTACH_TIMEOUT.as_secs()
            )
        },
    )
    .await;

    let process_id = match process_id {
        Ok(Some(process_id)) => process_id,
        Ok(None) => {
            child.status().await.log_err();
            let tail = output
                .iter()
                .rev()
                .take(20)
                .rev()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            anyhow::bail!(
                "`dotnet {}` exited before a test host started:\n{tail}",
                arguments.join(" ")
            );
        }
        Err(error) => {
            child.kill().log_err();
            return Err(error);
        }
    };

    executor
        .spawn(async move {
            while let Some(Ok(line)) = lines.next().await {
                log::info!("dotnet test: {line}");
            }
            match child.status().await {
                Ok(status) => log::info!("dotnet test exited with {status}"),
                Err(error) => log::error!("waiting for dotnet test: {error}"),
            }
        })
        .detach();

    Ok(DebugRequest::Attach(AttachRequest {
        process_id: Some(process_id),
    }))
}

/// Both test platforms print a line like `Process Id: 12345, Name: testhost`.
fn test_host_process_id(line: &str) -> Option<u32> {
    let (_, rest) = line.split_once("Process Id:")?;
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfile {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub command_name: Option<String>,
    #[serde(default)]
    pub command_line_args: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub application_url: Option<String>,
    #[serde(default)]
    pub environment_variables: HashMap<String, String>,
}

impl LaunchProfile {
    /// Profiles `dotnet run` can launch itself. The others start IIS Express,
    /// Docker, or another executable.
    pub fn is_project(&self) -> bool {
        self.command_name.as_deref() == Some("Project")
    }

    fn apply(&self, project_dir: &Path, request: &mut LaunchRequest) {
        for (name, value) in &self.environment_variables {
            request.env.insert(name.clone(), value.clone());
        }
        if let Some(url) = &self.application_url
            && !request.env.contains_key("ASPNETCORE_URLS")
        {
            request
                .env
                .insert("ASPNETCORE_URLS".to_owned(), url.clone());
        }
        if let Some(arguments) = &self.command_line_args {
            request.args = shlex::split(arguments)
                .unwrap_or_else(|| arguments.split_whitespace().map(str::to_owned).collect());
        }
        if let Some(directory) = &self.working_directory {
            let directory =
                directory.replace("$(ProjectDir)", &format!("{}/", project_dir.display()));
            request.cwd = Some(project_dir.join(directory));
        }
    }
}

/// The profiles in a `Properties/launchSettings.json`, in file order.
pub fn launch_profiles(contents: &str) -> Result<Vec<LaunchProfile>> {
    #[derive(Deserialize)]
    struct LaunchSettings {
        #[serde(default)]
        profiles: serde_json::Map<String, Value>,
    }
    let settings: LaunchSettings = serde_json_lenient::from_str(contents)?;
    settings
        .profiles
        .into_iter()
        .map(|(name, profile)| {
            let mut profile: LaunchProfile = serde_json::from_value(profile)
                .with_context(|| format!("launch profile `{name}`"))?;
            profile.name = name;
            Ok(profile)
        })
        .collect()
}

enum ProfileSelection {
    Default,
    Named(String),
    None,
}

impl ProfileSelection {
    fn pick<'a>(
        &self,
        profiles: &'a [LaunchProfile],
        settings_path: &Path,
    ) -> Result<Option<&'a LaunchProfile>> {
        match self {
            // `dotnet run` uses the first `Project` profile when none is named.
            Self::Default => Ok(profiles.iter().find(|profile| profile.is_project())),
            Self::Named(name) => profiles
                .iter()
                .find(|profile| &profile.name == name)
                .map(Some)
                .with_context(|| {
                    format!("no launch profile `{name}` in {}", settings_path.display())
                }),
            Self::None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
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
}
