use std::path::PathBuf;

use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use workspace::{ItemId, WorkspaceDb, WorkspaceId};

pub struct LathePreviewDb(ThreadSafeConnection);

impl Domain for LathePreviewDb {
    const NAME: &str = stringify!(LathePreviewDb);

    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE lathe_extension_previews (
            workspace_id INTEGER,
            item_id INTEGER,
            abs_path BLOB,
            extension_id TEXT NOT NULL,
            preview_id TEXT NOT NULL,
            title TEXT NOT NULL,

            PRIMARY KEY(workspace_id, item_id),
            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(LathePreviewDb, [WorkspaceDb]);

impl LathePreviewDb {
    query! {
        pub async fn save_preview(
            item_id: ItemId,
            workspace_id: WorkspaceId,
            abs_path: PathBuf,
            extension_id: String,
            preview_id: String,
            title: String
        ) -> Result<()> {
            INSERT OR REPLACE INTO lathe_extension_previews(
                item_id, workspace_id, abs_path, extension_id, preview_id, title
            )
            VALUES (?, ?, ?, ?, ?, ?)
        }
    }

    query! {
        pub fn get_preview(
            item_id: ItemId,
            workspace_id: WorkspaceId
        ) -> Result<Option<(PathBuf, String, String, String)>> {
            SELECT abs_path, extension_id, preview_id, title
            FROM lathe_extension_previews
            WHERE item_id = ? AND workspace_id = ?
        }
    }
}

use super::*;

impl SerializableItem for ExtensionPreview {
    fn serialized_item_kind() -> &'static str {
        "LatheExtensionPreview"
    }

    fn deserialize(
        project: Entity<Project>,
        _workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = persistence::LathePreviewDb::global(cx);
        let backend = cx.try_global::<PreviewBackend>().cloned();
        window.spawn(cx, async move |cx| {
            let backend = backend.context("previews are not available")?;
            let (abs_path, extension_id, preview_id, title) = db
                .get_preview(item_id, workspace_id)?
                .context("no saved extension preview")?;
            let (worktree, path) = project
                .update(cx, |project, cx| {
                    project.find_or_create_worktree(abs_path, false, cx)
                })
                .await?;
            let project_path = ProjectPath {
                worktree_id: worktree.read_with(cx, |worktree, _| worktree.id()),
                path,
            };
            let buffer = project
                .update(cx, |project, cx| project.open_buffer(project_path, cx))
                .await?;
            cx.update(|window, cx| {
                cx.new(|cx| {
                    ExtensionPreview::new(
                        extension_id.into(),
                        preview_id.into(),
                        title.into(),
                        buffer,
                        backend,
                        window,
                        cx,
                    )
                })
            })
        })
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = persistence::LathePreviewDb::global(cx);
        workspace::delete_unloaded_items(
            alive_items,
            workspace_id,
            "lathe_extension_previews",
            &db,
            cx,
        )
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let file = self.buffer.read(cx).file()?;
        let abs_path: PathBuf = workspace
            .project()
            .read(cx)
            .worktree_for_id(file.worktree_id(cx), cx)?
            .read(cx)
            .absolutize(file.path());
        let db = persistence::LathePreviewDb::global(cx);
        let extension_id = self.extension_id.to_string();
        let preview_id = self.preview_id.to_string();
        let title = self.title.to_string();
        Some(cx.background_spawn(async move {
            db.save_preview(
                item_id,
                workspace_id,
                abs_path,
                extension_id,
                preview_id,
                title,
            )
            .await
        }))
    }

    fn should_serialize(&self, _event: &Self::Event) -> bool {
        false
    }
}
