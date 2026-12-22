use crate::{
    FontId, GlyphId, Pixels, PlatformTextSystem, Point, SharedString, Size, TextAlign, point, px,
};
use gpui_util::collections::FxHashMap;
use itertools::Itertools;
use smallvec::SmallVec;
use std::{
    borrow::Borrow,
    cell::RefCell,
    cmp,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use unicode_segmentation::UnicodeSegmentation;

use super::LineWrapper;

/// A laid out and styled line of text
#[derive(Default, Debug)]
pub struct LineLayout {
    /// The font size for this line
    pub font_size: Pixels,
    /// The width of the line
    pub width: Pixels,
    /// The ascent of the line
    pub ascent: Pixels,
    /// The descent of the line
    pub descent: Pixels,
    /// The shaped runs that make up this line
    pub runs: Vec<ShapedRun>,
    /// The length of the line in utf-8 bytes
    pub len: usize,
}

/// A run of text that has been shaped .
#[derive(Debug, Clone)]
pub struct ShapedRun {
    /// The font id for this run
    pub font_id: FontId,
    /// The glyphs that make up this run
    pub glyphs: ShapedGlyphs,
}

/// Glyphs in paint order, with the order of their source byte indices recorded.
#[derive(Clone, Debug, Default)]
pub struct ShapedGlyphs {
    glyphs: Vec<ShapedGlyph>,
    order: GlyphIndexOrder,
}

/// Order of source byte indices when visiting glyphs in paint order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GlyphIndexOrder {
    /// The sequence is empty or all indices are equal.
    #[default]
    Constant,
    /// Indices never decrease, and at least one pair increases.
    Ascending,
    /// Indices never increase, and at least one pair decreases.
    Descending,
    /// Indices both increase and decrease.
    Unordered,
}

impl GlyphIndexOrder {
    fn between(first: usize, second: usize) -> Self {
        match first.cmp(&second) {
            cmp::Ordering::Less => Self::Ascending,
            cmp::Ordering::Equal => Self::Constant,
            cmp::Ordering::Greater => Self::Descending,
        }
    }

    fn combine(self, other: Self) -> Self {
        use GlyphIndexOrder::{Ascending, Constant, Descending, Unordered};
        match (self, other) {
            (Constant, order) | (order, Constant) => order,
            (Ascending, Ascending) => Ascending,
            (Descending, Descending) => Descending,
            (Ascending, Descending | Unordered)
            | (Descending, Ascending | Unordered)
            | (Unordered, Ascending | Descending | Unordered) => Unordered,
        }
    }
}

impl ShapedGlyphs {
    /// Reuse a glyph buffer, scanning its indices in paint order to classify their order.
    pub fn from_vec(glyphs: Vec<ShapedGlyph>) -> Self {
        let mut order = GlyphIndexOrder::Constant;
        for pair in glyphs.windows(2) {
            order = order.combine(GlyphIndexOrder::between(pair[0].index, pair[1].index));
            if order == GlyphIndexOrder::Unordered {
                break;
            }
        }
        Self { glyphs, order }
    }

    /// Create an empty sequence with room for at least `capacity` glyphs.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            glyphs: Vec::with_capacity(capacity),
            order: GlyphIndexOrder::Constant,
        }
    }

    /// Recover the glyph buffer for edits that may change its order.
    pub fn into_vec(self) -> Vec<ShapedGlyph> {
        self.glyphs
    }

    pub(crate) fn positions_mut(&mut self) -> impl Iterator<Item = &mut Point<Pixels>> {
        self.glyphs.iter_mut().map(|glyph| &mut glyph.position)
    }

    /// Append a glyph in paint order.
    pub fn push(&mut self, glyph: ShapedGlyph) {
        if let Some(last) = self.last() {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, glyph.index));
        }
        self.glyphs.push(glyph);
    }

    /// Move another sequence of glyphs onto the end of this one.
    pub fn append(&mut self, other: &mut Self) {
        if let (Some(last), Some(first)) = (self.last(), other.first()) {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, first.index));
        }
        self.order = self.order.combine(std::mem::take(&mut other.order));
        self.glyphs.append(&mut other.glyphs);
    }

    /// Move a segment's glyphs into the coordinate space of its containing line.
    pub fn translate(&mut self, text_offset: usize, x_offset: Pixels) {
        for glyph in &mut self.glyphs {
            glyph.index += text_offset;
            glyph.position.x += x_offset;
        }
    }

    fn split_at_index(&self, byte_index: usize, x_offset: Pixels) -> (Self, Self) {
        let rebase = |glyph: &ShapedGlyph| ShapedGlyph {
            index: glyph.index - byte_index,
            position: point(glyph.position.x - x_offset, glyph.position.y),
            ..*glyph
        };
        let (left, right) = match self.order {
            GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending => {
                self.split_at(self.partition_point(|glyph| glyph.index < byte_index))
            }
            GlyphIndexOrder::Descending => {
                let (right, left) =
                    self.split_at(self.partition_point(|glyph| glyph.index >= byte_index));
                (left, right)
            }
            GlyphIndexOrder::Unordered => {
                let mut left = Self::default();
                let mut right = Self::default();
                for glyph in self.iter() {
                    if glyph.index < byte_index {
                        left.push(glyph.clone());
                    } else {
                        right.push(rebase(glyph));
                    }
                }
                return (left, right);
            }
        };
        let order = |slice: &[ShapedGlyph]| {
            if slice.first().map(|g| g.index) == slice.last().map(|g| g.index) {
                GlyphIndexOrder::Constant
            } else {
                self.order
            }
        };
        (
            Self {
                glyphs: left.to_vec(),
                order: order(left),
            },
            Self {
                glyphs: right.iter().map(rebase).collect(),
                order: order(right),
            },
        )
    }
}

impl std::ops::Deref for ShapedGlyphs {
    type Target = [ShapedGlyph];

    fn deref(&self) -> &Self::Target {
        &self.glyphs
    }
}

impl FromIterator<ShapedGlyph> for ShapedGlyphs {
    fn from_iter<T: IntoIterator<Item = ShapedGlyph>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let mut result = Self::with_capacity(iter.size_hint().0);
        for glyph in iter {
            result.push(glyph);
        }
        result
    }
}

impl<'a> IntoIterator for &'a ShapedGlyphs {
    type Item = &'a ShapedGlyph;
    type IntoIter = std::slice::Iter<'a, ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for ShapedGlyphs {
    type Item = ShapedGlyph;
    type IntoIter = std::vec::IntoIter<ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.glyphs.into_iter()
    }
}

/// A single glyph, ready to paint.
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    /// The ID for this glyph, as determined by the text system.
    pub id: GlyphId,

    /// The position of this glyph in its containing line.
    pub position: Point<Pixels>,

    /// The index of this glyph in the original text.
    pub index: usize,

    /// Whether this glyph is an emoji
    pub is_emoji: bool,
}

impl LineLayout {
    fn glyph_for_index(&self, index: usize) -> Option<WrapBoundary> {
        let mut best = None;
        let mut best_index = usize::MAX;
        for (run_ix, run) in self.runs.iter().enumerate() {
            let glyphs = &run.glyphs;
            let glyph_ix = match glyphs.order {
                GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending => {
                    glyphs.partition_point(|g| g.index < index)
                }
                GlyphIndexOrder::Descending => {
                    let Some(last) = glyphs.partition_point(|g| g.index >= index).checked_sub(1)
                    else {
                        continue;
                    };
                    glyphs.partition_point(|g| g.index > glyphs[last].index)
                }
                GlyphIndexOrder::Unordered => {
                    let Some((ix, _)) = glyphs
                        .iter()
                        .enumerate()
                        .filter(|(_, g)| g.index >= index)
                        .min_by_key(|(_, g)| g.index)
                    else {
                        continue;
                    };
                    ix
                }
            };
            let Some(glyph) = glyphs.get(glyph_ix) else {
                continue;
            };
            if glyph.index < best_index {
                best = Some(WrapBoundary { run_ix, glyph_ix });
                if glyph.index == index {
                    break;
                }
                best_index = glyph.index;
            }
        }
        best
    }

    fn glyph(&self, at: WrapBoundary) -> &ShapedGlyph {
        &self.runs[at.run_ix].glyphs[at.glyph_ix]
    }

    pub(crate) fn is_byte_ordered(&self) -> bool {
        let mut last = 0;
        for run in &self.runs {
            let Some(first) = run.glyphs.first() else {
                continue;
            };
            if first.index < last
                || matches!(
                    run.glyphs.order,
                    GlyphIndexOrder::Descending | GlyphIndexOrder::Unordered
                )
            {
                return false;
            }
            last = run.glyphs.last().unwrap().index;
        }
        true
    }

    /// The distance from the top of a line of the given height to the baseline its glyphs
    /// are painted on.
    pub(crate) fn baseline_offset(&self, line_height: Pixels) -> Pixels {
        let padding_top = (line_height - self.ascent - self.descent) / 2.;
        padding_top + self.ascent
    }

    /// The index for the character at the given x coordinate
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        (x < self.width).then(|| PlacedRow::unwrapped(self, Point::default()).index_for_x(x))
    }

    /// closest_index_for_x returns the character boundary closest to the given x coordinate
    /// (e.g. to handle aligning up/down arrow keys)
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        PlacedRow::unwrapped(self, Point::default()).closest_index_for_x(x)
    }

    /// The x position of the character at the given index
    pub fn x_for_index(&self, index: usize) -> Pixels {
        self.glyph_for_index(index)
            .map_or(self.width, |at| self.glyph(at).position.x)
    }

    /// The corresponding Font at the given index
    pub fn font_id_for_index(&self, index: usize) -> Option<FontId> {
        self.glyph_for_index(index)
            .map(|at| self.runs[at.run_ix].font_id)
    }

    /// Split this layout at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)`.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        let ordered = self.is_byte_ordered();
        let x_offset = if ordered {
            self.x_for_index(byte_index)
        } else {
            Pixels::ZERO
        };

        // Partition glyph runs. A single run may contribute glyphs to both halves.
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let (left_glyphs, right_glyphs) = run.glyphs.split_at_index(byte_index, x_offset);

            if !left_glyphs.is_empty() {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: left_glyphs,
                });
            }

            if !right_glyphs.is_empty() {
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: right_glyphs,
                });
            }
        }

        let mut left = LineLayout {
            font_size: self.font_size,
            width: x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: left_runs,
            len: byte_index,
        };

        let mut right = LineLayout {
            font_size: self.font_size,
            width: self.width - x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: right_runs,
            len: self.len - byte_index,
        };

        if !ordered {
            let mut prefix = left
                .runs
                .iter_mut()
                .flat_map(|run| run.glyphs.positions_mut());
            let mut suffix = right
                .runs
                .iter_mut()
                .flat_map(|run| run.glyphs.positions_mut());
            let mut glyphs = self.runs.iter().flat_map(|run| &run.glyphs).peekable();
            let mut start = Pixels::ZERO;
            right.width = Pixels::ZERO;
            while let Some(glyph) = glyphs.next() {
                let in_prefix = glyph.index < byte_index;
                let (position, width) = if in_prefix {
                    (prefix.next().unwrap(), &mut left.width)
                } else {
                    (suffix.next().unwrap(), &mut right.width)
                };
                position.x = *width + (glyph.position.x - start);
                if glyphs
                    .peek()
                    .is_some_and(|g| (g.index < byte_index) == in_prefix)
                {
                    continue;
                }
                let end = glyphs.peek().map_or(self.width, |g| g.position.x);
                *width += end - start;
                start = end;
            }
        }
        (left, right)
    }

    #[cfg(test)]
    fn compute_wrap_boundaries(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        scratch: &mut WrapScratch,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let plan = self.wrap_plan(text, scratch);
        self.wrap(&plan, wrap_width, max_lines)
    }

    fn wrap_plan(&self, text: &str, scratch: &mut WrapScratch) -> Box<[Break]> {
        let WrapScratch {
            cluster_starts,
            break_indices,
        } = scratch;
        cluster_starts.clear();
        cluster_starts.resize(text.len(), text.len());
        for glyph in self.runs.iter().flat_map(|run| &run.glyphs) {
            cluster_starts[glyph.index] = glyph.index;
        }
        if !text.is_ascii() {
            let mut start = 0;
            for (index, grapheme) in text.grapheme_indices(true) {
                if cluster_starts[index] == index {
                    start = index;
                }
                for (offset, _) in grapheme.char_indices().skip(1) {
                    cluster_starts[index + offset] = start;
                }
            }
        }
        break_indices.clear();
        break_indices.extend(
            LineWrapper::break_indices(text).filter(|&i| cluster_starts.get(i) == Some(&i)),
        );
        let mut current_segment: Option<Range<usize>> = None;
        let mut previous = None;
        let mut plan = Vec::with_capacity(self.runs.iter().map(|run| run.glyphs.len()).sum());
        for glyph in self.runs.iter().flat_map(|run| &run.glyphs) {
            let index = cluster_starts[glyph.index];
            if previous.replace(index) == Some(index) {
                plan.push(Break::Continuation);
                continue;
            }
            let byte = text.as_bytes()[index];
            let mut choice = Break::Emergency;
            if byte != b' '
                && current_segment
                    .as_ref()
                    .is_none_or(|segment| !segment.contains(&index))
            {
                // Detect transitions between line-break segments rather than matching glyph
                // indices directly, to accommodate RTL text. Workaround for the lack of complete
                // UAX #9 support.
                let segment = break_indices.partition_point(|break_index| *break_index <= index);
                if current_segment.is_some() {
                    choice = Break::Preferred;
                }
                let start = segment
                    .checked_sub(1)
                    .and_then(|previous| break_indices.get(previous))
                    .copied()
                    .unwrap_or(0);
                let end = break_indices.get(segment).copied().unwrap_or(text.len());
                current_segment = Some(start..end);
            }
            plan.push(choice);
        }
        plan.into_boxed_slice()
    }

    fn wrap(
        &self,
        plan: &[Break],
        wrap_width: Pixels,
        max_lines: Option<usize>,
    ) -> SmallVec<[WrapBoundary; 1]> {
        use super::line_wrapper::WrapState;

        let mut boundaries = SmallVec::new();
        let mut wrapping = WrapState::new(WrapBoundary {
            run_ix: 0,
            glyph_ix: 0,
        });
        let mut glyphs = self
            .runs
            .iter()
            .enumerate()
            .flat_map(|(run_ix, run)| {
                run.glyphs.iter().enumerate().map(move |(glyph_ix, glyph)| {
                    (WrapBoundary { run_ix, glyph_ix }, glyph.position.x)
                })
            })
            .zip(plan)
            .filter_map(|((at, x), &choice)| {
                (choice != Break::Continuation).then_some((at, choice, x))
            })
            .peekable();
        while let Some((boundary, choice, x)) = glyphs.next() {
            if choice == Break::Preferred {
                wrapping.prefer((boundary, x));
            }
            let next_x = glyphs.peek().map_or(self.width, |(_, _, x)| *x);
            while let Some((boundary, _)) = wrapping.next_break((boundary, x), next_x, wrap_width) {
                // When used line_clamp, we should limit the number of lines.
                if let Some(max_lines) = max_lines
                    && boundaries.len() >= max_lines.saturating_sub(1)
                {
                    return boundaries;
                }

                boundaries.push(boundary);
            }
        }

        boundaries
    }
}

/// A line of text that has been wrapped to fit a given width
#[derive(Default, Debug)]
pub struct WrappedLineLayout {
    /// The line layout, pre-wrapping.
    pub unwrapped_layout: Arc<LineLayout>,

    /// The boundaries at which the line was wrapped
    pub wrap_boundaries: SmallVec<[WrapBoundary; 1]>,

    /// The width of the line, if it was wrapped
    pub wrap_width: Option<Pixels>,
}

/// A boundary at which a line was wrapped
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WrapBoundary {
    /// The run containing the first glyph of the following row.
    pub run_ix: usize,
    /// The first glyph of the following row within that run.
    pub glyph_ix: usize,
}

/// Selects a caret position at a soft wrap in paint order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WrapAffinity {
    /// Place the caret at the end of the preceding row.
    #[default]
    Upstream,
    /// Place the caret at the start of the following row.
    Downstream,
}

/// A visual row borrowing its glyphs from the original shaped line.
#[derive(Clone, Copy, Debug)]
pub struct VisualRow<'a> {
    layout: &'a LineLayout,
    start: Option<WrapBoundary>,
    end: Option<WrapBoundary>,
}

impl<'a> VisualRow<'a> {
    fn rows(
        layout: &'a LineLayout,
        boundaries: &'a [WrapBoundary],
    ) -> impl ExactSizeIterator<Item = Self> {
        (0..boundaries.len() + 1).map(move |i| Self {
            layout,
            start: i.checked_sub(1).map(|previous| boundaries[previous]),
            end: boundaries.get(i).copied(),
        })
    }

    /// Returns the nonempty run fragments in paint order, with unwrapped glyph positions.
    pub fn runs(self) -> impl DoubleEndedIterator<Item = (FontId, &'a [ShapedGlyph])> {
        let first = self.start.map_or(0, |at| at.run_ix);
        let limit = self.end.map_or(self.layout.runs.len(), |at| at.run_ix + 1);
        (first..limit).filter_map(move |ix| {
            let run = &self.layout.runs[ix];
            let start = self
                .start
                .filter(|at| at.run_ix == ix)
                .map_or(0, |at| at.glyph_ix);
            let end = self
                .end
                .filter(|at| at.run_ix == ix)
                .map_or(run.glyphs.len(), |at| at.glyph_ix);
            (start < end).then(|| (run.font_id, &run.glyphs[start..end]))
        })
    }

    /// Returns the row's horizontal offset in the unwrapped line.
    pub fn start_x(self) -> Pixels {
        self.start
            .map_or(Pixels::ZERO, |at| self.layout.glyph(at).position.x)
    }

    fn end_index(self) -> usize {
        self.end
            .map_or(self.layout.len, |at| self.layout.glyph(at).index)
    }

    /// Returns the row's actual advance, independent of the wrapping constraint.
    pub fn width(self) -> Pixels {
        let end = self
            .end
            .map_or(self.layout.width, |at| self.layout.glyph(at).position.x);
        (end.min(self.layout.width) - self.start_x()).max(Pixels::ZERO)
    }
}

#[derive(Clone, Copy)]
pub(super) struct PlacedRow<'a> {
    pub(super) row: VisualRow<'a>,
    pub(super) origin: Point<Pixels>,
    start_x: Pixels,
}

impl<'a> PlacedRow<'a> {
    fn unwrapped(layout: &'a LineLayout, origin: Point<Pixels>) -> Self {
        Self {
            row: VisualRow {
                layout,
                start: None,
                end: None,
            },
            origin,
            start_x: Pixels::ZERO,
        }
    }

    #[inline]
    pub(super) fn glyph_x(self, glyph: &ShapedGlyph) -> Pixels {
        self.origin.x + (glyph.position.x - self.start_x)
    }

    pub(super) fn end_x(self) -> Pixels {
        self.origin.x + self.row.width()
    }

    #[inline]
    fn index_for_x(self, x: Pixels) -> usize {
        for (_, glyphs) in self.row.runs().rev() {
            for glyph in glyphs.iter().rev() {
                if self.glyph_x(glyph) <= x {
                    return glyph.index;
                }
            }
        }
        self.row
            .start
            .map_or(0, |at| self.row.layout.glyph(at).index)
    }

    #[inline]
    fn closest_index_for_x(self, x: Pixels) -> usize {
        let mut previous = None;
        for (_, glyphs) in self.row.runs() {
            for glyph in glyphs {
                let next_x = self.glyph_x(glyph);
                if let Some((index, previous_x)) = previous {
                    if index == glyph.index {
                        continue;
                    }
                    if next_x >= x {
                        return if next_x - x < x - previous_x {
                            glyph.index
                        } else {
                            index
                        };
                    }
                }
                previous = Some((glyph.index, next_x));
            }
        }
        if let Some((index, previous_x)) = previous
            && self.end_x() - x >= x - previous_x
        {
            return index;
        }
        self.row.end_index()
    }
}

impl WrappedLineLayout {
    /// Iterates visual rows, including one row for an empty line.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = VisualRow<'_>> {
        VisualRow::rows(&self.unwrapped_layout, &self.wrap_boundaries)
    }

    /// Returns the number of visual rows.
    pub fn row_count(&self) -> usize {
        self.rows().len()
    }

    /// Returns the advance of the widest visual row, including overflow.
    pub fn content_width(&self) -> Pixels {
        self.rows()
            .map(VisualRow::width)
            .fold(Pixels::ZERO, Pixels::max)
    }

    /// Returns source offsets where adjacent logical clusters occupy different rows.
    ///
    /// A mixed-direction row may contain several disjoint spans of source text.
    pub(crate) fn source_breaks(&self) -> impl Iterator<Item = usize> + '_ {
        if self.wrap_boundaries.is_empty() || self.unwrapped_layout.is_byte_ordered() {
            return itertools::Either::Left(
                self.wrap_boundaries
                    .iter()
                    .map(|&at| self.unwrapped_layout.glyph(at).index),
            );
        }
        let mut clusters = self
            .rows()
            .enumerate()
            .flat_map(|(i, row)| {
                row.runs()
                    .flat_map(|(_, glyphs)| glyphs)
                    .map(move |g| (g.index, i))
            })
            .collect_vec();
        clusters.sort_unstable();
        clusters.dedup_by_key(|(index, _)| *index);
        itertools::Either::Right(
            clusters
                .into_iter()
                .tuple_windows()
                .filter_map(|((_, prev), (index, row))| (row != prev).then_some(index)),
        )
    }

    /// The length of the underlying text, in utf8 bytes.
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// Returns the constrained layout width. See [`Self::content_width`] for actual advances.
    pub fn width(&self) -> Pixels {
        self.wrap_width
            .unwrap_or(Pixels::MAX)
            .min(self.unwrapped_layout.width)
    }

    /// The size of the whole wrapped text, for the given line_height.
    /// can span multiple lines if there are multiple wrap boundaries.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        Size {
            width: self.width(),
            height: line_height * self.row_count(),
        }
    }

    /// The ascent of a line in this layout
    pub fn ascent(&self) -> Pixels {
        self.unwrapped_layout.ascent
    }

    /// The descent of a line in this layout
    pub fn descent(&self) -> Pixels {
        self.unwrapped_layout.descent
    }

    /// The wrap boundaries in this layout
    pub fn wrap_boundaries(&self) -> &[WrapBoundary] {
        &self.wrap_boundaries
    }

    /// The font size of this layout
    pub fn font_size(&self) -> Pixels {
        self.unwrapped_layout.font_size
    }

    /// The runs in this layout, sans wrapping
    pub fn runs(&self) -> &[ShapedRun] {
        &self.unwrapped_layout.runs
    }

    /// Places the rows for coordinate queries without reshaping or rewrapping the line.
    pub fn placed(
        &self,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> PlacedLine<'_> {
        PlacedLine::new(
            &self.unwrapped_layout,
            &self.wrap_boundaries,
            line_height,
            align,
            available_width,
        )
    }

    /// The index corresponding to a given position in this layout for the given line height.
    ///
    /// See also [`Self::closest_index_for_position`].
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self.placed(line_height, TextAlign::Left, self.width())
            .index_for_position(position)
    }

    /// The closest index to a given position in this layout for the given line height.
    ///
    /// Closest means the character boundary closest to the given position.
    ///
    /// See also [`LineLayout::closest_index_for_x`].
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self.placed(line_height, TextAlign::Left, self.width())
            .closest_index_for_position(position)
    }

    /// Returns the pixel position for a byte index, preferring the preceding row at a wrap.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        self.placed(line_height, TextAlign::Left, self.width())
            .position_for_index(index, WrapAffinity::Upstream)
    }
}

/// A wrapped line in the local coordinates of its alignment container.
#[derive(Clone, Copy, Debug)]
pub struct PlacedLine<'a> {
    pub(super) layout: &'a LineLayout,
    boundaries: &'a [WrapBoundary],
    pub(super) origin: Point<Pixels>,
    pub(super) line_height: Pixels,
    align: TextAlign,
    available_width: Pixels,
}

impl<'a> PlacedLine<'a> {
    pub(super) fn new(
        layout: &'a LineLayout,
        boundaries: &'a [WrapBoundary],
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Self {
        Self {
            layout,
            boundaries,
            origin: Point::default(),
            line_height,
            align,
            available_width,
        }
    }

    pub(crate) fn at(mut self, origin: Point<Pixels>) -> Self {
        self.origin = origin;
        self
    }

    fn row_y(self, ix: usize) -> Pixels {
        self.origin.y + self.line_height * ix
    }

    pub(super) fn last_row_y(self) -> Pixels {
        self.row_y(self.boundaries.len())
    }

    pub(super) fn rows(self) -> impl ExactSizeIterator<Item = PlacedRow<'a>> {
        VisualRow::rows(self.layout, self.boundaries)
            .enumerate()
            .map(move |(ix, row)| {
                let x = match self.align {
                    TextAlign::Left => self.origin.x,
                    TextAlign::Center => self.origin.x + (self.available_width - row.width()) / 2.,
                    TextAlign::Right => self.origin.x + (self.available_width - row.width()),
                };
                PlacedRow {
                    row,
                    origin: point(x, self.row_y(ix)),
                    start_x: row.start_x(),
                }
            })
    }

    /// Returns the byte index under the point, or the row edge outside the text.
    #[inline]
    pub fn index_for_position(self, position: Point<Pixels>) -> Result<usize, usize> {
        self.hit_test(position, PlacedRow::index_for_x)
    }

    /// Returns the closest caret stop, or the row edge outside the text.
    #[inline]
    pub fn closest_index_for_position(self, position: Point<Pixels>) -> Result<usize, usize> {
        self.hit_test(position, PlacedRow::closest_index_for_x)
    }

    #[inline]
    fn hit_test(
        self,
        position: Point<Pixels>,
        lookup: impl FnOnce(PlacedRow<'a>, Pixels) -> usize,
    ) -> Result<usize, usize> {
        if position.y < self.origin.y {
            return Err(0);
        }
        if position.y >= self.row_y(self.boundaries.len() + 1) {
            return Err(self.layout.len);
        }
        let placed = if self.boundaries.is_empty() && self.align == TextAlign::Left {
            PlacedRow::unwrapped(self.layout, self.origin)
        } else {
            let mut ix = ((position.y - self.origin.y) / self.line_height) as usize;
            if position.y < self.row_y(ix) {
                ix -= 1;
            } else if position.y >= self.row_y(ix + 1) {
                ix += 1;
            }
            self.rows().nth(ix).ok_or(self.layout.len)?
        };
        if position.x < placed.origin.x {
            return Err(placed
                .row
                .runs()
                .next()
                .map_or(0, |(_, glyphs)| glyphs[0].index));
        }
        if position.x >= placed.end_x() {
            return Err(placed.row.end_index());
        }
        Ok(lookup(placed, position.x))
    }

    /// Returns the caret position, selecting the requested side of a soft wrap.
    #[inline]
    pub fn position_for_index(self, index: usize, affinity: WrapAffinity) -> Option<Point<Pixels>> {
        if index > self.layout.len {
            return None;
        }
        if self.boundaries.is_empty() && self.align == TextAlign::Left {
            return Some(point(
                self.origin.x + self.layout.x_for_index(index),
                self.origin.y,
            ));
        }
        self.row_position_for_index(index, affinity)
    }

    fn row_position_for_index(self, index: usize, affinity: WrapAffinity) -> Option<Point<Pixels>> {
        let at = self.layout.glyph_for_index(index);
        let ix = at.map_or(self.boundaries.len(), |at| {
            self.boundaries.partition_point(|&boundary| match affinity {
                WrapAffinity::Upstream => boundary < at,
                WrapAffinity::Downstream => boundary <= at,
            })
        });
        let placed = self.rows().nth(ix)?;
        let x = match at {
            Some(at) if Some(at) != placed.row.end => placed.glyph_x(self.layout.glyph(at)),
            Some(_) | None => placed.end_x(),
        };
        Some(point(x, placed.origin.y))
    }
}

/// Moves the layouts in `unused` that are held outside the cache into `cache`, and drops
/// the rest. The two never share a key, so only the smaller map's entries are moved.
fn keep_held_layouts<V>(
    cache: &mut FxHashMap<Arc<CacheKey>, V>,
    unused: &mut FxHashMap<Arc<CacheKey>, V>,
    held: impl Fn(&V) -> bool,
) {
    unused.retain(|_, layout| held(layout));
    if unused.len() > cache.len() {
        std::mem::swap(cache, unused);
    }
    cache.extend(unused.drain());
}

pub(super) struct LineLayoutCache {
    state: RefCell<LineLayoutCacheState>,
    wrap_scratch: RefCell<WrapScratch>,
    platform_text_system: Arc<dyn PlatformTextSystem>,
    /// Advances when [`TextSystem::add_fonts`] successfully changes the font database.
    font_generation: Arc<AtomicUsize>,
    /// Records the generation represented by both frame caches.
    cached_font_generation: AtomicUsize,
}

#[derive(Default)]
struct WrapScratch {
    /// Maps each glyph's byte index to the last boundary shared by shaping and grapheme segmentation.
    cluster_starts: Vec<usize>,
    break_indices: Vec<usize>,
}

#[derive(Default)]
struct LineLayoutCacheState {
    previous_frame: FrameCache,
    current_frame: FrameCache,
}

/// Width-independent break opportunity before each glyph in paint order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Break {
    Continuation,
    Emergency,
    Preferred,
}

struct CachedLine {
    layout: Arc<LineLayout>,
    plan: std::cell::OnceCell<Box<[Break]>>,
}

impl CachedLine {
    fn wrap_boundaries(
        &self,
        text: &str,
        width: Pixels,
        max_lines: Option<usize>,
        scratch: &RefCell<WrapScratch>,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let line = &self.layout;
        if max_lines == Some(1)
            || (line.width <= width
                && line
                    .runs
                    .iter()
                    .flat_map(|run| &run.glyphs)
                    .all(|glyph| glyph.position.x <= width))
        {
            return SmallVec::new();
        }
        let plan = self
            .plan
            .get_or_init(|| line.wrap_plan(text, &mut scratch.borrow_mut()));
        line.wrap(plan, width, max_lines)
    }
}

#[derive(Default)]
struct FrameCache {
    lines: FxHashMap<Arc<CacheKey>, CachedLine>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Arc<WrappedLineLayout>>,
    /// Records uses, not just insertions: a cached view can replay a range that
    /// doesn't include the first request for a layout.
    used_lines: Vec<Arc<CacheKey>>,
    used_wrapped_lines: Vec<Arc<CacheKey>>,
}

#[derive(Clone, Default)]
pub(crate) struct LineLayoutIndex {
    font_generation: usize,
    lines_index: usize,
    wrapped_lines_index: usize,
}

impl LineLayoutCache {
    pub(super) fn new(
        platform_text_system: Arc<dyn PlatformTextSystem>,
        font_generation: Arc<AtomicUsize>,
    ) -> Self {
        let cached_font_generation = font_generation.load(Ordering::Acquire);
        Self {
            state: RefCell::default(),
            wrap_scratch: RefCell::default(),
            platform_text_system,
            font_generation,
            cached_font_generation: AtomicUsize::new(cached_font_generation),
        }
    }

    pub(super) fn layout_index(&self) -> LineLayoutIndex {
        let font_generation = self.clear_if_font_generation_changed();
        let state = self.state.borrow();
        let frame = &state.current_frame;
        LineLayoutIndex {
            font_generation,
            lines_index: frame.used_lines.len(),
            wrapped_lines_index: frame.used_wrapped_lines.len(),
        }
    }

    pub(super) fn reuse_layouts(&self, range: Range<LineLayoutIndex>) {
        let font_generation = self.clear_if_font_generation_changed();
        if range.start.font_generation != font_generation
            || range.end.font_generation != font_generation
        {
            return;
        }
        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;

        for key in &previous_frame.used_lines[range.start.lines_index..range.end.lines_index] {
            if let Some((key, line)) = previous_frame.lines.remove_entry(key) {
                current_frame.lines.insert(key, line);
            }
            current_frame.used_lines.push(key.clone());
        }

        for key in &previous_frame.used_wrapped_lines
            [range.start.wrapped_lines_index..range.end.wrapped_lines_index]
        {
            if let Some((key, line)) = previous_frame.wrapped_lines.remove_entry(key) {
                current_frame.wrapped_lines.insert(key, line);
            }
            current_frame.used_wrapped_lines.push(key.clone());
        }
    }

    pub(super) fn truncate_layouts(&self, index: LineLayoutIndex) {
        let font_generation = self.clear_if_font_generation_changed();
        if index.font_generation != font_generation {
            return;
        }
        let mut state = self.state.borrow_mut();
        let current_frame = &mut state.current_frame;
        current_frame.used_lines.truncate(index.lines_index);
        current_frame
            .used_wrapped_lines
            .truncate(index.wrapped_lines_index);
    }

    pub(super) fn finish_frame(&self) {
        let _font_generation = self.clear_if_font_generation_changed();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *self.state.borrow_mut();
        std::mem::swap(previous_frame, current_frame);
        // Text that kept its measurement isn't shaped again, so the layouts it holds must
        // stay cached. Wrapped lines go first, since they hold their unwrapped lines.
        keep_held_layouts(
            &mut previous_frame.wrapped_lines,
            &mut current_frame.wrapped_lines,
            |layout| Arc::strong_count(layout) > 1,
        );
        keep_held_layouts(
            &mut previous_frame.lines,
            &mut current_frame.lines,
            |line| Arc::strong_count(&line.layout) > 1,
        );
        current_frame.used_lines.clear();
        current_frame.used_wrapped_lines.clear();
    }

    #[cfg(test)]
    pub(super) fn last_frame_wrapped_line_count(&self) -> usize {
        self.state.borrow().previous_frame.used_wrapped_lines.len()
    }

    pub(super) fn layout_wrapped_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        wrap_width: Option<Pixels>,
        max_lines: Option<usize>,
    ) -> Arc<WrappedLineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width,
            max_lines,
            force_width: None,
        } as &dyn AsCacheKeyRef;

        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;
        if let Some((key, layout)) = current_frame.wrapped_lines.get_key_value(key) {
            current_frame.used_wrapped_lines.push(key.clone());
            return layout.clone();
        }
        if let Some((key, layout)) = previous_frame.wrapped_lines.remove_entry(key) {
            current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            current_frame.used_wrapped_lines.push(key);
            layout
        } else {
            let text = SharedString::from(text);
            let layout = self.with_line::<&SharedString, _>(
                &mut state,
                &text,
                font_size,
                runs,
                None,
                |line| {
                    let wrap_boundaries = wrap_width.map_or_else(SmallVec::new, |width| {
                        line.wrap_boundaries(&text, width, max_lines, &self.wrap_scratch)
                    });
                    Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout.clone(),
                        wrap_boundaries,
                        wrap_width,
                    })
                },
            );
            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width,
                max_lines,
                force_width: None,
            });

            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);

            layout
        }
    }

    pub(super) fn layout_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        self.with_line(
            &mut self.state.borrow_mut(),
            text,
            font_size,
            runs,
            force_width,
            |line| line.layout.clone(),
        )
    }

    fn with_line<Text, R>(
        &self,
        state: &mut LineLayoutCacheState,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
        f: impl FnOnce(&CachedLine) -> R,
    ) -> R
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width: None,
            max_lines: None,
            force_width,
        } as &dyn AsCacheKeyRef;

        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = state;
        if let Some((key, layout)) = current_frame.lines.get_key_value(key) {
            current_frame.used_lines.push(key.clone());
            return f(layout);
        }
        let (key, line) = previous_frame.lines.remove_entry(key).unwrap_or_else(|| {
            let text = SharedString::from(text);
            let mut layout = self
                .platform_text_system
                .layout_line(&text, font_size, runs);

            if let Some(force_width) = force_width {
                apply_force_width_to_layout(&mut layout, force_width);
            }

            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width: None,
                max_lines: None,
                force_width,
            });
            (
                key,
                CachedLine {
                    layout: Arc::new(layout),
                    plan: Default::default(),
                },
            )
        });
        let result = f(&line);
        current_frame.lines.insert(key.clone(), line);
        current_frame.used_lines.push(key);
        result
    }

    fn clear_if_font_generation_changed(&self) -> usize {
        let font_generation = self.font_generation.load(Ordering::Acquire);
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let mut state = self.state.borrow_mut();
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        *state = LineLayoutCacheState::default();
        self.cached_font_generation
            .store(font_generation, Ordering::Release);
        font_generation
    }
}

// Combining marks (e.g. Thai vowel signs, Arabic diacritics) are shaped by
// HarfBuzz at the same x position as their base character. The force-width
// loop must not advance the cell counter for these zero-advance glyphs,
// otherwise they get displaced into the next cell. We detect them by checking
// whether shaped x has advanced by at least half a cell beyond the last base.
fn apply_force_width_to_layout(layout: &mut LineLayout, force_width: Pixels) {
    let mut glyph_pos: usize = 0;
    // NEG_INFINITY ensures the first glyph is always classified as a base.
    let mut last_base_shaped_x = px(f32::NEG_INFINITY);
    let mut last_base_actual_x = px(0.);

    for run in layout.runs.iter_mut() {
        for position in run.glyphs.positions_mut() {
            let shaped_x = position.x;

            if shaped_x > last_base_shaped_x + force_width * 0.5 {
                let forced_x = glyph_pos * force_width;
                if (shaped_x - forced_x).abs() > px(1.) {
                    position.x = forced_x;
                }
                last_base_shaped_x = shaped_x;
                last_base_actual_x = position.x;
                glyph_pos += 1;
            } else {
                position.x = last_base_actual_x + (shaped_x - last_base_shaped_x);
            }
        }
    }
}

/// A run of text with a single font.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[expect(missing_docs)]
pub struct FontRun {
    pub len: usize,
    pub font_id: FontId,
}

trait AsCacheKeyRef {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_>;
}

#[derive(Clone, Debug, Eq)]
struct CacheKey {
    text: SharedString,
    font_size: Pixels,
    runs: SmallVec<[FontRun; 1]>,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct CacheKeyRef<'a> {
    text: &'a str,
    font_size: Pixels,
    runs: &'a [FontRun],
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl Eq for dyn AsCacheKeyRef + '_ {}

impl Hash for dyn AsCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state)
    }
}

impl AsCacheKeyRef for CacheKey {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        let Self {
            text,
            font_size,
            runs,
            wrap_width,
            max_lines,
            force_width,
        } = self;
        CacheKeyRef {
            text,
            font_size: *font_size,
            runs: runs.as_slice(),
            wrap_width: *wrap_width,
            max_lines: *max_lines,
            force_width: *force_width,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_cache_key_ref().eq(&other.as_cache_key_ref())
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state);
    }
}

impl<'a> Borrow<dyn AsCacheKeyRef + 'a> for Arc<CacheKey> {
    fn borrow(&self) -> &(dyn AsCacheKeyRef + 'a) {
        self.as_ref() as &dyn AsCacheKeyRef
    }
}

impl AsCacheKeyRef for CacheKeyRef<'_> {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GlyphId, NoopTextSystem, TextRun, TextSystem, WindowTextSystem, font};
    use proptest::prelude::*;

    #[test]
    fn shape_line_shares_its_text_with_the_layout_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        // Long enough to be stored on the heap rather than inline.
        let text = SharedString::from("let value = compute_something(argument_one, argument_two);");
        let runs = [TextRun {
            len: text.len(),
            font: font("Lilex"),
            ..Default::default()
        }];

        text_system.shape_line(text.clone(), px(14.), &runs, None);
        let state = text_system.line_layout_cache.state.borrow();
        let (key, _) = state.current_frame.lines.iter().next().unwrap();
        assert_eq!(key.text.as_ptr(), text.as_ptr());
    }

    #[test]
    fn replay_keeps_layouts_first_requested_outside_the_range() {
        let system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let runs = [TextRun {
            len: 8,
            ..Default::default()
        }];
        let shape = || {
            let line = system.layout_line("abcdefgh", px(14.), &runs, Some(px(6.)));
            let wrapped = system
                .shape_text("abcdefgh".into(), px(14.), &runs, Some(px(24.)), None)
                .unwrap()
                .remove(0);
            (Arc::downgrade(&line), Arc::downgrade(&wrapped.layout))
        };
        for retry in [false, true] {
            let checkpoint = system.layout_index();
            shape();
            if retry {
                system.truncate_layouts(checkpoint);
            }
            let start = system.layout_index();
            let (line, wrapped) = shape();
            let end = system.layout_index();
            system.finish_frame();
            system.reuse_layouts(start..end);
            system.finish_frame();
            assert!(line.upgrade().is_some());
            assert!(wrapped.upgrade().is_some());
            system.finish_frame();
            assert!(line.upgrade().is_none());
            assert!(wrapped.upgrade().is_none());
        }
    }

    #[test]
    fn layouts_held_outside_the_cache_outlive_frames_that_dont_use_them() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let shape = |text: &'static str| {
            let runs = [TextRun {
                len: text.len(),
                font: font("Lilex"),
                ..Default::default()
            }];
            text_system
                .shape_text(text.into(), px(14.), &runs, Some(px(100.)), None)
                .unwrap()
                .remove(0)
                .layout
        };

        let held = shape("held");
        let dropped = Arc::downgrade(&shape("dropped").unwrapped_layout);
        for _ in 0..3 {
            text_system.finish_frame();
        }

        assert!(Arc::ptr_eq(&shape("held"), &held));
        assert!(dropped.upgrade().is_none());
    }

    #[derive(Debug, Clone, Copy)]
    enum FrameAction {
        Draw,
        Hold,
        Release,
        Replay,
        AddFonts,
    }

    proptest! {
        #[test]
        fn frame_cache_matches_fresh_layouts(
            frames in prop::collection::vec(prop::collection::vec((
                prop::sample::select(vec![FrameAction::Draw, FrameAction::Hold, FrameAction::Release,
                    FrameAction::Replay, FrameAction::AddFonts]),
                0usize..4,
            ), 1..6), 3..9),
        ) {
            let fonts = Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new())));
            let system = WindowTextSystem::new(fonts.clone());
            let requests = [
                ("abcd efgh", 14., None, None),
                ("abcd efgh", 14., Some(px(26.)), None),
                ("abcd efgh", 14., Some(px(26.)), Some(1)),
                ("🙂 efgh", 18., Some(px(26.)), None),
            ];
            let shape = |system: &WindowTextSystem, slot: usize| {
                let (text, size, width, clamp) = requests[slot];
                let runs = [TextRun { len: text.len(), ..Default::default() }];
                system.shape_text(text.into(), px(size), &runs, width, clamp)
                    .unwrap().remove(0).layout
            };
            let mut held = vec![None; requests.len()];
            let mut identities = Vec::with_capacity(requests.len());
            identities.resize_with(requests.len(), std::sync::Weak::new);
            let mut previous = vec![None; requests.len()];
            for frame in frames {
                let mut current = vec![None; requests.len()];
                for (action, slot) in frame {
                    let start = system.layout_index();
                    match action {
                        FrameAction::Draw | FrameAction::Hold => {
                            let line = shape(&system, slot);
                            let cold = shape(&WindowTextSystem::new(fonts.clone()), slot);
                            prop_assert_eq!(line.wrap_width, cold.wrap_width);
                            prop_assert_eq!(line.wrap_boundaries(), cold.wrap_boundaries());
                            prop_assert_eq!(line.size(px(20.)), cold.size(px(20.)));
                            for (i, _) in requests[slot].0.char_indices() {
                                prop_assert_eq!(line.position_for_index(i, px(20.)), cold.position_for_index(i, px(20.)));
                            }
                            if let Some(existing) = identities[slot].upgrade() {
                                prop_assert!(Arc::ptr_eq(&existing, &line));
                            } else if let Some(stale) = &held[slot] {
                                prop_assert!(!Arc::ptr_eq(stale, &line));
                                prop_assert!(!Arc::ptr_eq(&stale.unwrapped_layout, &line.unwrapped_layout));
                            }
                            let (text, size, _, _) = requests[slot];
                            for (&(other_text, other_size, _, _), weak) in requests.iter().zip(&identities) {
                                if text == other_text && size == other_size && let Some(other) = weak.upgrade() {
                                    prop_assert!(Arc::ptr_eq(&other.unwrapped_layout, &line.unwrapped_layout));
                                }
                            }
                            identities[slot] = Arc::downgrade(&line);
                            if matches!(action, FrameAction::Hold) {
                                held[slot] = Some(line);
                            }
                        }
                        FrameAction::Replay => {
                            let Some(range) = previous[slot].clone() else { continue };
                            system.reuse_layouts(range);
                        }
                        FrameAction::Release => {
                            held[slot] = None;
                            continue;
                        }
                        FrameAction::AddFonts => {
                            fonts.add_fonts(Vec::new()).unwrap();
                            for range in previous.iter().flatten() {
                                system.reuse_layouts(range.clone());
                            }
                            let reset = system.layout_index();
                            prop_assert_eq!((reset.lines_index, reset.wrapped_lines_index), (0, 0));
                            identities.fill(std::sync::Weak::new());
                            previous.fill(None);
                            current.fill(None);
                            continue;
                        }
                    }
                    current[slot] = Some(start..system.layout_index());
                }
                system.finish_frame();
                for (i, weak) in identities.iter().enumerate() {
                    let retained = held[i].as_ref().is_some_and(|line| weak.ptr_eq(&Arc::downgrade(line)));
                    prop_assert_eq!(weak.upgrade().is_some(), current[i].is_some() || retained, "slot {}", i);
                }
                previous = current;
            }
        }
    }

    fn glyph_at(x: f32, index: usize) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(0),
            position: point(px(x), px(0.)),
            index,
            is_emoji: false,
        }
    }

    #[test]
    fn split_preserves_glyph_order_across_run_joins() {
        for indices in [
            [1, 1, 1, 1],
            [0, 0, 2, 3],
            [3, 1, 1, 0],
            [1, 3, 0, 2],
            [0, 2, 1, 0],
        ] {
            let source: Vec<_> = indices
                .iter()
                .enumerate()
                .map(|(x, &index)| glyph_at(x as f32, index))
                .collect();
            for join in 0..=source.len() {
                let mut glyphs = ShapedGlyphs::from_vec(source[..join].to_vec());
                let mut suffix = source[join..].iter().cloned().collect();
                glyphs.append(&mut suffix);
                assert_eq!(glyphs.order, ShapedGlyphs::from_vec(source.clone()).order);
                assert_eq!(suffix.order, GlyphIndexOrder::Constant);
                for split in 0..=4 {
                    let (left, right) = glyphs.split_at_index(split, px(10.));
                    for (half, is_right) in [(left, false), (right, true)] {
                        assert_eq!(half.order, ShapedGlyphs::from_vec(half.to_vec()).order);
                        let actual = half.iter().map(|g| (g.index, g.position.x));
                        let expected = source
                            .iter()
                            .filter(|g| (g.index >= split) == is_right)
                            .map(|g| {
                                if is_right {
                                    (g.index - split, g.position.x - px(10.))
                                } else {
                                    (g.index, g.position.x)
                                }
                            });
                        assert!(
                            actual.eq(expected),
                            "indices={indices:?}, join={join}, split={split}"
                        );
                    }
                }
            }
        }
    }

    fn make_layout(glyphs: Vec<ShapedGlyph>) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(100.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }],
            len: 0,
        }
    }

    /// A shaper can place a trailing zero-advance glyph, such as a zero-width space, a few ulps past
    /// the line's width: cosmic-text sums word widths for the width but accumulates advances for
    /// glyph positions. When that glyph is a wrap boundary, hit testing between the width and the
    /// glyph used to panic (ZED-BW8, ZED-75K, ZED-81Z); it now hits the end of that row.
    #[test]
    fn index_for_position_past_line_width() {
        let width = px(30.);
        let past_width = px(30.).0.next_up();
        let layout = WrappedLineLayout {
            unwrapped_layout: Arc::new(LineLayout {
                width,
                len: "abc\u{200b}".len(),
                ..make_layout(vec![
                    glyph_at(0., 0),
                    glyph_at(10., 1),
                    glyph_at(20., 2),
                    glyph_at(past_width, 3),
                ])
            }),
            wrap_boundaries: SmallVec::from_slice(&[
                WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 2,
                },
                WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 3,
                },
            ]),
            wrap_width: Some(px(10.)),
        };
        let line_height = px(20.);
        let at_width_in_second_row = point(width - px(20.), line_height + px(1.));

        assert_eq!(
            layout.index_for_position(at_width_in_second_row, line_height),
            Err(3)
        );
        for (align, right) in [
            (TextAlign::Left, 10.),
            (TextAlign::Center, 15.),
            (TextAlign::Right, 20.),
        ] {
            let placed = layout.placed(line_height, align, px(20.));
            let edge = point(px(right), line_height);
            assert_eq!(placed.index_for_position(edge), Err(3));
            assert_eq!(
                placed.position_for_index(3, WrapAffinity::Upstream),
                Some(edge)
            );
            let last = placed.position_for_index(3, WrapAffinity::Downstream);
            assert_eq!(
                placed.position_for_index(layout.len(), WrapAffinity::Upstream),
                last
            );
        }
    }

    fn wrap_fixture(
        text: &str,
        indices: &[usize],
        width: f32,
        limit: Option<usize>,
    ) -> WrappedLineLayout {
        let mut layout = make_layout(
            indices
                .iter()
                .enumerate()
                .map(|(i, &index)| glyph_at(i as f32 * 10., index))
                .collect(),
        );
        layout.width = px(indices.len() as f32 * 10.);
        layout.len = text.len();
        let wrap_boundaries =
            layout.compute_wrap_boundaries(text, px(width), limit, &mut WrapScratch::default());
        WrappedLineLayout {
            unwrapped_layout: Arc::new(layout),
            wrap_boundaries,
            wrap_width: Some(px(width)),
        }
    }

    #[test]
    fn visual_row_final_caret() {
        for (text, indices, last) in [("é", &[0][..], 0), ("ab", &[0, 1], 1)] {
            let layout = wrap_fixture(text, indices, 100., None);
            for (dx, expected) in [(4., last), (6., text.len())] {
                let x = px(last as f32 * 10. + dx);
                assert_eq!(layout.unwrapped_layout.closest_index_for_x(x), expected);
                assert_eq!(
                    layout.closest_index_for_position(point(x, px(0.)), px(16.)),
                    Ok(expected)
                );
            }
        }
    }

    #[test]
    fn closest_caret_uses_the_first_glyph_of_a_cluster() {
        let line = wrap_fixture("a\u{301}b", &[0, 0, 3], 40., None);
        for (x, expected) in [(10., 0), (11., 3)] {
            assert_eq!(
                line.closest_index_for_position(point(px(x), px(1.)), px(16.)),
                Ok(expected)
            );
        }
    }

    #[test]
    fn visual_row_source_lookup() {
        for (text, indices) in [
            ("אבג דהו", [11, 9, 7, 6, 4, 2, 0]),
            ("a אבג b", [0, 1, 6, 4, 2, 8, 9]),
        ] {
            let layout = wrap_fixture(text, &indices, 20., None);
            for (i, index) in indices.into_iter().enumerate() {
                assert_eq!(
                    layout.unwrapped_layout.x_for_index(index),
                    px(i as f32 * 10.)
                );
            }
            for row in 0..layout.wrap_boundaries.len() + 1 {
                let pos = point(px(10.), px(row as f32 * 16.));
                if let Ok(index) = layout.index_for_position(pos, px(16.)) {
                    assert_eq!(layout.position_for_index(index, px(16.)), Some(pos));
                }
            }
        }
    }

    #[test]
    fn visual_row_split_rebases_both_halves() {
        let layout = wrap_fixture("abc", &[2, 1, 0], 100., None);
        let (prefix, suffix) = layout.unwrapped_layout.split_at(1);
        assert_eq!(prefix.width, px(10.));
        assert_eq!(glyph_x_positions(&prefix), [0.]);
        assert_eq!(glyph_x_positions(&suffix), [0., 10.]);
    }

    #[test]
    fn visual_row_vertical_edges() {
        let layout = wrap_fixture("abcd", &[0, 1, 2, 3], 20., None);
        assert_eq!(
            layout.index_for_position(point(px(1.), px(-1.)), px(16.)),
            Err(0)
        );
        assert_eq!(
            layout.index_for_position(point(px(1.), px(32.)), px(16.)),
            Err(4)
        );
    }

    #[test]
    fn visual_row_fragments_and_affinity() {
        let mut layout = wrap_fixture("abcde", &[0, 1, 2, 3, 4], 30., None);
        let line = Arc::get_mut(&mut layout.unwrapped_layout).unwrap();
        let glyphs = ShapedGlyphs::from_vec(line.runs[0].glyphs[2..].to_vec());
        line.runs[0].glyphs = ShapedGlyphs::from_vec(line.runs[0].glyphs[..2].to_vec());
        line.runs.push(ShapedRun {
            font_id: FontId(1),
            glyphs,
        });
        layout.wrap_boundaries =
            line.compute_wrap_boundaries("abcde", px(30.), None, &mut WrapScratch::default());
        assert_eq!(
            layout
                .rows()
                .map(|row| row
                    .runs()
                    .map(|(font, glyphs)| (font, glyphs.len()))
                    .collect_vec())
                .collect_vec(),
            [vec![(FontId(0), 2), (FontId(1), 1)], vec![(FontId(1), 2)]]
        );
        assert_eq!(
            layout.position_for_index(3, px(16.)),
            Some(point(px(30.), px(0.)))
        );
        assert_eq!(
            layout
                .placed(px(16.), TextAlign::Left, px(30.))
                .position_for_index(3, WrapAffinity::Downstream),
            Some(point(px(0.), px(16.)))
        );
        assert_eq!(
            layout.index_for_position(point(px(0.), px(16.)), px(16.)),
            Ok(3)
        );
    }

    #[test]
    fn visual_row_content_width() {
        for (text, indices, width, limit, content) in [
            ("", &[][..], 20., None, 0.),
            ("a", &[0], 5., None, 10.),
            ("abcd", &[0, 1, 2, 3], 20., Some(1), 40.),
        ] {
            let layout = wrap_fixture(text, indices, width, limit);
            assert_eq!(layout.row_count(), 1);
            assert_eq!(layout.content_width(), px(content));
            assert_eq!(layout.width(), px(width.min(content)));
            assert_eq!(
                layout.position_for_index(0, px(16.)),
                Some(Point::default())
            );
            for x in [px(0.), px(6.), px(12.)] {
                assert_eq!(
                    layout.index_for_position(point(x, px(0.)), px(16.)).ok(),
                    layout.unwrapped_layout.index_for_x(x)
                );
            }
        }
    }

    #[test]
    fn wrapped_word_is_split_again_if_it_still_overflows() {
        let line = LineLayout {
            len: 4,
            width: px(6.),
            ..make_layout(vec![
                glyph_at(0., 0),
                glyph_at(1., 1),
                glyph_at(2., 2),
                glyph_at(3., 3),
            ])
        };
        let mut scratch = WrapScratch::default();
        for (limit, expected) in [(None, &[2, 3][..]), (Some(2), &[2]), (Some(1), &[])] {
            let breaks = line.compute_wrap_boundaries("a aa", px(3.), limit, &mut scratch);
            assert_eq!(breaks.iter().map(|at| at.glyph_ix).collect_vec(), expected);
        }
    }

    #[test]
    fn aligned_glyph_edges_are_half_open() {
        for tenths in 70..=90 {
            let advance = px(tenths as f32 / 10.);
            let line = LineLayout {
                len: 2,
                width: advance * 2.,
                ..make_layout(vec![glyph_at(0., 0), glyph_at(advance.0, 1)])
            };
            let layout = WrappedLineLayout {
                unwrapped_layout: Arc::new(line),
                ..Default::default()
            };
            for origin in [px(0.), px(130.25)] {
                for (align, fraction) in [
                    (TextAlign::Left, 0.),
                    (TextAlign::Center, 0.5),
                    (TextAlign::Right, 1.),
                ] {
                    let placed = layout
                        .placed(px(16.), align, px(100.))
                        .at(point(origin, px(0.)));
                    let left = origin + (px(100.) - advance * 2.) * fraction;
                    let hit = |x| placed.index_for_position(point(x, px(1.)));
                    let middle = left + advance;
                    let end = left + advance * 2.;
                    assert_eq!(
                        placed.position_for_index(1, WrapAffinity::Upstream),
                        Some(point(middle, px(0.)))
                    );
                    assert_eq!(hit(px(middle.0.next_down())), Ok(0));
                    assert_eq!(hit(middle), Ok(1), "{advance:?} {align:?}");
                    assert_eq!(hit(px(end.0.next_down())), Ok(1));
                    assert_eq!(hit(end), Err(2), "{advance:?} {align:?}");
                }
            }
        }
    }

    #[test]
    fn fractional_row_edges_are_half_open() {
        let layout = wrap_fixture("aaaaaaaaaaaa", &(0..12).collect_vec(), 10., None);
        for tenths in 100..=200 {
            let height = px(tenths as f32 / 10.);
            for row in 1usize..=12 {
                let edge = height * row;
                let hit = |y| layout.index_for_position(point(px(1.), y), height);
                assert_eq!(
                    hit(px(edge.0.next_down())),
                    Ok(row - 1),
                    "{height:?} row {row}"
                );
                let expected = if row == 12 { Err(12) } else { Ok(row) };
                assert_eq!(hit(edge), expected, "{height:?} row {row}");
                assert_eq!(hit(px(edge.0.next_up())), expected, "{height:?} row {row}");
            }
        }
    }

    proptest! {
        #[test]
        fn wrapping_matches_greedy_word_fit(
            words in prop::collection::vec(prop::collection::vec(1u8..=12, 1..7), 1..7),
            widths in prop::collection::vec((1u16..=48, prop::option::of(1usize..6)), 3..8),
        ) {
            let text = words.iter().map(|word| "a".repeat(word.len())).join(" ");
            let advances = words.join(&1u8);
            let mut x = 0.;
            let mut line = make_layout(advances.iter().enumerate().map(|(index, &advance)| {
                let glyph = glyph_at(x, index);
                x += f32::from(advance);
                glyph
            }).collect());
            line.len = text.len();
            line.width = px(x);
            let mut scratch = WrapScratch::default();
            for (width, limit) in widths {
                let mut expected = Vec::new();
                let mut start = 0;
                while start < text.len() && Some(expected.len() + 1) != limit {
                    let fits = (start + 1..=text.len()).rev().find(|&end| {
                        advances[start..end].iter().copied().map(u16::from).sum::<u16>() <= width
                    }).unwrap_or(start + 1);
                    if fits == text.len() { break; }
                    let end = (start + 1..=fits).rev()
                        .find(|&i| text.as_bytes()[i-1] == b' ').unwrap_or(fits);
                    expected.push(end);
                    start = end;
                }
                let breaks = line.compute_wrap_boundaries(&text, px(f32::from(width)), limit, &mut scratch);
                let actual = breaks.iter().map(|at| at.glyph_ix).collect_vec();
                prop_assert_eq!(actual, expected, "text={:?}, width={}, limit={:?}", text, width, limit);
            }
        }

        #[test]
        fn reordered_rows_match_flat_cells(
            cells in prop::collection::vec((any::<u8>(), any::<bool>(), any::<bool>()), 1..25),
            columns in 1usize..10,
        ) {
            let text = cells.iter().map(|&(_, _, wide)| if wide { 'é' } else { 'a' }).collect::<String>();
            let mut order = text.char_indices().map(|(i, _)| i).enumerate().collect_vec();
            order.sort_by_key(|&(i, _)| cells[i].0);
            let mut line = LineLayout { len: text.len(), width: px(8.) * cells.len(), ..Default::default() };
            let mut fonts = Vec::new();
            for (i, &(_, index)) in order.iter().enumerate() {
                if i == 0 || cells[i].1 {
                    line.runs.push(ShapedRun { font_id: FontId(i), glyphs: ShapedGlyphs::default() });
                }
                let run = line.runs.last_mut().unwrap();
                fonts.push(run.font_id);
                run.glyphs.push(glyph_at(i as f32 * 8., index));
            }
            let width = px(8.) * columns;
            let layout = WrappedLineLayout {
                wrap_boundaries: line.compute_wrap_boundaries(&text, width, None, &mut WrapScratch::default()),
                unwrapped_layout: Arc::new(line),
                wrap_width: Some(width),
            };
            let mut source_rows = vec![0; cells.len()];
            for (i, &(logical, index)) in order.iter().enumerate() {
                source_rows[logical] = i / columns;
                prop_assert_eq!(layout.unwrapped_layout.font_id_for_index(index), Some(fonts[i]));
                prop_assert_eq!(layout.unwrapped_layout.x_for_index(index), px(8.) * i);
            }
            let breaks = text.char_indices().skip(1).zip(source_rows.windows(2))
                .filter_map(|((index, _), pair)| (pair[0] != pair[1]).then_some(index)).collect_vec();
            prop_assert_eq!(layout.source_breaks().collect_vec(), breaks);
            for (align, inset) in [(TextAlign::Left, 0.), (TextAlign::Center, 0.5), (TextAlign::Right, 1.)] {
                let placed = layout.placed(px(17.), align, px(100.));
                for (row, chunk) in order.chunks(columns).enumerate() {
                    let left = (100. - chunk.len() as f32 * 8.) * inset;
                    for (column, &(_, index)) in chunk.iter().enumerate() {
                        let pos = point(px(left + column as f32 * 8.), px(17.) * row);
                        prop_assert_eq!(placed.position_for_index(index, WrapAffinity::Downstream), Some(pos));
                        prop_assert_eq!(placed.index_for_position(pos), Ok(index));
                        let next = order.get(row * columns + column + 1).map_or(text.len(), |&(_, ix)| ix);
                        for (dx, expected) in [(4., index), (5., next)] {
                            prop_assert_eq!(placed.closest_index_for_position(pos + point(px(dx), px(1.))), Ok(expected));
                        }
                    }
                }
                prop_assert_eq!(placed.position_for_index(text.len() + 1, WrapAffinity::Upstream), None);
            }
        }
    }

    #[test]
    fn unicode_wrapping_preserves_overlapping_clusters() {
        let text = "fi\u{301}x";
        for indices in [[0, 2, 4], [4, 2, 0]] {
            let layout = wrap_fixture(text, &indices, 1., None);
            assert_eq!(layout.source_breaks().collect_vec(), [4]);
            assert_eq!(layout.row_count(), 2);
        }
    }

    proptest! {
        #[test]
        fn unicode_carets_match_cluster_starts(
            clusters in prop::collection::vec((
                prop::sample::select(vec!["v\u{304}", "ffi", "👍🏽", "א\u{5b0}"]),
                1u8..=12, -6i8..=6, any::<bool>(),
            ), 1..16),
        ) {
            let mut text = String::new();
            let mut line = LineLayout::default();
            let mut stops = Vec::new();
            let mut x = 0i32;
            for (cluster, advance, offset, split) in clusters {
                let index = text.len();
                text.push_str(cluster);
                stops.push((x, index));
                let mut glyphs = ShapedGlyphs::default();
                glyphs.push(glyph_at(x as f32, index));
                if split {
                    line.runs.push(ShapedRun { font_id: FontId(0), glyphs });
                    glyphs = ShapedGlyphs::default();
                }
                glyphs.push(glyph_at(x as f32 + f32::from(offset), index));
                line.runs.push(ShapedRun { font_id: FontId(1), glyphs });
                x += i32::from(advance);
            }
            line.len = text.len();
            line.width = px(x as f32);
            stops.push((x, text.len()));
            for half_pixel in 0..=2 * x {
                let (_, expected) = stops.iter().min_by_key(|(start, _)| (2 * start - half_pixel).abs()).unwrap();
                let query = px(half_pixel as f32 / 2.);
                prop_assert_eq!(line.closest_index_for_x(query), *expected, "x={:?}", query);
            }
        }

        #[test]
        fn unicode_wrapping_matches_indivisible_spans(
            spans in prop::collection::vec((
                prop::sample::select(vec!["a", "ffi", "é", "v\u{304}", "س\u{64e}", "🇯🇵", "👍🏽", "👩‍💻", "1\u{fe0f}\u{20e3}", "か\u{3099}"]),
                any::<bool>(), any::<bool>(), 1u8..=12,
            ), 1..16),
        ) {
            let mut text = String::new();
            let mut groups = Vec::new();
            for &(span, ligate, reverse, advance) in &spans {
                let mut indices = span.char_indices().map(|(i, _)| text.len() + i).collect_vec();
                if ligate || span == "ffi" {
                    indices.truncate(1);
                }
                if reverse {
                    indices.reverse();
                }
                groups.push((text.len(), indices, f32::from(advance)));
                text.push_str(span);
            }
            let breaks = groups.iter().skip(1).map(|(start, _, _)| *start).collect_vec();
            let mut scratch = WrapScratch::default();
            for reverse in [false, true] {
                if reverse { groups.reverse(); }
                let mut line = LineLayout { len: text.len(), ..Default::default() };
                for (_, indices, advance) in &groups {
                    for (i, &index) in indices.iter().enumerate() {
                        let x = line.width.0 + *advance * i as f32 / indices.len() as f32;
                        line.runs.push(ShapedRun {
                            font_id: FontId(i),
                            glyphs: ShapedGlyphs::from_vec(vec![glyph_at(x, index)]),
                        });
                    }
                    line.width += px(*advance);
                }
                let layout = WrappedLineLayout {
                    wrap_boundaries: line.compute_wrap_boundaries(&text, Pixels::ZERO, None, &mut scratch),
                    unwrapped_layout: Arc::new(line),
                    wrap_width: Some(Pixels::ZERO),
                };
                prop_assert_eq!(layout.source_breaks().collect_vec(), &breaks[..]);
                prop_assert_eq!(layout.row_count(), groups.len());
                for (row, (_, indices, advance)) in layout.rows().zip(&groups) {
                    let actual = row.runs().flat_map(|(_, glyphs)| glyphs).map(|g| g.index).collect_vec();
                    prop_assert_eq!(actual, &indices[..]);
                    prop_assert_eq!(row.width(), px(*advance));
                }
            }
        }
    }

    fn glyph_x_positions(layout: &LineLayout) -> Vec<f32> {
        layout.runs[0]
            .glyphs
            .iter()
            .map(|g| f32::from(g.position.x))
            .collect()
    }

    #[test]
    fn test_wrap_preserves_shaped_clusters() {
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(5., 0),
            glyph_at(10., 3),
            glyph_at(15., 3),
        ]);
        layout.width = px(20.);
        layout.len = "你好".len();
        assert_eq!(
            layout
                .compute_wrap_boundaries("你好", px(15.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );

        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 0)]);
        layout.width = px(20.);
        layout.len = 1;
        assert!(
            layout
                .compute_wrap_boundaries("a", px(10.), None, &mut WrapScratch::default())
                .is_empty()
        );
    }

    #[test]
    fn test_wrap_right_to_left_text() {
        for (text, indices, expected_boundaries) in [
            ("אבג דהו", vec![11, 9, 7, 6, 4, 2, 0], vec![4]),
            ("a אבג b", vec![0, 1, 6, 4, 2, 8, 9], vec![2, 6]),
        ] {
            let mut layout = make_layout(
                indices
                    .iter()
                    .enumerate()
                    .map(|(position, index)| glyph_at(position as f32 * 10., *index))
                    .collect(),
            );
            layout.width = px(indices.len() as f32 * 10.);
            layout.len = text.len();
            assert_eq!(
                layout.compute_wrap_boundaries(text, px(40.), None, &mut WrapScratch::default()),
                expected_boundaries
                    .into_iter()
                    .map(|glyph_ix| WrapBoundary {
                        run_ix: 0,
                        glyph_ix
                    })
                    .collect::<SmallVec<[WrapBoundary; 1]>>(),
                "{text:?}",
            );
        }
    }

    #[test]
    fn test_wrap_ignores_breaks_inside_shaped_clusters() {
        let text = "x a-bcde";
        let mut layout = make_layout(
            [0, 1, 2, 5, 6, 7]
                .into_iter()
                .map(|index| glyph_at(index as f32 * 10., index))
                .collect(),
        );
        layout.width = px(80.);
        layout.len = text.len();
        assert_eq!(
            layout
                .compute_wrap_boundaries(text, px(60.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );
    }

    #[test]
    fn test_force_width_latin_unchanged() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(8., 1), glyph_at(16., 2)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_marks_not_advanced() {
        let cell_width = px(8.);
        // Simulates Thai "กี" — base consonant at x=0, combining vowel also at x=0
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // ี (combining mark, same x)
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0.]);
    }

    #[test]
    fn test_force_width_base_after_combining_mark() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(0., 3), glyph_at(8., 6)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 8.]);
    }

    #[test]
    fn test_force_width_multiple_combining_marks() {
        let cell_width = px(8.);
        // Simulates "ก้" — base + vowel + tone mark (two combining marks stacked)
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // vowel (combining)
            glyph_at(0., 6), // tone mark (combining)
            glyph_at(8., 9), // next base
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 0., 8.]);
    }

    #[test]
    fn test_force_width_corrects_drifted_base_positions() {
        let cell_width = px(8.);
        // Font metrics don't perfectly match cell grid — glyphs drift >1px from cell boundary
        let mut layout = make_layout(vec![
            glyph_at(0.5, 0),  // within 1px tolerance, kept as-is
            glyph_at(10.2, 1), // >1px off from 8.0, corrected
            glyph_at(19.8, 2), // >1px off from 16.0, corrected
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_mark_after_within_tolerance_base() {
        let cell_width = px(8.);
        // Base glyph is within 1px of grid so it keeps its shaped position.
        // The combining mark must align to the base's actual position, not the grid slot.
        let mut layout = make_layout(vec![glyph_at(0.5, 0), glyph_at(0.5, 3)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 0.5]);
    }

    #[test]
    fn test_wrap_ignores_the_sign_of_a_zero_wrap_width_in_the_cache() {
        let runs = [FontRun {
            len: 2,
            font_id: FontId(1),
        }];

        let cold_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        let cold = cold_cache.layout_wrapped_line("ab", px(0.), &runs, Some(px(0.)), None);

        let warm_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        warm_cache.layout_wrapped_line("ab", px(0.), &runs, Some(-px(0.)), None);
        let warm = warm_cache.layout_wrapped_line("ab", px(0.), &runs, Some(px(0.)), None);

        assert_eq!(warm.wrap_boundaries, cold.wrap_boundaries);
    }

    #[test]
    fn wrap_plan_is_lazy_and_shared_across_widths_and_frames() {
        let text = "one café two three four";
        let runs = [FontRun {
            len: text.len(),
            font_id: FontId(1),
        }];
        let cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        let shape = |width, clamp| cache.layout_wrapped_line(text, px(14.), &runs, width, clamp);
        let plan = || {
            let state = cache.state.borrow();
            let line = state.current_frame.lines.values().next().unwrap();
            line.plan.get().map(|plan| plan.as_ptr())
        };
        let unwrapped = shape(None, None);
        assert!(plan().is_none());
        assert_eq!(shape(Some(px(1000.)), None).row_count(), 1);
        assert!(plan().is_none());
        assert_eq!(shape(Some(px(30.)), Some(1)).row_count(), 1);
        assert!(plan().is_none());
        let narrow = shape(Some(px(30.)), None);
        let first = plan().unwrap();
        cache.finish_frame();
        let wide = shape(Some(px(70.)), None);
        assert!(wide.row_count() < narrow.row_count());
        assert!(Arc::ptr_eq(
            &unwrapped.unwrapped_layout,
            &wide.unwrapped_layout
        ));
        assert_eq!(plan(), Some(first));
    }

    #[test]
    fn test_wrap_cache_distinguishes_max_lines() {
        let text = "one two three four five six";
        let runs = [FontRun {
            len: text.len(),
            font_id: FontId(1),
        }];
        let cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());

        let unclamped = cache.layout_wrapped_line(text, px(14.), &runs, Some(px(50.)), None);
        assert!(unclamped.wrap_boundaries.len() > 1);

        let clamped = cache.layout_wrapped_line(text, px(14.), &runs, Some(px(50.)), Some(1));
        assert!(clamped.wrap_boundaries.is_empty());
    }
}
