//! The notebook projected onto a single source document.
//!
//! A notebook's cells are separate buffers today, which is why cell editors have no
//! language intelligence: a language server given one cell at a time cannot resolve a
//! name defined in an earlier cell, and a detached `Buffer::local` is not attached to
//! a project at all.
//!
//! This module builds the other representation: the whole notebook as one piece of
//! text in the notebook's own language, using the `# %%` cell markers that
//! `repl_editor::jupytext_cells` already understands. It is the same shape jupytext
//! writes as a paired `.py` file, and the same shape a language server wants, so the
//! two goals are served by one artifact.
//!
//! Cells map onto ranges within that text, which is what lets a cell editor become an
//! excerpt over one shared, project-registered buffer instead of an island.
//!
//! Cell ids are deliberately not written into the document. Standard jupytext files
//! do not carry them, and emitting them would make the projection incompatible with
//! every other tool that reads this format. Cells are therefore matched positionally
//! when parsing edits back, exactly as jupytext does; the `.ipynb` remains the
//! authority for ids, metadata and outputs.

use std::ops::Range;

use nbformat::v4::{Cell, CellId, CellType};

const MARKER: &str = "%%";

/// A cell's placement within a [`ShadowDocument`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowCell {
    pub id: CellId,
    pub cell_type: CellType,
    /// Byte range of the cell's own source within the document text, excluding the
    /// marker line.
    ///
    /// For a code cell this is the source verbatim, so an editor showing this range
    /// shows exactly what the cell contains. For markdown and raw cells the range
    /// covers the commented form, since their text is not valid in the notebook's
    /// language; those cells keep their own buffers.
    pub source_range: Range<usize>,
    /// Byte range of everything belonging to this cell: the marker line, the source,
    /// and the blank line separating it from the next cell.
    ///
    /// Removing this range removes the cell from the document and leaves the
    /// remaining cells well formed.
    pub region_range: Range<usize>,
}

/// A notebook rendered as one percent-format source document.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowDocument {
    text: String,
    cells: Vec<ShadowCell>,
    comment_prefix: String,
}

/// A cell recovered from percent-format text.
///
/// Carries no id: the document does not store one, so callers match these against the
/// notebook's existing cells by position.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCell {
    pub cell_type: CellType,
    pub source: String,
}

impl ShadowDocument {
    /// Projects `cells` onto a single document, commenting non-code cells with
    /// `comment_prefix` (`#` for Python) so the result stays valid in the notebook's
    /// language.
    pub fn from_cells(cells: &[Cell], comment_prefix: &str) -> Self {
        let mut text = String::new();
        let mut shadow_cells = Vec::with_capacity(cells.len());

        for cell in cells {
            let region_start = text.len();
            let (cell_type, id, source) = match cell {
                Cell::Code { id, source, .. } => (CellType::Code, id.clone(), source.concat()),
                Cell::Markdown { id, source, .. } => {
                    (CellType::Markdown, id.clone(), source.concat())
                }
                Cell::Raw { id, source, .. } => (CellType::Raw, id.clone(), source.concat()),
            };

            text.push_str(&marker_line(&cell_type, comment_prefix));
            text.push('\n');

            let start = text.len();
            match cell_type {
                CellType::Code => text.push_str(&source),
                CellType::Markdown | CellType::Raw => {
                    text.push_str(&comment_out(&source, comment_prefix))
                }
            }
            let end = text.len();

            // Separate cells with a blank line so the markers stay readable and a
            // cell without a trailing newline does not run into the next marker.
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');

            shadow_cells.push(ShadowCell {
                id,
                cell_type,
                source_range: start..end,
                region_range: region_start..text.len(),
            });
        }

        // The trailing blank line after the final cell is separator, not content.
        if text.ends_with("\n\n") {
            text.pop();
            if let Some(last) = shadow_cells.last_mut() {
                last.region_range.end = text.len();
            }
        }

        Self {
            text,
            cells: shadow_cells,
            comment_prefix: comment_prefix.to_string(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cells(&self) -> &[ShadowCell] {
        &self.cells
    }

    /// The cells a language server can usefully see, with the ranges an excerpt-backed
    /// editor would cover.
    ///
    /// Markdown and raw cells are excluded: their text lives in the document only in
    /// commented form.
    pub fn code_cell_ranges(&self) -> impl Iterator<Item = (&CellId, Range<usize>)> {
        self.cells
            .iter()
            .filter(|cell| cell.cell_type == CellType::Code)
            .map(|cell| (&cell.id, cell.source_range.clone()))
    }

    /// The source of `cell` as it appears in the document.
    pub fn source_for(&self, cell: &ShadowCell) -> &str {
        self.text.get(cell.source_range.clone()).unwrap_or_default()
    }

    /// Recovers cells from percent-format text.
    ///
    /// Text before the first marker is treated as a leading code cell, matching how
    /// `repl_editor::jupytext_cells` treats a file that starts with code.
    pub fn parse(text: &str, comment_prefix: &str) -> Vec<ParsedCell> {
        let mut cells = Vec::new();
        let mut current_type = CellType::Code;
        let mut current_lines: Vec<&str> = Vec::new();
        // Whether a marker has opened a cell. A cell with no text still exists once its
        // marker has been seen; dropping it here silently deletes empty cells from the
        // notebook every time the source view round-trips.
        let mut cell_is_open = false;

        let flush = |cell_type: &CellType,
                     lines: &mut Vec<&str>,
                     cells: &mut Vec<ParsedCell>,
                     keep_when_empty: bool| {
            // A cell is separated from the next marker by a blank line that belongs to
            // the projection, not to the cell.
            while lines.last().is_some_and(|line| line.trim().is_empty()) {
                lines.pop();
            }
            if lines.is_empty() && !keep_when_empty {
                lines.clear();
                return;
            }
            let joined = lines.join("\n");
            let source = match cell_type {
                CellType::Code => joined,
                CellType::Markdown | CellType::Raw => uncomment(&joined, comment_prefix),
            };
            cells.push(ParsedCell {
                cell_type: cell_type.clone(),
                source,
            });
            lines.clear();
        };

        for line in text.lines() {
            if let Some(marker_type) = parse_marker(line, comment_prefix) {
                flush(&current_type, &mut current_lines, &mut cells, cell_is_open);
                current_type = marker_type;
                cell_is_open = true;
                continue;
            }
            current_lines.push(line);
        }
        flush(&current_type, &mut current_lines, &mut cells, cell_is_open);

        cells
    }
}

fn marker_line(cell_type: &CellType, comment_prefix: &str) -> String {
    match cell_type {
        CellType::Code => format!("{comment_prefix} {MARKER}"),
        CellType::Markdown => format!("{comment_prefix} {MARKER} [markdown]"),
        CellType::Raw => format!("{comment_prefix} {MARKER} [raw]"),
    }
}

/// Recognizes a cell marker line, returning the cell type it introduces.
///
/// Accepts the marker with or without a space after the comment prefix, since both
/// forms appear in files written by other tools.
fn parse_marker(line: &str, comment_prefix: &str) -> Option<CellType> {
    let rest = line.trim_start().strip_prefix(comment_prefix)?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(MARKER)?;
    let rest = rest.trim();

    if rest.is_empty() {
        return Some(CellType::Code);
    }

    let tag = match rest
        .strip_prefix('[')
        .and_then(|rest| rest.split(']').next())
    {
        Some(tag) => tag.trim().to_ascii_lowercase(),
        // A marker carrying only cell metadata, such as `# %% tags=["skip"]`, still
        // starts a code cell. Returning here rather than falling through the match
        // keeps such a line from being swallowed into the preceding cell.
        None => return Some(CellType::Code),
    };

    match tag.as_str() {
        "markdown" | "md" => Some(CellType::Markdown),
        "raw" => Some(CellType::Raw),
        _ => Some(CellType::Code),
    }
}

fn comment_out(source: &str, comment_prefix: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let (content, terminator) = match line.strip_suffix('\n') {
            Some(content) => (content, "\n"),
            None => (line, ""),
        };

        if content.is_empty() {
            out.push_str(comment_prefix);
        } else {
            out.push_str(comment_prefix);
            out.push(' ');
            out.push_str(content);
        }
        out.push_str(terminator);
    }
    out
}

fn uncomment(source: &str, comment_prefix: &str) -> String {
    source
        .lines()
        .map(|line| {
            let Some(rest) = line.strip_prefix(comment_prefix) else {
                return line;
            };
            // Only the single separating space the projection added is removed, so
            // indentation inside the markdown survives.
            rest.strip_prefix(' ').unwrap_or(rest)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How a cell parsed out of the document lines up with a cell the notebook already has.
///
/// Editing the source view can add, remove, retype or reorder cells, and the document
/// carries no ids, so cells are matched by position. That is what jupytext does, and it
/// is the only thing available when the text is the only input.
#[derive(Debug, Clone, PartialEq)]
pub enum CellReconciliation {
    /// Same position and type: the existing cell is kept with its id, metadata and
    /// outputs, and only its source changes.
    Kept { index: usize, source: String },
    /// No counterpart, or the type changed, so a new cell is needed. A type change
    /// counts as a new cell because a markdown cell has no outputs to carry over and a
    /// code cell's outputs would be meaningless on prose.
    Added { cell_type: CellType, source: String },
}

/// Matches cells parsed from the document against the notebook's existing cells.
///
/// `existing` is the current cell types, in order. The result is one entry per cell in
/// the new document, in order.
pub fn reconcile_cells(existing: &[CellType], parsed: &[ParsedCell]) -> Vec<CellReconciliation> {
    parsed
        .iter()
        .enumerate()
        .map(|(index, cell)| match existing.get(index) {
            Some(existing_type) if *existing_type == cell.cell_type => CellReconciliation::Kept {
                index,
                source: cell.source.clone(),
            },
            _ => CellReconciliation::Added {
                cell_type: cell.cell_type.clone(),
                source: cell.source.clone(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests;

/// Spike: confirms the projection can back cell editors as excerpts over one shared,
/// project-registered buffer.
///
/// This is the mechanism the notebook editor needs in order to get language
/// intelligence. Today each cell builds a detached `Buffer::local` with no project
/// attached, which is why there are no completions or diagnostics in a cell. These
/// tests check the two properties that make the excerpt approach viable: an editor
/// over a single excerpt shows exactly one cell, and edits made in that editor land in
/// the shared buffer the language server sees.
#[cfg(test)]
mod excerpt_spike;
