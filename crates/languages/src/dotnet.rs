use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use collections::HashMap;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Entity, Task};
use language::{Buffer, ContextLocation, ContextProvider, LanguageToolchainStore};
use project::{
    Fs,
    debugger::locators::dotnet::{LaunchProfile, launch_profiles},
};
use task::{TaskTemplate, TaskTemplates, TaskVariables, VariableName};

const PROJECT_EXTENSIONS: &[&str] = &["csproj", "fsproj", "vbproj"];
const SOLUTION_EXTENSIONS: &[&str] = &["sln", "slnx"];

/// `Namespace.Class.Method` around the cursor, for `dotnet test --filter`.
const TEST_FILTER_VARIABLE: VariableName =
    VariableName::Custom(std::borrow::Cow::Borrowed("DOTNET_TEST_FILTER"));

/// .NET tasks for C#, which itself comes from an extension: one `dotnet run`
/// per runnable project and launch profile in the current solution, and
/// `dotnet test` for the project or the test under the cursor. Their debug
/// variants come from the `dotnet` debug locator.
pub(crate) struct DotnetContextProvider {
    fs: Arc<dyn Fs>,
}

impl DotnetContextProvider {
    pub fn new(fs: Arc<dyn Fs>) -> Self {
        Self { fs }
    }
}

impl ContextProvider for DotnetContextProvider {
    fn build_context(
        &self,
        _variables: &TaskVariables,
        location: ContextLocation<'_>,
        _project_env: Option<HashMap<String, String>>,
        _toolchains: Arc<dyn LanguageToolchainStore>,
        cx: &mut App,
    ) -> Task<Result<TaskVariables>> {
        let location = location.file_location;
        let snapshot = location.buffer.read(cx).snapshot();
        let names: Vec<String> = snapshot
            .symbols_containing(location.range.start, None)
            .into_iter()
            .map(|symbol| {
                let range = symbol
                    .name_ranges
                    .last()
                    .cloned()
                    .unwrap_or(0..symbol.text.len());
                symbol.text.get(range).unwrap_or(&symbol.text).to_owned()
            })
            .collect();

        let mut variables = TaskVariables::default();
        if !names.is_empty() {
            variables.insert(TEST_FILTER_VARIABLE, names.join("."));
        }
        Task::ready(Ok(variables))
    }

    fn associated_tasks(
        &self,
        buffer: Option<Entity<Buffer>>,
        cx: &App,
    ) -> Task<Option<TaskTemplates>> {
        let Some(buffer) = buffer else {
            return Task::ready(None);
        };
        let Some(file) = project::File::from_dyn(buffer.read(cx).file()) else {
            return Task::ready(None);
        };
        let Some(worktree_root) = file.worktree.read(cx).root_dir() else {
            return Task::ready(None);
        };
        let file_abs_path = worktree_root.join(file.path.as_std_path());

        let fs = self.fs.clone();
        cx.background_spawn(async move {
            dotnet_tasks(fs.as_ref(), &file_abs_path, &worktree_root).await
        })
    }
}

async fn dotnet_tasks(
    fs: &dyn Fs,
    file_abs_path: &Path,
    worktree_root: &Path,
) -> Option<TaskTemplates> {
    let current = match nearest_project(fs, file_abs_path, worktree_root).await {
        Some(path) => DotnetProject::load(fs, path).await,
        None => None,
    };

    let mut projects = Vec::new();
    for solution in solutions_around(fs, file_abs_path, worktree_root).await {
        for path in solution_projects(fs, &solution).await {
            if current.as_ref().is_some_and(|current| current.path == path)
                || projects
                    .iter()
                    .any(|project: &DotnetProject| project.path == path)
            {
                continue;
            }
            if let Some(project) = DotnetProject::load(fs, path).await {
                projects.push(project);
            }
        }
    }
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(current) = current {
        projects.insert(0, current);
    }

    let mut templates = Vec::new();
    for (index, project) in projects.iter().enumerate() {
        if project.is_test {
            templates.extend(project.test_tasks(index == 0));
        } else if project.is_runnable {
            templates.extend(project.run_tasks());
        }
    }
    (!templates.is_empty()).then_some(TaskTemplates(templates))
}

struct DotnetProject {
    path: PathBuf,
    name: String,
    is_runnable: bool,
    is_test: bool,
    launch_profiles: Vec<LaunchProfile>,
}

impl DotnetProject {
    async fn load(fs: &dyn Fs, path: PathBuf) -> Option<Self> {
        let contents = fs.load(&path).await.ok()?;
        let directory = path.parent()?;
        let name = path.file_stem()?.to_string_lossy().into_owned();
        let launch_profiles = match fs
            .load(&directory.join("Properties").join("launchSettings.json"))
            .await
        {
            Ok(settings) => launch_profiles(&settings).unwrap_or_else(|error| {
                log::warn!("Ignoring launchSettings.json of {name}: {error:#}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Some(Self {
            is_runnable: is_runnable_project(&contents),
            is_test: is_test_project(&contents),
            path,
            name,
            launch_profiles,
        })
    }

    fn directory(&self) -> String {
        self.path
            .parent()
            .map(|directory| directory.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn task(&self, label: String, args: Vec<String>) -> TaskTemplate {
        TaskTemplate {
            label,
            command: "dotnet".to_owned(),
            args,
            cwd: Some(self.directory()),
            ..TaskTemplate::default()
        }
    }

    fn run_tasks(&self) -> Vec<TaskTemplate> {
        let project = self.path.to_string_lossy().into_owned();
        let run = vec!["run".to_owned(), "--project".to_owned(), project];
        let mut tasks = vec![self.task(format!("dotnet run {}", self.name), run.clone())];

        // With a single profile the plain task already uses it.
        let profiles: Vec<_> = self
            .launch_profiles
            .iter()
            .filter(|profile| profile.is_project())
            .collect();
        if profiles.len() > 1 {
            for profile in profiles {
                let mut args = run.clone();
                args.extend(["--launch-profile".to_owned(), profile.name.clone()]);
                tasks.push(self.task(format!("dotnet run {} ({})", self.name, profile.name), args));
            }
        }
        tasks
    }

    fn test_tasks(&self, is_current: bool) -> Vec<TaskTemplate> {
        let project = self.path.to_string_lossy().into_owned();
        let mut tasks = vec![self.task(
            format!("dotnet test {}", self.name),
            vec!["test".to_owned(), project.clone()],
        )];
        // The symbol under the cursor only means something in its own project.
        if is_current {
            tasks.push(self.task(
                format!(
                    "dotnet test {}: {}",
                    self.name,
                    TEST_FILTER_VARIABLE.template_value()
                ),
                vec![
                    "test".to_owned(),
                    project,
                    "--filter".to_owned(),
                    format!(
                        "FullyQualifiedName~{}",
                        TEST_FILTER_VARIABLE.template_value()
                    ),
                ],
            ));
        }
        tasks
    }
}

/// Executables, web apps and worker services; libraries can't be run.
fn is_runnable_project(contents: &str) -> bool {
    let contents = contents.to_ascii_lowercase();
    contents.contains("<outputtype>exe</outputtype>")
        || contents.contains("<outputtype>winexe</outputtype>")
        || contents.contains("sdk=\"microsoft.net.sdk.web\"")
        || contents.contains("sdk=\"microsoft.net.sdk.worker\"")
        || contents.contains("sdk=\"microsoft.net.sdk.blazorwebassembly\"")
        || contents.contains("sdk=\"aspire.apphost.sdk")
        || contents.contains("<isaspirehost>true</isaspirehost>")
}

fn is_test_project(contents: &str) -> bool {
    let contents = contents.to_ascii_lowercase();
    contents.contains("<istestproject>true</istestproject>")
        || contents.contains("include=\"microsoft.net.test.sdk\"")
        || contents.contains("sdk=\"mstest.sdk")
        || contents.contains("<testingplatformdotnettestsupport>true")
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extensions.contains(&extension))
}

async fn files_with_extension(fs: &dyn Fs, directory: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(mut entries) = fs.read_dir(directory).await {
        while let Some(entry) = entries.next().await {
            if let Ok(path) = entry
                && has_extension(&path, extensions)
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Walks up from the file to the nearest project file, stopping at the
/// worktree root so we never leave the project the user opened.
async fn nearest_project(
    fs: &dyn Fs,
    file_abs_path: &Path,
    worktree_root: &Path,
) -> Option<PathBuf> {
    let mut directory = file_abs_path.parent()?;
    loop {
        if let Some(project) = files_with_extension(fs, directory, PROJECT_EXTENSIONS)
            .await
            .into_iter()
            .next()
        {
            return Some(project);
        }
        if directory == worktree_root {
            return None;
        }
        directory = directory.parent()?;
    }
}

async fn solutions_around(fs: &dyn Fs, file_abs_path: &Path, worktree_root: &Path) -> Vec<PathBuf> {
    let mut solutions = Vec::new();
    let Some(mut directory) = file_abs_path.parent() else {
        return solutions;
    };
    loop {
        solutions.extend(files_with_extension(fs, directory, SOLUTION_EXTENSIONS).await);
        if directory == worktree_root {
            break;
        }
        let Some(parent) = directory.parent() else {
            break;
        };
        directory = parent;
    }
    solutions
}

async fn solution_projects(fs: &dyn Fs, solution: &Path) -> Vec<PathBuf> {
    let (Ok(contents), Some(directory)) = (fs.load(solution).await, solution.parent()) else {
        return Vec::new();
    };
    let relative_paths = if has_extension(solution, &["slnx"]) {
        slnx_project_paths(&contents)
    } else {
        sln_project_paths(&contents)
    };
    relative_paths
        .into_iter()
        // Solutions always use Windows separators.
        .map(|path| directory.join(path.replace('\\', "/")))
        .filter(|path| has_extension(path, PROJECT_EXTENSIONS))
        .collect()
}

/// `Project("{type}") = "Name", "src\App\App.csproj", "{id}"`
fn sln_project_paths(contents: &str) -> Vec<String> {
    contents
        .lines()
        .filter(|line| line.trim_start().starts_with("Project("))
        .filter_map(|line| {
            let (_, rest) = line.split_once('=')?;
            rest.split(',')
                .nth(1)
                .map(|path| path.trim().trim_matches('"').to_owned())
        })
        .collect()
}

/// `<Project Path="src/App/App.csproj" />`
fn slnx_project_paths(contents: &str) -> Vec<String> {
    contents
        .split("<Project ")
        .skip(1)
        .filter_map(|element| {
            let (_, rest) = element.split_once("Path=\"")?;
            rest.split_once('"').map(|(path, _)| path.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_solution_files() {
        let sln = r#"
Microsoft Visual Studio Solution File, Format Version 12.00
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Api", "src\Api\Api.csproj", "{1}"
EndProject
Project("{2150E333-8FDC-42A3-9474-1A3956D46DE8}") = "src", "src", "{2}"
EndProject
"#;
        assert_eq!(sln_project_paths(sln), ["src\\Api\\Api.csproj", "src"]);

        let slnx = r#"<Solution>
  <Folder Name="/src/">
    <Project Path="src/Api/Api.csproj" />
  </Folder>
  <Project Path="tests/Api.Tests/Api.Tests.csproj" Type="Classic C#" />
</Solution>"#;
        assert_eq!(
            slnx_project_paths(slnx),
            ["src/Api/Api.csproj", "tests/Api.Tests/Api.Tests.csproj"]
        );
    }

    #[test]
    fn classifies_projects() {
        let web = r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net9.0</TargetFramework></PropertyGroup></Project>"#;
        assert!(is_runnable_project(web));
        assert!(!is_test_project(web));

        let library = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net9.0</TargetFramework></PropertyGroup></Project>"#;
        assert!(!is_runnable_project(library));

        let tests = r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.12.0" />
    <PackageReference Include="xunit" Version="2.9.2" />
  </ItemGroup>
</Project>"#;
        assert!(is_test_project(tests));
    }
}
