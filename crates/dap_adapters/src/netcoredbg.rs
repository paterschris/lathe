use anyhow::{Context as _, bail};
use collections::HashMap;
use dap::{
    StartDebuggingRequestArguments,
    adapters::{
        DebugTaskDefinition, DownloadedFileType, download_adapter_from_github,
        latest_github_release,
    },
};
use futures::StreamExt as _;
use gpui::{AsyncApp, SharedString};
use language::LanguageName;
use log::warn;
use std::{env::consts, ffi::OsStr, path::PathBuf, sync::OnceLock};

use crate::*;

/// Samsung's open-source .NET debugger. Microsoft's `vsdbg` is licensed for
/// Visual Studio and VS Code only, so this is the debugger every non-Microsoft
/// editor ships.
#[derive(Default, Debug)]
pub(crate) struct NetcoredbgDebugAdapter {
    binary_path: OnceLock<PathBuf>,
}

impl NetcoredbgDebugAdapter {
    // Matches the name used by the C# extension so existing `debug.json` files
    // and `dap.netcoredbg` settings keep working.
    const ADAPTER_NAME: &'static str = "netcoredbg";
    const GITHUB_REPO: &'static str = "Samsung/netcoredbg";

    fn asset_name() -> Result<(&'static str, DownloadedFileType)> {
        Ok(match (consts::OS, consts::ARCH) {
            ("macos", "aarch64") => ("netcoredbg-osx-arm64.zip", DownloadedFileType::Zip),
            ("linux", "aarch64") => ("netcoredbg-linux-arm64.tar.gz", DownloadedFileType::GzipTar),
            ("linux", "x86_64") => ("netcoredbg-linux-amd64.tar.gz", DownloadedFileType::GzipTar),
            ("windows", "x86_64") => ("netcoredbg-win64.zip", DownloadedFileType::Zip),
            (os, arch) => bail!(
                "netcoredbg publishes no build for {os} {arch}. Build it from \
                https://github.com/{} and set `dap.netcoredbg.binary` in your settings.",
                Self::GITHUB_REPO
            ),
        })
    }

    fn executable_in(version_dir: &std::path::Path) -> PathBuf {
        // Every release archive extracts to a `netcoredbg/` directory.
        version_dir
            .join("netcoredbg")
            .join(format!("netcoredbg{}", consts::EXE_SUFFIX))
    }

    async fn install(&self, delegate: &Arc<dyn DapDelegate>) -> Result<PathBuf> {
        if let Some(path) = self.binary_path.get() {
            return Ok(path.clone());
        }

        let install = async {
            let (asset_name, file_type) = Self::asset_name()?;
            let release =
                latest_github_release(Self::GITHUB_REPO, true, false, delegate.http_client())
                    .await?;
            let asset = release
                .assets
                .iter()
                .find(|asset| asset.name == asset_name)
                .with_context(|| {
                    format!(
                        "netcoredbg {} has no asset `{asset_name}`",
                        release.tag_name
                    )
                })?;
            let version_dir = download_adapter_from_github(
                Self::ADAPTER_NAME.into(),
                AdapterVersion {
                    tag_name: release.tag_name.clone(),
                    url: asset.browser_download_url.clone(),
                },
                file_type,
                delegate.as_ref(),
            )
            .await?;
            anyhow::Ok(Self::executable_in(&version_dir))
        }
        .await;

        let path = match install {
            Ok(path) => path,
            Err(error) => {
                let adapter_dir = paths::debug_adapters_dir().join(Self::ADAPTER_NAME);
                let mut cached = None;
                if let Ok(mut entries) = delegate.fs().read_dir(&adapter_dir).await {
                    while let Some(Ok(version_dir)) = entries.next().await {
                        let candidate = Self::executable_in(&version_dir);
                        if delegate.fs().is_file(&candidate).await {
                            cached = Some(candidate);
                            break;
                        }
                    }
                }
                let path = cached.ok_or(error)?;
                warn!("Failed to fetch the latest netcoredbg, using cached {path:?}");
                path
            }
        };

        anyhow::ensure!(
            delegate.fs().is_file(&path).await,
            "netcoredbg was downloaded but {path:?} does not exist"
        );
        self.binary_path.set(path.clone()).ok();
        Ok(path)
    }
}

#[async_trait(?Send)]
impl DebugAdapter for NetcoredbgDebugAdapter {
    fn name(&self) -> DebugAdapterName {
        DebugAdapterName(Self::ADAPTER_NAME.into())
    }

    fn adapter_language_name(&self) -> Option<LanguageName> {
        Some(SharedString::new_static("CSharp").into())
    }

    async fn config_from_zed_format(&self, zed_scenario: ZedDebugConfig) -> Result<DebugScenario> {
        let mut config = serde_json::Map::default();
        match &zed_scenario.request {
            dap::DebugRequest::Attach(attach) => {
                config.insert("request".into(), "attach".into());
                config.insert("processId".into(), attach.process_id.into());
            }
            dap::DebugRequest::Launch(launch) => {
                config.insert("request".into(), "launch".into());
                config.insert("program".into(), launch.program.clone().into());
                config.insert("args".into(), launch.args.clone().into());
                if let Some(cwd) = &launch.cwd {
                    config.insert("cwd".into(), cwd.to_string_lossy().into_owned().into());
                }
                if !launch.env.is_empty() {
                    config.insert("env".into(), launch.env_json());
                }
                config.insert(
                    "stopAtEntry".into(),
                    zed_scenario.stop_on_entry.unwrap_or(false).into(),
                );
                config.insert("justMyCode".into(), true.into());
            }
        }

        Ok(DebugScenario {
            adapter: zed_scenario.adapter,
            label: zed_scenario.label,
            build: None,
            config: serde_json::Value::Object(config),
            tcp_connection: None,
        })
    }

    async fn get_binary(
        &self,
        delegate: &Arc<dyn DapDelegate>,
        task_definition: &DebugTaskDefinition,
        user_installed_path: Option<PathBuf>,
        user_args: Option<Vec<String>>,
        user_env: Option<HashMap<String, String>>,
        _cx: &mut AsyncApp,
    ) -> Result<DebugAdapterBinary> {
        let command = if let Some(path) = user_installed_path {
            path
        } else if let Some(path) = delegate.which(OsStr::new("netcoredbg")).await {
            path
        } else {
            self.install(delegate).await?
        };

        let cwd = task_definition
            .config
            .get("cwd")
            .and_then(|cwd| cwd.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| delegate.worktree_root_path().to_path_buf());

        let mut configuration = task_definition.config.clone();
        let mut envs = user_env.unwrap_or_default();
        if let Some(configuration) = configuration.as_object_mut() {
            configuration
                .entry("cwd")
                .or_insert_with(|| cwd.to_string_lossy().into_owned().into());
            crate::go::handle_envs(configuration, &mut envs, Some(&cwd), delegate.fs()).await;
        }

        let mut arguments = user_args.unwrap_or_default();
        if !arguments
            .iter()
            .any(|argument| argument.starts_with("--interpreter"))
        {
            arguments.insert(0, "--interpreter=vscode".into());
        }

        Ok(DebugAdapterBinary {
            command: Some(command.to_string_lossy().into_owned()),
            arguments,
            cwd: Some(cwd),
            envs,
            connection: None,
            request_args: StartDebuggingRequestArguments {
                request: self.request_kind(&task_definition.config).await?,
                configuration,
            },
        })
    }

    fn dap_schema(&self) -> serde_json::Value {
        let common = json!({
            "justMyCode": {
                "type": "boolean",
                "description": "Only stop in and step through user code; skip framework and library code.",
                "default": true
            },
            "enableStepFiltering": {
                "type": "boolean",
                "description": "Step over properties and operators instead of into them.",
                "default": true
            },
            "symbolOptions": {
                "type": "object",
                "description": "Where to look for .pdb symbol files.",
                "properties": {
                    "searchPaths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Extra directories to search for symbols."
                    },
                    "searchMicrosoftSymbolServer": {
                        "type": "boolean",
                        "default": false
                    }
                }
            }
        });
        let launch = json!({
            "program": {
                "type": "string",
                "description": "Path to the built assembly (.dll) or apphost executable to debug."
            },
            "args": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Command line arguments passed to the program.",
                "default": []
            },
            "cwd": {
                "type": "string",
                "description": "Working directory of the program. ASP.NET Core resolves appsettings.json relative to it.",
                "default": "${ZED_WORKTREE_ROOT}"
            },
            "env": {
                "type": "object",
                "additionalProperties": { "type": "string" },
                "description": "Environment variables for the program, for example ASPNETCORE_ENVIRONMENT.",
                "default": {}
            },
            "envFile": {
                "type": ["string", "array"],
                "items": { "type": "string" },
                "description": "Path(s) to dotenv files whose variables are added to `env`."
            },
            "stopAtEntry": {
                "type": "boolean",
                "description": "Break at the program's entry point.",
                "default": false
            }
        });
        let attach = json!({
            "processId": {
                "anyOf": [
                    { "type": "integer" },
                    { "type": "string", "enum": ["$ZED_PICK_PID"] }
                ],
                "description": "Process to attach to. Use $ZED_PICK_PID to choose one from a list."
            }
        });

        json!({
            "oneOf": [
                {
                    "allOf": [
                        {
                            "type": "object",
                            "required": ["request", "program"],
                            "properties": {
                                "request": { "type": "string", "enum": ["launch"] }
                            }
                        },
                        { "type": "object", "properties": common },
                        { "type": "object", "properties": launch }
                    ]
                },
                {
                    "allOf": [
                        {
                            "type": "object",
                            "required": ["request", "processId"],
                            "properties": {
                                "request": { "type": "string", "enum": ["attach"] }
                            }
                        },
                        { "type": "object", "properties": common },
                        { "type": "object", "properties": attach }
                    ]
                }
            ]
        })
    }
}
