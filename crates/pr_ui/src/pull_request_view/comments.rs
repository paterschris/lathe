//! Replying to review threads and composing new comments on the diff.

use super::*;

impl PullRequestView {
    /// Opens an inline reply composer for the thread rooted at `root_id`. A fresh
    /// auto-height editor is created and focused; it is rendered inside that
    /// thread's diff-editor block (see `render_comment_thread`).
    pub(super) fn start_reply(
        &mut self,
        root_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reply_in_flight {
            return;
        }
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 8, window, cx);
            editor.set_placeholder_text("Reply…", window, cx);
            editor
        });
        editor.focus_handle(cx).focus(window, cx);
        self.reply_target = Some(root_id);
        self.reply_editor = Some(editor);
        cx.notify();
    }

    pub(super) fn cancel_reply(&mut self, cx: &mut Context<Self>) {
        self.reply_target = None;
        self.reply_editor = None;
        cx.notify();
    }

    /// Expands or collapses a resolved thread. Notifies the diff editor (not the
    /// whole view) so only the affected block re-renders, avoiding a tab repaint.
    pub(super) fn toggle_thread_expanded(&mut self, root_id: u64, cx: &mut Context<Self>) {
        if !self.expanded_threads.remove(&root_id) {
            self.expanded_threads.insert(root_id);
        }
        if let Some(editor) = self.diff_editor.clone() {
            editor.update(cx, |_editor, cx| cx.notify());
        }
    }

    pub(super) fn submit_reply(&mut self, cx: &mut Context<Self>) {
        if self.reply_in_flight {
            return;
        }
        let Some(root_id) = self.reply_target else {
            return;
        };
        let Some(editor) = self.reply_editor.clone() else {
            return;
        };
        let body = editor.read(cx).text(cx).trim().to_string();
        if body.is_empty() {
            return;
        }
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.reply_in_flight = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = provider
                .post_review_comment(&remote, number, root_id, body.into(), auth, http_client)
                .await;
            this.update(cx, |this, cx| {
                this.reply_in_flight = false;
                match result {
                    Ok(()) => {
                        this.reply_target = None;
                        this.reply_editor = None;
                        surface_toast(&workspace, "Posted reply".into(), cx);
                        this.refresh(cx);
                    }
                    Err(error) => {
                        surface_toast(&workspace, action_error_message("Reply", &error, cx), cx)
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self._reply_task = Some(task);
    }

    pub(super) fn handle_diff_editor_event(
        &mut self,
        _editor: &Entity<Editor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let EditorEvent::AddPrCommentRequested {
            anchor,
            is_deleted,
            base_row,
        } = event
        {
            self.start_new_comment(*anchor, *is_deleted, *base_row, window, cx);
        }
    }

    /// Resolve a diff-editor gutter anchor back to a (file path, side, line) and
    /// open an inline composer block there for a new review comment.
    ///
    /// A clicked row is either post-image (added or context), which anchors to
    /// the RIGHT side at its new-file line, or a deleted line, which exists only
    /// in the diff's base text and anchors to the LEFT side at its old-file
    /// line. `base_row` carries the row within that base text for the latter.
    fn start_new_comment(
        &mut self,
        anchor: Anchor,
        is_deleted: bool,
        base_row: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multibuffer) = self.diff_multibuffer.clone() else {
            return;
        };
        let mb_snapshot = multibuffer.read(cx).snapshot(cx);
        let point = anchor.to_point(&mb_snapshot);
        let Some((buffer_snapshot, buffer_point)) = mb_snapshot.point_to_buffer_point(point) else {
            return;
        };
        let buffer_id = buffer_snapshot.remote_id();
        let row = buffer_point.row;
        let Some(map) = self
            .diff_file_maps
            .iter()
            .find(|map| map.buffer.read(cx).remote_id() == buffer_id)
        else {
            return;
        };
        let path = map.path.clone();
        // A deleted line resolves against the base text and its old-file line
        // numbering; everything else against the buffer and the new-file
        // numbering. In both cases a full-content buffer holds the whole file,
        // so row R is line R+1, while a patch-reconstructed one carries only the
        // hunk lines and needs its explicit map reversed.
        let (side, source_row, line_map) = if is_deleted {
            let Some(base_row) = base_row else {
                surface_toast(
                    &self.workspace,
                    "Could not work out which line this comment belongs to.".into(),
                    cx,
                );
                return;
            };
            (DiffCommentSide::Left, base_row, &map.old_line_to_row)
        } else {
            (DiffCommentSide::Right, row, &map.line_to_row)
        };
        let line = if map.full_content {
            source_row + 1
        } else {
            match line_map
                .iter()
                .find(|entry| *entry.1 == source_row)
                .map(|entry| *entry.0)
            {
                Some(line) => line,
                None => {
                    surface_toast(
                        &self.workspace,
                        "Could not work out which line this comment belongs to.".into(),
                        cx,
                    );
                    return;
                }
            }
        };

        // The click anchors to the start of the row, which a removed hunk right
        // above it shares, so the composer would open above the line. Anchor a
        // line that exists in the buffer to its end instead, like posted threads.
        let anchor = if is_deleted {
            anchor
        } else {
            let buffer_snapshot = map.buffer.read(cx).snapshot();
            mb_snapshot
                .anchor_in_buffer(line_end_anchor(&buffer_snapshot, row))
                .unwrap_or(anchor)
        };

        // Replace any composer that is already open.
        self.cancel_new_comment(cx);

        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 8, window, cx);
            editor.set_placeholder_text("Comment…", window, cx);
            editor
        });
        editor.focus_handle(cx).focus(window, cx);
        self.new_comment_editor = Some(editor);

        let weak_view = cx.weak_entity();
        let block_id = self.diff_editor.as_ref().and_then(|diff_editor| {
            diff_editor.update(cx, |diff_editor, cx| {
                diff_editor
                    .insert_blocks(
                        vec![BlockProperties {
                            placement: BlockPlacement::Below(anchor),
                            height: Some(1),
                            style: BlockStyle::Flex,
                            render: Arc::new(move |block_cx| {
                                render_new_comment_composer(&weak_view, block_cx)
                            }),
                            priority: 0,
                        }],
                        None,
                        cx,
                    )
                    .into_iter()
                    .next()
            })
        });

        self.new_comment = Some(NewComment {
            path,
            line,
            side,
            block_id,
        });
        cx.notify();
    }

    pub(super) fn cancel_new_comment(&mut self, cx: &mut Context<Self>) {
        if let Some(new_comment) = self.new_comment.take() {
            if let (Some(block_id), Some(diff_editor)) =
                (new_comment.block_id, self.diff_editor.clone())
            {
                diff_editor.update(cx, |diff_editor, cx| {
                    diff_editor.remove_blocks(HashSet::from_iter([block_id]), None, cx);
                });
            }
        }
        self.new_comment_editor = None;
        cx.notify();
    }

    pub(super) fn submit_new_comment(&mut self, cx: &mut Context<Self>) {
        if self.new_comment_in_flight {
            return;
        }
        let Some(new_comment) = self.new_comment.as_ref() else {
            return;
        };
        let (path, line, side) = (new_comment.path.clone(), new_comment.line, new_comment.side);
        let Some(editor) = self.new_comment_editor.clone() else {
            return;
        };
        let body = editor.read(cx).text(cx).trim().to_string();
        if body.is_empty() {
            return;
        }
        let commit_id = self
            .detail
            .as_ref()
            .map(|detail| detail.head_sha.clone())
            .unwrap_or_default();
        let provider = self.provider.clone();
        let remote = clone_remote(&self.remote);
        let number = self.number;
        let http_client = cx.http_client();
        let workspace = self.workspace.clone();
        self.new_comment_in_flight = true;
        cx.notify();
        let workspace_id = self.workspace.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            let result = provider
                .create_review_comment(
                    &remote,
                    number,
                    git::NewReviewComment {
                        commit_id,
                        path: path.into(),
                        line,
                        side,
                        body: body.into(),
                    },
                    auth,
                    http_client,
                )
                .await;
            this.update(cx, |this, cx| {
                this.new_comment_in_flight = false;
                match result {
                    Ok(()) => {
                        this.cancel_new_comment(cx);
                        surface_toast(&workspace, "Posted comment".into(), cx);
                        this.refresh(cx);
                    }
                    Err(error) => {
                        surface_toast(&workspace, action_error_message("Comment", &error, cx), cx)
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self._new_comment_task = Some(task);
    }
}
