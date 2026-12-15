use super::super::WasmState;
use super::super::lathe::LatheCapability;
use super::{LatheFileLocation, MAX_FILE_BYTES, to_wit_location, wit};
use anyhow::{Result, bail};

/// Creating, copying, moving or deleting a file or folder; see the
/// `workspace` interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatheFileOperation {
    CreateFile {
        path: String,
        text: String,
        overwrite: bool,
    },
    CreateFolder {
        path: String,
    },
    CopyFile {
        source: String,
        target: String,
        overwrite: bool,
    },
    Rename {
        source: String,
        target: String,
        overwrite: bool,
    },
    Delete {
        path: String,
        permanently: bool,
    },
}

impl LatheFileOperation {
    /// Checks the parts that don't need the files.
    pub fn validate(&self) -> Result<()> {
        let paths = match self {
            Self::CreateFile { path, text, .. } => {
                if text.len() > MAX_FILE_BYTES {
                    bail!(
                        "create-file takes up to {MAX_FILE_BYTES} bytes of text, got {}",
                        text.len()
                    );
                }
                vec![path]
            }
            Self::CreateFolder { path } | Self::Delete { path, .. } => vec![path],
            Self::CopyFile { source, target, .. } | Self::Rename { source, target, .. } => {
                vec![source, target]
            }
        };
        if paths.iter().any(|path| path.is_empty()) {
            bail!("the path is empty");
        }
        Ok(())
    }
}

impl WasmState {
    /// Runs a file operation, with the checks every one of them shares with
    /// `apply-edit`. Returns where the file or folder now is, if anywhere.
    pub(super) async fn file_operation(
        &mut self,
        operation: LatheFileOperation,
    ) -> Result<Option<LatheFileLocation>, String> {
        self.lathe
            .require(LatheCapability::WorkspaceManage)
            .map_err(|error| error.to_string())?;
        if !self.lathe.running_command {
            return Err(
                "files can only be created, copied, moved or deleted while handling \
                 something the user did: a command, a view event or a status item click"
                    .into(),
            );
        }
        operation.validate().map_err(|error| error.to_string())?;
        let Some(ui) = self.host.lathe_ui() else {
            return Err("changing files is not available here".to_string());
        };
        let window = self.lathe.workspace_window();
        self.on_main_thread(async move |cx| ui.file_operation(operation, window, cx).await)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    pub(super) async fn created(
        &mut self,
        operation: LatheFileOperation,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        Ok(self.file_operation(operation).await.and_then(|location| {
            location
                .map(to_wit_location)
                .ok_or_else(|| "the operation reported no location".to_string())
        }))
    }
}
