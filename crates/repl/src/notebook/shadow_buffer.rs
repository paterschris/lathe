//! The notebook's live shared buffer.
//!
//! [`ShadowDocument`] is a pure projection: cells in, text out. This module holds the
//! running version of it. It owns one project-registered [`Buffer`] containing that
//! text and tracks each cell's position in it with anchors, so positions survive edits
//! made anywhere in the notebook.
//!
//! The point of it is that a cell editor can be an excerpt over this one buffer
//! instead of a detached `Buffer::local`. That gives a cell the project attachment it
//! needs for completions and diagnostics, and gives a language server one document in
//! which a name defined in an earlier cell is in scope.

use std::ops::Range;

use collections::HashMap;
use gpui::{App, Entity};
use language::{Anchor, Buffer, Language, LanguageRegistry, Point, ToOffset as _, ToPoint as _};
use nbformat::v4::{Cell, CellId, CellType};
use project::{Project, ProjectPath};
use std::sync::Arc;
use util::rel_path::RelPath;

use super::cell::CellBacking;
use super::shadow_document::ShadowDocument;

/// The hidden sibling file a notebook's projection is written to when
/// `jupyter.language_server_sidecar` is on.
///
/// Zed only registers language servers for buffers backed by a local file
/// (`LspStore::register_buffer_with_language_servers`, which returns early when
/// `File::from_dyn` yields `None` because "we don't support non-file URI schemes in our
/// LSP impl"). So a notebook's cells can only get completions and diagnostics if the
/// buffer they excerpt is a real file on disk.
///
/// The file is named after the notebook with a leading dot, sits beside it so relative
/// imports and the project's Python configuration resolve, and is removed when the
/// notebook closes.
pub struct SidecarPath {
    pub project_path: ProjectPath,
}

impl SidecarPath {
    /// Derives the sidecar path for `notebook_path`, using `extension` for the
    /// notebook's language (`py` for Python).
    ///
    /// Returns `None` when the notebook's own path has no file name, which a path
    /// pointing at a directory would not.
    pub fn for_notebook(notebook_path: &ProjectPath, extension: &str) -> Option<Self> {
        let file_name = notebook_path.path.file_name()?;
        let stem = file_name.strip_suffix(".ipynb").unwrap_or(file_name);
        let sidecar_name = format!(".{stem}.lathe.{extension}");

        let mut path = notebook_path
            .path
            .parent()
            .unwrap_or(RelPath::empty())
            .to_rel_path_buf();
        path.push_component(&sidecar_name).ok()?;

        Some(Self {
            project_path: ProjectPath {
                worktree_id: notebook_path.worktree_id,
                path: path.as_rel_path().into_arc(),
            },
        })
    }
}

/// Where a cell lives inside the shared buffer.
struct CellAnchors {
    /// The cell's own source. Biased so that typing at either edge stays inside the
    /// cell rather than leaking into the marker or the separator.
    source: Range<Anchor>,
    /// Everything belonging to the cell: marker line, source and trailing separator.
    /// Removing this range removes the cell.
    region: Range<Anchor>,
}

pub struct ShadowBuffer {
    buffer: Entity<Buffer>,
    cells: HashMap<CellId, CellAnchors>,
    /// Cell order as the buffer lays it out, which is what decides where a new cell's
    /// text is inserted.
    order: Vec<CellId>,
    comment_prefix: String,
}

impl ShadowBuffer {
    /// Derives the sidecar path for a notebook. See [`SidecarPath`].
    pub(super) fn sidecar_path(
        notebook_path: &ProjectPath,
        extension: &str,
    ) -> Option<SidecarPath> {
        SidecarPath::for_notebook(notebook_path, extension)
    }

    /// Projects `cells` into a buffer registered with `project`.
    ///
    /// The buffer is not backed by a file. A language server that requires a path will
    /// not attach to it; giving the projection a real path is a separate question from
    /// whether the projection itself is correct, and is tracked in the roadmap.
    pub fn new(
        project: &Entity<Project>,
        cells: &[Cell],
        language: Option<Arc<Language>>,
        comment_prefix: &str,
        cx: &mut App,
    ) -> Self {
        let document = ShadowDocument::from_cells(cells, comment_prefix);

        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(document.text(), language, true, cx)
        });

        let (anchors, order) = buffer.read_with(cx, |buffer, _| {
            let snapshot = buffer.snapshot();
            let mut anchors = HashMap::default();
            let mut order = Vec::with_capacity(document.cells().len());

            for cell in document.cells() {
                order.push(cell.id.clone());
                anchors.insert(
                    cell.id.clone(),
                    CellAnchors {
                        source: snapshot.anchor_before(cell.source_range.start)
                            ..snapshot.anchor_after(cell.source_range.end),
                        region: snapshot.anchor_before(cell.region_range.start)
                            ..snapshot.anchor_after(cell.region_range.end),
                    },
                );
            }

            (anchors, order)
        });

        Self {
            buffer,
            cells: anchors,
            order,
            comment_prefix: comment_prefix.to_string(),
        }
    }

    pub fn buffer(&self) -> &Entity<Buffer> {
        &self.buffer
    }

    /// The point range a cell editor should excerpt.
    pub fn source_range(&self, cell_id: &CellId, cx: &App) -> Option<Range<Point>> {
        let anchors = self.cells.get(cell_id)?;
        let snapshot = self.buffer.read(cx).snapshot();
        Some(anchors.source.start.to_point(&snapshot)..anchors.source.end.to_point(&snapshot))
    }

    /// A cell's current text, read back out of the shared buffer.
    pub fn source_for(&self, cell_id: &CellId, cx: &App) -> Option<String> {
        let anchors = self.cells.get(cell_id)?;
        let snapshot = self.buffer.read(cx).snapshot();
        let range =
            anchors.source.start.to_offset(&snapshot)..anchors.source.end.to_offset(&snapshot);
        Some(snapshot.text_for_range(range).collect())
    }

    /// Adds a code cell after `after`, or at the top when `after` is `None`.
    ///
    /// Only code cells are projected into the buffer. Markdown and raw cells appear in
    /// [`ShadowDocument`] in commented form for jupytext fidelity, but they keep their
    /// own buffers in the editor, so adding one here would create a range nothing
    /// excerpts.
    pub fn insert_code_cell(&mut self, cell_id: CellId, after: Option<&CellId>, cx: &mut App) {
        self.insert_code_cell_with_source(cell_id, after, "", cx);
    }

    /// Inserts a code cell carrying `source`, used both for a new empty cell and for
    /// the re-insertion half of a move.
    pub(super) fn insert_code_cell_with_source(
        &mut self,
        cell_id: CellId,
        after: Option<&CellId>,
        source: &str,
        cx: &mut App,
    ) {
        let marker = format!("{} %%", self.comment_prefix);
        let snapshot = self.buffer.read(cx).snapshot();

        let (offset, insert_index) = match after.and_then(|id| {
            self.cells
                .get(id)
                .map(|anchors| anchors.region.end.to_offset(&snapshot))
                .zip(self.order.iter().position(|existing| existing == id))
        }) {
            Some((offset, index)) => (offset, index + 1),
            None => (0, 0),
        };

        // A cell that is not the last one in the buffer needs the blank separator
        // after it; the last one does not, so that the buffer has no trailing blank.
        let is_last = insert_index == self.order.len();
        let leading = if is_last && offset > 0 { "\n" } else { "" };
        let trailing = if is_last { "\n" } else { "\n\n\n" };
        let text = format!("{leading}{marker}\n{source}{trailing}");

        let source_start = offset + leading.len() + marker.len() + 1;
        let source_end = source_start + source.len();

        self.buffer.update(cx, |buffer, cx| {
            buffer.edit([(offset..offset, text.clone())], None, cx);
        });

        let snapshot = self.buffer.read(cx).snapshot();
        self.cells.insert(
            cell_id.clone(),
            CellAnchors {
                source: snapshot.anchor_before(source_start)..snapshot.anchor_after(source_end),
                region: snapshot.anchor_before(offset)..snapshot.anchor_after(offset + text.len()),
            },
        );
        self.order.insert(insert_index, cell_id);
    }

    /// Moves a cell to sit after `after`, or to the top when `after` is `None`.
    ///
    /// Implemented as a remove and re-insert of the cell's text, so only the moved
    /// cell's anchors are invalidated; every other cell keeps its editor and its
    /// position. Returns the moved cell's new source range, which its editor has to
    /// re-excerpt.
    pub(super) fn move_cell(
        &mut self,
        cell_id: &CellId,
        after: Option<&CellId>,
        cx: &mut App,
    ) -> Option<Range<Point>> {
        let source = self.source_for(cell_id, cx)?;
        self.remove_cell(cell_id, cx);
        self.insert_code_cell_with_source(cell_id.clone(), after, &source, cx);
        self.source_range(cell_id, cx)
    }

    /// Removes a cell's text from the buffer. A cell with no projected text (markdown,
    /// raw) is simply forgotten.
    pub fn remove_cell(&mut self, cell_id: &CellId, cx: &mut App) {
        self.order.retain(|existing| existing != cell_id);

        let Some(anchors) = self.cells.remove(cell_id) else {
            return;
        };

        let snapshot = self.buffer.read(cx).snapshot();
        let range =
            anchors.region.start.to_offset(&snapshot)..anchors.region.end.to_offset(&snapshot);
        if range.is_empty() {
            return;
        }

        self.buffer.update(cx, |buffer, cx| {
            buffer.edit([(range, "")], None, cx);
        });
    }

    /// Rebuilds the whole projection from `cells`.
    ///
    /// Used when the cell list changes in a way that is not a single insertion or
    /// removal, such as reordering. Anchors are invalidated, so every cell editor has
    /// to be re-excerpted afterwards.
    pub fn rebuild(&mut self, cells: &[Cell], cx: &mut App) {
        let document = ShadowDocument::from_cells(cells, &self.comment_prefix);

        self.buffer.update(cx, |buffer, cx| {
            let end = buffer.len();
            buffer.edit([(0..end, document.text().to_string())], None, cx);
        });

        let snapshot = self.buffer.read(cx).snapshot();
        self.cells.clear();
        self.order.clear();

        for cell in document.cells() {
            self.order.push(cell.id.clone());
            self.cells.insert(
                cell.id.clone(),
                CellAnchors {
                    source: snapshot.anchor_before(cell.source_range.start)
                        ..snapshot.anchor_after(cell.source_range.end),
                    region: snapshot.anchor_before(cell.region_range.start)
                        ..snapshot.anchor_after(cell.region_range.end),
                },
            );
        }
    }

    /// How a cell's editor should be built.
    ///
    /// Code cells are excerpted out of the shared buffer. Markdown and raw cells are
    /// not: they exist in the projection only in commented form, so they keep their
    /// own buffers and their own language.
    pub(super) fn backing_for(
        &self,
        cell_id: &CellId,
        project: &Entity<Project>,
        languages: &Arc<LanguageRegistry>,
        cx: &App,
    ) -> CellBacking {
        match self.source_range(cell_id, cx) {
            Some(range) => CellBacking::Shared {
                buffer: self.buffer.clone(),
                range,
                project: project.clone(),
            },
            None => CellBacking::Local {
                languages: languages.clone(),
            },
        }
    }

    /// Applies the notebook's language to the shared buffer. Every code cell picks it
    /// up, since they are all excerpts over this one buffer.
    pub fn set_language(&self, language: Option<Arc<Language>>, cx: &mut App) {
        self.buffer.update(cx, |buffer, cx| {
            buffer.set_language(language, cx);
        });
    }

    /// Replaces the in-memory buffer with `buffer`, which is backed by a real file and
    /// therefore visible to language servers.
    ///
    /// Every cell's anchors are recomputed against the new buffer, so callers must
    /// re-excerpt each cell editor afterwards with the ranges from `source_range`.
    pub(super) fn adopt_buffer(&mut self, buffer: Entity<Buffer>, cells: &[Cell], cx: &mut App) {
        let document = ShadowDocument::from_cells(cells, &self.comment_prefix);

        buffer.update(cx, |buffer, cx| {
            let end = buffer.len();
            buffer.edit([(0..end, document.text().to_string())], None, cx);
        });

        self.buffer = buffer;
        self.cells.clear();
        self.order.clear();

        let snapshot = self.buffer.read(cx).snapshot();
        for cell in document.cells() {
            self.order.push(cell.id.clone());
            self.cells.insert(
                cell.id.clone(),
                CellAnchors {
                    source: snapshot.anchor_before(cell.source_range.start)
                        ..snapshot.anchor_after(cell.source_range.end),
                    region: snapshot.anchor_before(cell.region_range.start)
                        ..snapshot.anchor_after(cell.region_range.end),
                },
            );
        }
    }

    /// Whether the shared buffer is backed by a file, and therefore whether language
    /// servers can see the notebook's code at all.
    pub(super) fn is_file_backed(&self, cx: &App) -> bool {
        self.buffer.read(cx).file().is_some()
    }

    /// Clears the shared buffer's dirty state after the notebook has been written.
    pub(super) fn mark_saved(&self, cx: &mut App) {
        self.buffer.update(cx, |buffer, cx| {
            let version = buffer.version();
            buffer.did_save(version, None, cx);
        });
    }

    /// The cells as the buffer currently holds them, for writing back to the notebook.
    ///
    /// Cells are matched positionally against `parse`, so this is only meaningful when
    /// the buffer's cell order matches the notebook's.
    /// The cells as the document currently parses, for reconciling the cell list after
    /// the source view has been edited.
    pub(super) fn parse_cells(&self, cx: &App) -> Vec<super::ParsedCell> {
        let text = self.buffer.read(cx).text();
        ShadowDocument::parse(&text, &self.comment_prefix)
    }

    pub fn to_cells(&self, cx: &App) -> Vec<(CellType, String)> {
        let text = self.buffer.read(cx).text();
        ShadowDocument::parse(&text, &self.comment_prefix)
            .into_iter()
            .map(|cell| (cell.cell_type, cell.source))
            .collect()
    }
}

#[cfg(test)]
mod tests;
