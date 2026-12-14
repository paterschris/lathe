//! Buffers and buffer diffs synthesized from the patch, with the read-only file they report.

use super::*;

pub(super) async fn build_buffer(
    mut text: String,
    blob: Arc<dyn File>,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Entity<Buffer>> {
    let line_ending = LineEnding::detect(&text);
    LineEnding::normalize(&mut text);
    let text = Rope::from(text);
    let language = cx.update(|cx| language_registry.language_for_file(&blob, Some(&text), cx));
    let language = if let Some(language) = language {
        language_registry
            .load_language(language)
            .await
            .ok()
            .and_then(|e| e.log_err())
    } else {
        None
    };
    let buffer = cx.new(|cx| {
        let buffer = TextBuffer::new_normalized(
            ReplicaId::LOCAL,
            cx.entity_id().as_non_zero_u64().into(),
            line_ending,
            text,
        );
        let mut buffer = Buffer::build(buffer, Some(blob), Capability::ReadWrite, cx);
        buffer.set_language_async(language, cx);
        buffer
    });
    Ok(buffer)
}

pub(super) async fn build_buffer_diff(
    mut old_text: Option<String>,
    buffer: &Entity<Buffer>,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Entity<BufferDiff>> {
    if let Some(old_text) = &mut old_text {
        LineEnding::normalize(old_text);
    }

    let language = cx.update(|cx| buffer.read(cx).language().cloned());
    let buffer = cx.update(|cx| buffer.read(cx).snapshot());

    // `BufferDiff::new` seeds the internal base-text buffer with the language and
    // registry so syntax highlighting is available for the deleted side, then
    // `set_base_text` populates that base buffer from `old_text` and computes and
    // applies the diff snapshot in one step.
    let diff =
        cx.new(|cx| BufferDiff::new(&buffer.text, language, Some(language_registry.clone()), cx));

    let base_text = old_text.map(|old_text| Arc::<str>::from(old_text.as_str()));
    diff.update(cx, |diff, cx| {
        diff.set_base_text(base_text, buffer.text.clone(), cx)
    })
    .await;

    Ok(diff)
}

/// Minimal read-only [`language::File`] for a pull-request diff buffer. These
/// buffers are synthesized from the unified patch and never touch disk, so the
/// file reports a historic disk state (mirroring the commit view's blobs).
pub(super) struct PrDiffFile {
    pub(super) path: Arc<RelPath>,
    pub(super) worktree_id: WorktreeId,
    pub(super) is_deleted: bool,
    pub(super) display_name: String,
}

impl File for PrDiffFile {
    fn as_local(&self) -> Option<&dyn language::LocalFile> {
        None
    }

    fn disk_state(&self) -> DiskState {
        DiskState::Historic {
            was_deleted: self.is_deleted,
        }
    }

    fn path_style(&self, _: &App) -> PathStyle {
        PathStyle::local()
    }

    fn path(&self) -> &Arc<RelPath> {
        &self.path
    }

    fn full_path(&self, _: &App) -> PathBuf {
        self.path.as_std_path().to_path_buf()
    }

    fn file_name<'a>(&'a self, _: &'a App) -> &'a str {
        self.display_name.as_str()
    }

    fn worktree_id(&self, _: &App) -> WorktreeId {
        self.worktree_id
    }

    fn to_proto(&self, _: &App) -> language::proto::File {
        // Pull-request diff buffers are display-only and never shared over
        // collab, so this is not expected to be reached. Describe the synthetic
        // file rather than panicking: a future caller getting an inert,
        // historic-looking file is recoverable, and a crash is not.
        language::proto::File {
            worktree_id: self.worktree_id.to_proto(),
            entry_id: None,
            path: self.path.as_unix_str().to_owned(),
            mtime: None,
            is_deleted: false,
            is_historic: true,
            is_private: false,
        }
    }

    fn is_private(&self) -> bool {
        false
    }

    fn can_open(&self) -> bool {
        true
    }
}
