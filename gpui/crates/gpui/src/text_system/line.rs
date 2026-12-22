use crate::{
    App, Bounds, DevicePixels, FontId, Half, Hsla, LineLayout, Pixels, PlacedLine, Point,
    RenderGlyphParams, Result, SharedString, Size, StrikethroughStyle, TextAlign, UnderlineStyle,
    Window, WindowTextSystem, WrappedLineLayout, black, fill, point, px, size, underline_y_offset,
};
use derive_more::{Deref, DerefMut};
use smallvec::SmallVec;
use std::{ops::Range, sync::Arc};

/// Pre-computed glyph data for efficient painting without per-glyph cache lookups.
///
/// This is produced by `ShapedLine::compute_glyph_raster_data` during prepaint
/// and consumed by `ShapedLine::paint_with_raster_data` during paint.
#[derive(Clone, Debug)]
pub struct GlyphRasterData {
    /// The raster bounds for each glyph, in paint order.
    pub bounds: Vec<Bounds<DevicePixels>>,
    /// The render params for each glyph (needed for sprite atlas lookup).
    pub params: Vec<RenderGlyphParams>,
}

/// Set the text decoration for a run of text.
#[derive(Debug, Clone)]
pub struct DecorationRun {
    /// The length of the run in utf-8 bytes.
    pub len: u32,

    /// The color for this run
    pub color: Hsla,

    /// The background color for this run
    pub background_color: Option<Hsla>,

    /// The underline style for this run
    pub underline: Option<UnderlineStyle>,

    /// The strikethrough style for this run
    pub strikethrough: Option<StrikethroughStyle>,
}

/// A line of text that has been shaped and decorated.
#[derive(Clone, Default, Debug, Deref, DerefMut)]
pub struct ShapedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<LineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: SmallVec<[DecorationRun; 32]>,
}

impl ShapedLine {
    /// Returns a forward-only cursor for this shaped line.
    pub fn cursor(&self) -> ShapedLineCursor<'_> {
        assert_eq!(
            self.len(),
            self.text.len(),
            "cannot split a shaped line with an adjusted length"
        );
        let byte_ordered = self.layout.is_byte_ordered();
        ShapedLineCursor {
            line: self,
            unordered_remainder: (!byte_ordered).then(|| self.clone()),
            byte_index: 0,
            run_index: 0,
            glyph_index: 0,
            decoration_index: 0,
            decoration_offset: 0,
            x_offset: px(0.),
        }
    }

    /// The length of the line in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len
    }

    /// The width of the shaped line in pixels.
    ///
    /// This is the glyph advance width computed by the text shaping system and is useful for
    /// incrementally advancing a "pen" when painting multiple fragments on the same row.
    pub fn width(&self) -> Pixels {
        self.layout.width
    }

    /// Override the len, useful if you're rendering text a
    /// as text b (e.g. rendering invisibles).
    pub fn with_len(mut self, len: usize) -> Self {
        let layout = self.layout.as_ref();
        self.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width: layout.width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs: layout.runs.clone(),
            len,
        });
        self
    }

    /// Paint the line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        self.paint_with_underline_handler(
            origin,
            line_height,
            align,
            align_width,
            window,
            cx,
            |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the line with a handler for each underline.
    pub fn paint_with_underline_handler(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
        mut paint_underline: impl FnMut(
            Range<usize>,
            Point<Pixels>,
            Pixels,
            &UnderlineStyle,
            &mut Window,
        ),
    ) -> Result<()> {
        paint_line(
            self.layout
                .placement(origin, line_height, align, align_width),
            &self.decoration_runs,
            window,
            &mut paint_underline,
        )
    }

    /// Paint the background of the line to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.layout
                .placement(origin, line_height, align, align_width),
            &self.decoration_runs,
            window,
        )
    }

    /// Split this shaped line at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)` with original positions.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - Decoration runs are partitioned at the boundary; a run that straddles it is
    ///   split into two with adjusted lengths.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (ShapedLine, ShapedLine) {
        let (left_layout, right_layout) = self.layout.split_at(byte_index);

        // Partition decoration runs. A run straddling the boundary is split into two.
        let mut left_decorations = SmallVec::new();
        let mut right_decorations = SmallVec::new();
        let mut decoration_offset = 0u32;
        let split_point = byte_index as u32;

        for decoration in &self.decoration_runs {
            let run_end = decoration_offset + decoration.len;

            if run_end <= split_point {
                left_decorations.push(decoration.clone());
            } else if decoration_offset >= split_point {
                right_decorations.push(decoration.clone());
            } else {
                let left_len = split_point - decoration_offset;
                let right_len = run_end - split_point;
                left_decorations.push(DecorationRun {
                    len: left_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
                right_decorations.push(DecorationRun {
                    len: right_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }

            decoration_offset = run_end;
        }

        // Split text
        let left_text = if byte_index == self.text.len() {
            self.text.clone()
        } else {
            SharedString::new(&self.text[..byte_index])
        };
        let right_text = if byte_index == 0 {
            self.text.clone()
        } else {
            SharedString::new(&self.text[byte_index..])
        };

        let left = ShapedLine {
            layout: Arc::new(left_layout),
            text: left_text,
            decoration_runs: left_decorations,
        };

        let right = ShapedLine {
            layout: Arc::new(right_layout),
            text: right_text,
            decoration_runs: right_decorations,
        };

        (left, right)
    }
}

/// Incrementally splits a [`ShapedLine`] at increasing UTF-8 byte boundaries.
///
/// Each piece preserves the original glyphs and decorations, rebased as in
/// [`ShapedLine::split_at`]. Byte-ordered glyphs are advanced in linear time,
/// copying each glyph and byte at most once; visually reordered glyphs fall
/// back to the existing split operation.
pub struct ShapedLineCursor<'a> {
    line: &'a ShapedLine,
    /// Bidirectional shaping can put glyphs out of byte order.
    unordered_remainder: Option<ShapedLine>,
    byte_index: usize,
    run_index: usize,
    glyph_index: usize,
    decoration_index: usize,
    decoration_offset: u32,
    x_offset: Pixels,
}

impl<'a> ShapedLineCursor<'a> {
    /// Takes the bytes since the previous boundary.
    ///
    /// Panics if the boundary precedes the previous one, exceeds the line's
    /// length, or falls inside a UTF-8 character.
    pub fn take_until(&mut self, byte_index: usize) -> ShapedLine {
        assert!(
            byte_index >= self.byte_index,
            "split boundary moved backwards"
        );
        assert!(
            byte_index <= self.line.len(),
            "split boundary exceeds line length"
        );
        assert!(
            self.line.text.is_char_boundary(byte_index),
            "split boundary is not a UTF-8 character boundary"
        );
        let previous_index = self.byte_index;
        let previous_x = self.x_offset;
        if let Some(remainder) = &mut self.unordered_remainder {
            let (piece, rest) = remainder.split_at(byte_index - previous_index);
            *remainder = rest;
            self.byte_index = byte_index;
            self.x_offset = self.line.layout.x_for_index(byte_index);
            return piece;
        }
        let mut runs = Vec::new();
        let mut next_x = self.line.layout.width;
        while let Some(run) = self.line.layout.runs.get(self.run_index) {
            let start = self.glyph_index;
            while let Some(glyph) = run.glyphs.get(self.glyph_index) {
                if glyph.index >= byte_index {
                    break;
                }
                self.glyph_index += 1;
            }
            let end = self.glyph_index;
            if start < end {
                runs.push(crate::ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[start..end]
                        .iter()
                        .map(|glyph| crate::ShapedGlyph {
                            id: glyph.id,
                            position: point(glyph.position.x - previous_x, glyph.position.y),
                            index: glyph.index - previous_index,
                            is_emoji: glyph.is_emoji,
                        })
                        .collect(),
                });
            }
            if let Some(glyph) = run.glyphs.get(self.glyph_index) {
                next_x = glyph.position.x;
                break;
            }
            self.run_index += 1;
            self.glyph_index = 0;
        }
        let mut decorations = SmallVec::new();
        while let Some(decoration) = self.line.decoration_runs.get(self.decoration_index)
            && (self.decoration_offset < byte_index as u32
                || (decoration.len == 0 && self.decoration_offset == byte_index as u32))
        {
            let end = self.decoration_offset + decoration.len;
            let start = self.decoration_offset.max(previous_index as u32);
            let len = end.min(byte_index as u32) - start;
            if len > 0 || decoration.len == 0 {
                decorations.push(DecorationRun {
                    len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }
            if end <= byte_index as u32 {
                self.decoration_index += 1;
                self.decoration_offset = end;
            } else {
                break;
            }
        }
        self.byte_index = byte_index;
        self.x_offset = next_x;
        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: self.line.layout.font_size,
                width: next_x - previous_x,
                ascent: self.line.layout.ascent,
                descent: self.line.layout.descent,
                runs,
                len: byte_index - previous_index,
            }),
            text: SharedString::new(&self.line.text[previous_index..byte_index]),
            decoration_runs: decorations,
        }
    }

    /// Returns the original line's x position at the current boundary.
    pub fn x_offset(&self) -> Pixels {
        self.x_offset
    }
}

impl LineLayout {
    fn placement(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
    ) -> PlacedLine<'_> {
        PlacedLine::new(
            self,
            &[],
            line_height,
            align,
            align_width.unwrap_or(self.width),
        )
        .at(origin)
    }

    /// Paint this layout to the window, using the given decoration runs to color
    /// glyphs and draw underlines and strikethroughs.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint`] for callers that
    /// hold a bare layout and track decorations themselves.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        paint_line(
            self.placement(origin, line_height, align, align_width),
            decoration_runs,
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of this layout to the window, using the given
    /// decoration runs to determine background colors.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint_background`] for
    /// callers that hold a bare layout and track decorations themselves.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.placement(origin, line_height, align, align_width),
            decoration_runs,
            window,
        )
    }
}

/// A line of text that has been shaped, decorated, and wrapped by the text layout system.
#[derive(Default, Debug, Deref, DerefMut)]
pub struct WrappedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<WrappedLineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: Vec<DecorationRun>,
}

impl WrappedLine {
    fn placement(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
    ) -> PlacedLine<'_> {
        let width = bounds
            .map(|b| b.size.width)
            .or(self.wrap_width)
            .unwrap_or(self.unwrapped_layout.width);
        self.placed(line_height, align, width).at(origin)
    }

    /// The length of the underlying, unwrapped layout, in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len()
    }

    /// Paint this line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        paint_line(
            self.placement(origin, line_height, align, bounds),
            &self.decoration_runs,
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of line of text to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.placement(origin, line_height, align, bounds),
            &self.decoration_runs,
            window,
        )
    }
}

#[derive(Default)]
struct DecorationCursor {
    ix: usize,
    start: usize,
}

impl DecorationCursor {
    fn seek<'a>(
        &mut self,
        runs: &'a [DecorationRun],
        index: usize,
    ) -> (Range<usize>, Option<&'a DecorationRun>) {
        while index < self.start {
            self.ix -= 1;
            self.start -= runs[self.ix].len as usize;
        }
        while let Some(run) = runs.get(self.ix) {
            let end = self.start + run.len as usize;
            if index < end {
                return (self.start..end, Some(run));
            }
            self.start = end;
            self.ix += 1;
        }
        (self.start..usize::MAX, None)
    }
}

fn paint_line(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    window: &mut Window,
    paint_underline: &mut dyn FnMut(
        Range<usize>,
        Point<Pixels>,
        Pixels,
        &UnderlineStyle,
        &mut Window,
    ),
) -> Result<()> {
    window.invalidator.debug_assert_paint();
    let content_mask = window.content_mask();
    if is_outside_content_mask(
        line,
        decoration_runs,
        &content_mask.bounds,
        window.text_system(),
    ) {
        return Ok(());
    }

    window.paint_layer(|window| {
        let layout = line.layout;
        let line_height = line.line_height;
        let baseline_offset = point(px(0.), layout.baseline_offset(line_height));
        let underline_y_offset = underline_y_offset(line_height, layout.ascent, layout.descent);
        let mut decorations = DecorationCursor::default();
        let mut glyph_state = window.glyph_paint_state();
        let mut glyph_metrics = GlyphMetrics::default();
        // Each glyph is placed from an anchor, not by adding up the steps from the start of
        // the line: in f32 the sum drifts by whole pixels over thousands of glyphs.
        for placed in line.rows() {
            let row_y = placed.origin.y;
            let mut active = 0..0;
            let mut color = black();
            let mut current_underline: Option<(Pixels, UnderlineStyle, Range<usize>)> = None;
            let mut current_strikethrough: Option<(Pixels, StrikethroughStyle)> = None;
            let underline_y = row_y + underline_y_offset;
            let strikethrough_y = row_y + (((layout.ascent * 0.5) + baseline_offset.y) * 0.5);

            for (font_id, mut glyphs) in placed.row.runs() {
                let max_glyph_size = glyph_metrics.size(font_id, layout, window);
                while let Some(glyph) = glyphs.first() {
                    let glyph_origin = point(placed.glyph_x(glyph), row_y);

                    if !active.contains(&glyph.index) {
                        let mut finished_underline = None;
                        let mut finished_strikethrough = None;
                        let (range, style_run) = decorations.seek(decoration_runs, glyph.index);
                        active = range;

                        if let Some(style_run) = style_run {
                            if let Some((_, underline_style, underline_range)) =
                                &mut current_underline
                            {
                                if style_run.underline.as_ref() != Some(underline_style)
                                    || active.start > underline_range.end
                                    || active.end < underline_range.start
                                {
                                    finished_underline = current_underline.take();
                                } else {
                                    underline_range.start = underline_range.start.min(active.start);
                                    underline_range.end = underline_range.end.max(active.end);
                                }
                            }
                            if let Some(run_underline) = style_run.underline.as_ref() {
                                current_underline.get_or_insert((
                                    glyph_origin.x,
                                    UnderlineStyle {
                                        color: Some(run_underline.color.unwrap_or(style_run.color)),
                                        thickness: run_underline.thickness,
                                        wavy: run_underline.wavy,
                                    },
                                    active.clone(),
                                ));
                            }
                            if let Some((_, strikethrough_style)) = &mut current_strikethrough
                                && style_run.strikethrough.as_ref() != Some(strikethrough_style)
                            {
                                finished_strikethrough = current_strikethrough.take();
                            }
                            if let Some(run_strikethrough) = style_run.strikethrough.as_ref() {
                                current_strikethrough.get_or_insert((
                                    glyph_origin.x,
                                    StrikethroughStyle {
                                        color: Some(
                                            run_strikethrough.color.unwrap_or(style_run.color),
                                        ),
                                        thickness: run_strikethrough.thickness,
                                    },
                                ));
                            }

                            color = style_run.color;
                        } else {
                            color = black();
                            finished_underline = current_underline.take();
                            finished_strikethrough = current_strikethrough.take();
                        }

                        if let Some((mut start, underline_style, underline_range)) =
                            finished_underline
                        {
                            if start == glyph_origin.x {
                                start -= max_glyph_size.width.half();
                            }
                            paint_underline(
                                underline_range,
                                point(start, underline_y),
                                glyph_origin.x - start,
                                &underline_style,
                                window,
                            );
                        }

                        if let Some((mut start, strikethrough_style)) = finished_strikethrough {
                            if start == glyph_origin.x {
                                start -= max_glyph_size.width.half();
                            }
                            window.paint_strikethrough(
                                point(start, strikethrough_y),
                                glyph_origin.x - start,
                                &strikethrough_style,
                            );
                        }
                    }

                    let count = glyphs[1..]
                        .iter()
                        .position(|g| !active.contains(&g.index))
                        .map_or(glyphs.len(), |i| i + 1);
                    let (span, rest) = glyphs.split_at(count);
                    glyphs = rest;
                    let run = window.prepare_glyph_run(
                        &mut glyph_state,
                        font_id,
                        layout.font_size,
                        color,
                    );
                    for glyph in span {
                        let glyph_origin = point(placed.glyph_x(glyph), row_y);
                        let max_glyph_bounds = Bounds {
                            origin: glyph_origin,
                            size: max_glyph_size,
                        };

                        if max_glyph_bounds.intersects(&content_mask.bounds) {
                            let vertical_offset = point(px(0.0), glyph.position.y);
                            if glyph.is_emoji {
                                window.paint_emoji_with_state(
                                    &glyph_state,
                                    glyph_origin + baseline_offset + vertical_offset,
                                    font_id,
                                    glyph.id,
                                    layout.font_size,
                                )?;
                            } else {
                                window.paint_glyph_with_state(
                                    &run,
                                    glyph_origin + baseline_offset + vertical_offset,
                                    glyph.id,
                                )?;
                            }
                        }
                    }
                }
            }

            if current_underline.is_none() && current_strikethrough.is_none() {
                continue;
            }

            let end = placed.end_x();
            if let Some((start, style, range)) = current_underline {
                let start = glyph_metrics.decoration_start(start, end);
                paint_underline(
                    range,
                    point(start, underline_y),
                    end - start,
                    &style,
                    window,
                );
            }
            if let Some((start, style)) = current_strikethrough {
                let start = glyph_metrics.decoration_start(start, end);
                window.paint_strikethrough(point(start, strikethrough_y), end - start, &style);
            }
        }

        Ok(())
    })
}

/// Whether no glyph of the line can intersect `mask`, so painting it would add nothing.
///
/// This mirrors the per-glyph check in `paint_line`: rows only move down, by `line_height` at
/// each wrap, so the first row and the tallest run on the last row bound every glyph. Lines
/// with underlines or strikethroughs are always painted, since those report to callers.
fn is_outside_content_mask(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    mask: &Bounds<Pixels>,
    text_system: &WindowTextSystem,
) -> bool {
    // Culling relies on wrapped rows only moving down, which a negative or NaN line height breaks.
    if line.line_height < px(0.) || line.line_height.0.is_nan() {
        return false;
    }
    let below_mask = line.origin.y >= mask.bottom();
    // Most lines start inside the mask, so rule them out before scanning the decorations.
    if !below_mask && line.origin.y >= mask.top() {
        return false;
    }
    if decoration_runs
        .iter()
        .any(|run| run.underline.is_some() || run.strikethrough.is_some())
    {
        return false;
    }
    if below_mask {
        return true;
    }
    let last_row_y = line.last_row_y();
    if last_row_y >= mask.top() {
        return false;
    }
    line.layout.runs.iter().all(|run| {
        last_row_y
            + text_system
                .bounding_box(run.font_id, line.layout.font_size)
                .size
                .height
            <= mask.top()
    })
}

/// Painting backgrounds walks every glyph and opens a layer, so callers skip it when there's
/// nothing to paint.
fn has_background(decoration_runs: &[DecorationRun]) -> bool {
    decoration_runs
        .iter()
        .any(|run| run.background_color.is_some())
}

#[derive(Default)]
struct GlyphMetrics {
    font_id: Option<FontId>,
    size: Size<Pixels>,
}

impl GlyphMetrics {
    fn size(&mut self, font_id: FontId, layout: &LineLayout, window: &Window) -> Size<Pixels> {
        if self.font_id != Some(font_id) {
            self.size = window
                .text_system()
                .bounding_box(font_id, layout.font_size)
                .size;
            self.font_id = Some(font_id);
        }
        self.size
    }

    fn decoration_start(&self, start: Pixels, end: Pixels) -> Pixels {
        if start != end {
            return start;
        }
        start - self.size.width.half()
    }
}

fn paint_line_background(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    window: &mut Window,
) -> Result<()> {
    window.paint_layer(|window| {
        let mut decorations = DecorationCursor::default();
        let line_height = line.line_height;
        let mut glyph_metrics = GlyphMetrics::default();
        for placed in line.rows() {
            let row_y = placed.origin.y;
            let mut active = 0..0;
            let mut current_background: Option<(Pixels, Hsla)> = None;
            for (font_id, glyphs) in placed.row.runs() {
                glyph_metrics.size(font_id, line.layout, window);
                for glyph in glyphs {
                    if active.contains(&glyph.index) {
                        continue;
                    }
                    let glyph_x = placed.glyph_x(glyph);
                    let mut finished_background = None;
                    let (range, style_run) = decorations.seek(decoration_runs, glyph.index);
                    active = range;

                    if let Some(style_run) = style_run {
                        if let Some((_, background_color)) = &mut current_background
                            && style_run.background_color.as_ref() != Some(background_color)
                        {
                            finished_background = current_background.take();
                        }
                        if let Some(run_background) = style_run.background_color {
                            current_background.get_or_insert((glyph_x, run_background));
                        }
                    } else {
                        finished_background = current_background.take();
                    }

                    if let Some((start, background_color)) = finished_background {
                        let start = glyph_metrics.decoration_start(start, glyph_x);
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(start, row_y),
                                size: size(glyph_x - start, line_height),
                            },
                            background_color,
                        ));
                    }
                }
            }

            if let Some((start, background_color)) = current_background {
                let end = placed.end_x();
                let start = glyph_metrics.decoration_start(start, end);
                window.paint_quad(fill(
                    Bounds {
                        origin: point(start, row_y),
                        size: size(end - start, line_height),
                    },
                    background_color,
                ));
            }
        }

        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, FontId, GlyphId, IntoElement, Render, ScaledPixels, Scene,
        ShapedGlyph, ShapedGlyphs, ShapedRun, Styled, TestAppContext, TextRun, Underline,
        WrapBoundary, canvas, font, hsla,
    };
    use proptest::prelude::{Strategy, any, prop};
    use std::rc::Rc;

    /// Helper: build a ShapedLine from glyph descriptors without the platform text system.
    /// Each glyph is described as (byte_index, x_position).
    fn make_shaped_line(
        text: &str,
        glyphs: &[(usize, f32)],
        width: f32,
        decorations: &[DecorationRun],
    ) -> ShapedLine {
        let shaped_glyphs = glyphs
            .iter()
            .map(|&(index, x)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(x), px(0.0)),
                index,
                is_emoji: false,
            })
            .collect();

        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(width),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![ShapedRun {
                    font_id: FontId(0),
                    glyphs: shaped_glyphs,
                }],
                len: text.len(),
            }),
            text: SharedString::new(text),
            decoration_runs: SmallVec::from(decorations.to_vec()),
        }
    }

    #[gpui::test]
    fn test_underline_handler_matches_default_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(hsla(0., 1., 0.5, 1.)),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                color: Some(hsla(0.5, 1., 0.5, 1.)),
                wavy: false,
                ..first_style
            };
            let fallback_style = UnderlineStyle {
                color: Some(black()),
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "aébcde",
                &[
                    decoration.clone(),
                    DecorationRun {
                        len: 2,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: None,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(UnderlineStyle {
                            color: None,
                            ..first_style
                        }),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                false,
                window,
            );
            assert_eq!(line.width(), px(48.));
            for origin_x in [-3.25, 0., 4.25] {
                for (align, align_width, offset) in [
                    (TextAlign::Left, None, 0.),
                    (TextAlign::Center, None, 0.),
                    (TextAlign::Right, None, 0.),
                    (TextAlign::Left, Some(px(96.)), 0.),
                    (TextAlign::Center, Some(px(96.)), 24.),
                    (TextAlign::Right, Some(px(96.)), 48.),
                ] {
                    let origin = point(px(origin_x), px(12.25));
                    let line_height = px(20.);
                    window.next_frame.scene.clear();
                    line.paint(origin, line_height, align, align_width, window, cx)
                        .unwrap();
                    let original = window.next_frame.scene.underlines.clone();
                    window.next_frame.scene.clear();
                    line.layout
                        .paint(
                            origin,
                            line_height,
                            align,
                            align_width,
                            &line.decoration_runs,
                            window,
                            cx,
                        )
                        .unwrap();
                    assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);

                    window.next_frame.scene.clear();
                    let mut strokes = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, window| {
                            strokes.push((range, origin, width, *style));
                            window.paint_underline(origin, width, style);
                        },
                    )
                    .unwrap();
                    let start = px(origin_x + offset);
                    let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                    assert_eq!(
                        strokes,
                        [
                            (0..3, point(start, y), px(16.), first_style),
                            (4..5, point(start + px(24.), y), px(8.), fallback_style),
                            (5..7, point(start + px(32.), y), px(16.), last_style),
                        ]
                    );
                    assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);

                    window.next_frame.scene.clear();
                    let mut captured = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, _| {
                            captured.push((range, origin, width, *style))
                        },
                    )
                    .unwrap();
                    assert_eq!(captured, strokes);
                    assert_eq!(window.next_frame.scene.underlines.len(), 0);
                }
            }
            for text in ["", "abc"] {
                let line = underline_test_line(text, &[], false, window);
                let mut calls = 0;
                line.paint_with_underline_handler(
                    point(px(4.), px(10.)),
                    px(20.),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                    |_, _, _, _, _| calls += 1,
                )
                .unwrap();
                assert_eq!(calls, 0);
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_reports_zero_advance_geometry(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                wavy: false,
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "ab",
                &[
                    decoration.clone(),
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                true,
                window,
            );
            let half_width = cx
                .text_system()
                .bounding_box(line.runs[0].font_id, line.font_size)
                .size
                .width
                / 2.;
            let origin = point(px(40.25), px(10.25));
            let line_height = px(20.);
            let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
            for (align, offset) in [
                (TextAlign::Left, 0.),
                (TextAlign::Center, 16.),
                (TextAlign::Right, 32.),
            ] {
                window.next_frame.scene.clear();
                line.paint(origin, line_height, align, Some(px(32.)), window, cx)
                    .unwrap();
                let original = window.next_frame.scene.underlines.clone();
                window.next_frame.scene.clear();
                let mut strokes = Vec::new();
                line.paint_with_underline_handler(
                    origin,
                    line_height,
                    align,
                    Some(px(32.)),
                    window,
                    cx,
                    |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let end = origin.x + px(offset);
                let start = point(end - half_width, y);
                let width = end - start.x;
                assert_eq!(
                    strokes,
                    [
                        (0..1, start, width, first_style),
                        (1..2, start, width, last_style),
                    ]
                );
                assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_matches_wrapped_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            for zero_advance in [false, true] {
                let line = underline_test_line(
                    "abcd",
                    &[DecorationRun {
                        len: 4,
                        color: black(),
                        background_color: None,
                        underline: Some(style),
                        strikethrough: None,
                    }],
                    zero_advance,
                    window,
                );
                let half_width = cx
                    .text_system()
                    .bounding_box(line.runs[0].font_id, line.font_size)
                    .size
                    .width
                    / 2.;
                let origin = point(px(40.25), px(10.25));
                let line_height = px(20.);
                let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                let wrapped = WrappedLine {
                    layout: Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout,
                        wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                            run_ix: 0,
                            glyph_ix: 2,
                        }]),
                        wrap_width: Some(px(16.)),
                    }),
                    text: line.text,
                    decoration_runs: line.decoration_runs.into_vec(),
                };
                window.next_frame.scene.clear();
                wrapped
                    .paint(origin, line_height, TextAlign::Left, None, window, cx)
                    .unwrap();
                let original = window.next_frame.scene.underlines.clone();
                window.next_frame.scene.clear();
                let mut strokes = Vec::new();
                paint_line(
                    wrapped
                        .placed(line_height, TextAlign::Left, px(16.))
                        .at(origin),
                    &wrapped.decoration_runs,
                    window,
                    &mut |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let (start, width) = if zero_advance {
                    let start = origin.x - half_width;
                    (start, origin.x - start)
                } else {
                    (origin.x, px(16.))
                };
                assert_eq!(
                    strokes,
                    [
                        (0..4, point(start, y), width, style),
                        (0..4, point(start, y + line_height), width, style),
                    ]
                );
                assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);
            }
        });
    }

    #[gpui::test]
    fn wrapped_paint_uses_fractional_row_origins(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, _| {
            let line = underline_test_line(
                "abcdefghijkl",
                &[DecorationRun {
                    len: 12,
                    color: black(),
                    background_color: None,
                    underline: Some(UnderlineStyle::default()),
                    strikethrough: None,
                }],
                false,
                window,
            );
            let wraps: Vec<_> = (1..12)
                .map(|glyph_ix| WrapBoundary {
                    run_ix: 0,
                    glyph_ix,
                })
                .collect();
            let origin = point(px(0.), px(10.25));
            let height = px(10.3);
            let offset = underline_y_offset(height, line.ascent, line.descent);
            let mut observed = Vec::new();
            paint_line(
                PlacedLine::new(&line.layout, &wraps, height, TextAlign::Left, line.width())
                    .at(origin),
                &line.decoration_runs,
                window,
                &mut |_, pos, _, _, _| observed.push(pos.y),
            )
            .unwrap();
            let expected: Vec<_> = (0usize..12)
                .map(|i| origin.y + height * i + offset)
                .collect();
            assert_eq!(observed, expected);
        });
    }

    #[gpui::test]
    fn test_aligned_wrapped_decorations(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let underline = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            let strikethrough = StrikethroughStyle {
                thickness: px(1.),
                color: Some(black()),
            };
            let origin = point(px(40.25), px(10.25));
            let line_height = px(20.);
            for decorated_len in [3, 5] {
                let line = underline_test_line(
                    "abcde",
                    &[DecorationRun {
                        len: decorated_len,
                        color: black(),
                        background_color: Some(black()),
                        underline: Some(underline),
                        strikethrough: Some(strikethrough),
                    }],
                    false,
                    window,
                );
                let underline_y = underline_y_offset(line_height, line.ascent, line.descent);
                let baseline_y = (line_height - line.ascent - line.descent) / 2. + line.ascent;
                let strikethrough_y = (line.ascent * 0.5 + baseline_y) * 0.5;
                let wrapped = WrappedLine {
                    layout: Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout,
                        wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                            run_ix: 0,
                            glyph_ix: 3,
                        }]),
                        wrap_width: Some(px(32.)),
                    }),
                    text: line.text,
                    decoration_runs: line.decoration_runs.into_vec(),
                };
                for (align, offsets) in [
                    (TextAlign::Center, [px(4.), px(8.)]),
                    (TextAlign::Right, [px(8.), px(16.)]),
                ] {
                    window.next_frame.scene.clear();
                    wrapped
                        .paint_background(origin, line_height, align, None, window, cx)
                        .unwrap();
                    wrapped
                        .paint(origin, line_height, align, None, window, cx)
                        .unwrap();
                    let backgrounds = window.next_frame.scene.quads.clone();
                    let strokes = window.next_frame.scene.underlines.clone();

                    window.next_frame.scene.clear();
                    let row_count = if decorated_len == 3 { 1 } else { 2 };
                    for row in 0..row_count {
                        let x = origin.x + offsets[row];
                        let y = origin.y + line_height * row as f32;
                        let width = [px(24.), px(16.)][row];
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(x, y),
                                size: size(width, line_height),
                            },
                            black(),
                        ));
                        window.paint_underline(point(x, y + underline_y), width, &underline);
                        window.paint_strikethrough(
                            point(x, y + strikethrough_y),
                            width,
                            &strikethrough,
                        );
                    }
                    let scene = &window.next_frame.scene;
                    assert_eq!(backgrounds.len(), scene.quads.len());
                    for (actual, expected) in backgrounds.iter().zip(&scene.quads) {
                        assert_eq!(actual.bounds, expected.bounds, "{align:?}, {decorated_len}");
                    }
                    assert_eq!(strokes.len(), scene.underlines.len());
                    for (actual, expected) in strokes.iter().zip(&scene.underlines) {
                        assert_eq!(actual.bounds, expected.bounds, "{align:?}, {decorated_len}");
                        assert_eq!(actual.wavy, expected.wavy);
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn reordered_decorations_follow_source_clusters(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let line = make_shaped_line(
                "אב",
                &[(2, 0.), (0, 10.)],
                20.,
                &[
                    DecorationRun {
                        len: 2,
                        color: black(),
                        background_color: Some(black()),
                        underline: Some(UnderlineStyle::default()),
                        strikethrough: None,
                    },
                    DecorationRun {
                        len: 2,
                        color: black(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    },
                ],
            );
            window.next_frame.scene.clear();
            let origin = point(px(4.), px(4.));
            line.paint_background(origin, px(20.), TextAlign::Left, None, window, cx)
                .unwrap();
            let mut segments = Vec::new();
            paint_line(
                line.layout
                    .placement(origin, px(20.), TextAlign::Left, None),
                &line.decoration_runs,
                window,
                &mut |range, pos, width, _, _| {
                    segments.push((range, pos.x, width));
                },
            )
            .unwrap();
            assert_eq!(segments, [(0..2, px(14.), px(10.))]);
            assert_eq!(window.next_frame.scene.quads.len(), 1);
        });
    }

    #[test]
    fn test_split_at_invariants() {
        // Split "abcdef" at every possible byte index and verify structural invariants.
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[],
        );

        for i in 0..=6 {
            let (left, right) = line.split_at(i);

            assert_eq!(
                left.width() + right.width(),
                line.width(),
                "widths must sum at split={i}"
            );
            assert_eq!(
                left.len() + right.len(),
                line.len(),
                "lengths must sum at split={i}"
            );
            assert_eq!(
                format!("{}{}", left.text.as_ref(), right.text.as_ref()),
                "abcdef",
                "text must concatenate at split={i}"
            );
            assert_eq!(left.font_size, line.font_size, "font_size at split={i}");
            assert_eq!(right.ascent, line.ascent, "ascent at split={i}");
            assert_eq!(right.descent, line.descent, "descent at split={i}");
        }

        // Edge: split at 0 produces no left runs, full content on right
        let (left, right) = line.split_at(0);
        assert_eq!(left.runs.len(), 0);
        assert_eq!(right.runs[0].glyphs.len(), 6);

        // Edge: split at end produces full content on left, no right runs
        let (left, right) = line.split_at(6);
        assert_eq!(left.runs[0].glyphs.len(), 6);
        assert_eq!(right.runs.len(), 0);
    }

    #[test]
    fn test_split_at_glyph_rebasing() {
        // Two font runs (simulating a font fallback boundary at byte 3):
        //   run A (FontId 0): glyphs at bytes 0,1,2  positions 0,10,20
        //   run B (FontId 1): glyphs at bytes 3,4,5  positions 30,40,50
        // Successive splits simulate the incremental splitting done during wrap.
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(60.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(0),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(0.0), px(0.0)),
                                index: 0,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(10.0), px(0.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(20.0), px(0.0)),
                                index: 2,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(1),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(30.0), px(0.0)),
                                index: 3,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(40.0), px(0.0)),
                                index: 4,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(50.0), px(0.0)),
                                index: 5,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 6,
            }),
            text: "abcdef".into(),
            decoration_runs: SmallVec::new(),
        };

        // First split at byte 2 — mid-run in run A
        let (first, remainder) = line.split_at(2);
        assert_eq!(first.text.as_ref(), "ab");
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].font_id, FontId(0));

        // Remainder "cdef" should have two runs: tail of A (1 glyph) + all of B (3 glyphs)
        assert_eq!(remainder.text.as_ref(), "cdef");
        assert_eq!(remainder.runs.len(), 2);
        assert_eq!(remainder.runs[0].font_id, FontId(0));
        assert_eq!(remainder.runs[0].glyphs.len(), 1);
        assert_eq!(remainder.runs[0].glyphs[0].index, 0);
        assert_eq!(remainder.runs[0].glyphs[0].position.x, px(0.0));
        assert_eq!(remainder.runs[1].font_id, FontId(1));
        assert_eq!(remainder.runs[1].glyphs[0].index, 1);
        assert_eq!(remainder.runs[1].glyphs[0].position.x, px(10.0));

        // Second split at byte 2 within remainder — crosses the run boundary
        let (second, final_part) = remainder.split_at(2);
        assert_eq!(second.text.as_ref(), "cd");
        assert_eq!(final_part.text.as_ref(), "ef");
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(final_part.runs[0].glyphs[0].position.x, px(0.0));

        // Widths must sum across all three pieces
        assert_eq!(
            first.width() + second.width() + final_part.width(),
            line.width()
        );
    }

    #[test]
    fn test_split_at_decorations() {
        // Three decoration runs: red [0..2), green [2..5), blue [5..6).
        // Split at byte 3 — red goes entirely left, green straddles, blue goes entirely right.
        let red = Hsla {
            h: 0.0,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let green = Hsla {
            h: 0.3,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let blue = Hsla {
            h: 0.6,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };

        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[
                DecorationRun {
                    len: 2,
                    color: red,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 3,
                    color: green,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 1,
                    color: blue,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
            ],
        );

        let (left, right) = line.split_at(3);

        // Left: red(2) + green(1) — green straddled, left portion has len 1
        assert_eq!(left.decoration_runs.len(), 2);
        assert_eq!(left.decoration_runs[0].len, 2);
        assert_eq!(left.decoration_runs[0].color, red);
        assert_eq!(left.decoration_runs[1].len, 1);
        assert_eq!(left.decoration_runs[1].color, green);

        // Right: green(2) + blue(1) — green straddled, right portion has len 2
        assert_eq!(right.decoration_runs.len(), 2);
        assert_eq!(right.decoration_runs[0].len, 2);
        assert_eq!(right.decoration_runs[0].color, green);
        assert_eq!(right.decoration_runs[1].len, 1);
        assert_eq!(right.decoration_runs[1].color, blue);
    }

    struct UnderlineHandlerTestView(Rc<dyn Fn(&mut Window, &mut App)>);

    impl Render for UnderlineHandlerTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let paint = self.0.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    window.with_element_opacity(Some(0.5), |window| paint(window, cx));
                },
            )
            .size_full()
        }
    }

    fn test_underline_handler_at_scales(
        cx: &mut TestAppContext,
        paint: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let window = cx.add_window(move |_, _| UnderlineHandlerTestView(Rc::new(paint)));
        for scale in [1., 1.25, 1.5, 2., 3.] {
            cx.simulate_window_scale_factor_change(window.into(), scale);
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
    }

    fn underline_test_line(
        text: &str,
        decorations: &[DecorationRun],
        zero_advance: bool,
        window: &Window,
    ) -> ShapedLine {
        let mut line = window.text_system().shape_line(
            SharedString::new(text),
            px(16.),
            &[TextRun {
                len: text.len(),
                font: font("Lilex"),
                color: black(),
                ..TextRun::default()
            }],
            None,
        );
        line.decoration_runs = SmallVec::from(decorations.to_vec());
        with_glyph_advance(line, if zero_advance { px(0.) } else { px(8.) })
    }

    fn with_glyph_advance(mut line: ShapedLine, advance: Pixels) -> ShapedLine {
        let layout = &line.layout;
        let mut runs = layout.runs.clone();
        // Multiplied, not summed, like the shaper positions glyphs exactly.
        let mut glyph_count = 0;
        for position in runs.iter_mut().flat_map(|run| run.glyphs.positions_mut()) {
            position.x = advance * glyph_count as f32;
            glyph_count += 1;
        }
        let width = advance * glyph_count as f32;
        line.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs,
            len: layout.len,
        });
        line
    }

    fn assert_underline_primitives_eq(actual: &[Underline], expected: &[Underline]) {
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(actual.bounds, expected.bounds);
            assert_eq!(actual.content_mask, expected.content_mask);
            assert_eq!(actual.color, expected.color);
            assert_eq!(actual.thickness, expected.thickness);
            assert_eq!(actual.wavy, expected.wavy);
            assert_eq!(actual.order, expected.order);
            assert_eq!(actual.wave_thickness, expected.wave_thickness);
        }
    }

    #[gpui::test]
    fn test_underline_stays_on_its_glyph_on_long_lines(cx: &mut TestAppContext) {
        const GLYPHS: usize = 20_000;
        let advance = px(8.1);
        // Scrolled far right, where an f32 steps by 1/64 px: summing the glyph steps drifts.
        let origin = point(px(100_000.), px(0.));
        test_underline_handler_at_scales(cx, move |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: false,
            };
            let plain = DecorationRun {
                len: GLYPHS as u32 - 1,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let underlined = DecorationRun {
                len: 1,
                underline: Some(style),
                ..plain
            };
            let line =
                underline_test_line(&"a".repeat(GLYPHS), &[plain, underlined], false, window);
            let line = with_glyph_advance(line, advance);
            let last_glyph_x = line.layout.runs[0].glyphs[GLYPHS - 1].position.x;

            let mut underline_x = None;
            line.paint_with_underline_handler(
                origin,
                px(20.),
                TextAlign::Left,
                None,
                window,
                cx,
                |_, start, _, _, _| underline_x = Some(start.x),
            )
            .unwrap();

            assert_eq!(underline_x, Some(origin.x + last_glyph_x));
        });
    }

    fn test_glyph_scenes(cx: &TestAppContext, paint: impl Fn(&mut Window, &mut App) + 'static) {
        let mut cx = TestAppContext::build_with_text_system(
            cx.dispatcher.clone(),
            None,
            Arc::new(crate::text_system::font_resolution_tests::CountingTextSystem::new(1)),
        );
        test_underline_handler_at_scales(&mut cx, paint);
        cx.quit();
    }

    fn decoration_columns(scene: &Scene) -> Vec<(i32, i32, ScaledPixels, Hsla, Option<bool>)> {
        let backgrounds = scene
            .quads
            .iter()
            .map(|quad| (quad.bounds, quad.background.solid, None));
        let strokes = scene
            .underlines
            .iter()
            .map(|stroke| (stroke.bounds, stroke.color, Some(stroke.wavy.as_bool())));
        let mut columns = Vec::new();
        for (bounds, color, wavy) in backgrounds.chain(strokes) {
            assert!(bounds.size.width.0 > 0. && bounds.size.height.0 > 0.);
            for x in bounds.left().0 as i32..bounds.right().0 as i32 {
                columns.push((x, bounds.top().0 as i32, bounds.size.height, color, wavy));
            }
        }
        columns.sort_unstable_by_key(|&(x, y, _, _, _)| (y, x));
        columns
    }

    #[derive(Debug)]
    struct StyledSpan {
        paint_order: u8,
        new_run: bool,
        style: DecorationRun,
    }

    fn styled_span() -> impl Strategy<Value = StyledSpan> {
        (any::<u8>(), any::<[bool; 5]>(), 1u32..=3).prop_map(
            |(paint_order, [new_run, tinted, background, underline, strike], length)| {
                let color = if tinted {
                    hsla(0.5, 1., 0.5, 1.)
                } else {
                    black()
                };
                StyledSpan {
                    paint_order,
                    new_run,
                    style: DecorationRun {
                        len: 2 * length,
                        color,
                        background_color: background.then_some(color),
                        underline: underline.then_some(UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: true,
                        }),
                        strikethrough: strike.then_some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(color),
                        }),
                    },
                }
            },
        )
    }

    #[gpui::property_test]
    fn decoration_coverage_matches_source_cells(
        cx: &mut TestAppContext,
        #[strategy = prop::collection::vec(styled_span(), 1..9)] spans: Vec<StyledSpan>,
        #[strategy = 1usize..9] columns: usize,
    ) {
        let cells: Vec<_> = spans
            .iter()
            .enumerate()
            .flat_map(|(i, span)| std::iter::repeat_n(i, span.style.len as usize / 2))
            .collect();
        let mut order: Vec<_> = (0..cells.len()).collect();
        order.sort_by_key(|&i| spans[cells[i]].paint_order);
        let mut layout = LineLayout {
            font_size: px(16.),
            ascent: px(12.),
            descent: px(4.),
            width: px(8.) * cells.len(),
            len: cells.len() * 2,
            runs: Vec::new(),
        };
        let mut wraps = SmallVec::new();
        for (i, &source) in order.iter().enumerate() {
            if i == 0 || spans[cells[source]].new_run {
                layout.runs.push(ShapedRun {
                    font_id: FontId(1),
                    glyphs: ShapedGlyphs::default(),
                });
            }
            if i > 0 && i % columns == 0 {
                wraps.push(WrapBoundary {
                    run_ix: layout.runs.len() - 1,
                    glyph_ix: layout.runs.last().unwrap().glyphs.len(),
                });
            }
            layout.runs.last_mut().unwrap().glyphs.push(ShapedGlyph {
                id: GlyphId(source as u32 + 1),
                index: 2 * source,
                position: point(px(8.) * i, px(0.)),
                is_emoji: false,
            });
        }
        let width = px(80.);
        let line = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: Arc::new(layout),
                wrap_boundaries: wraps,
                wrap_width: Some(width),
            }),
            text: "é".repeat(cells.len()).into(),
            decoration_runs: spans.into_iter().map(|span| span.style).collect(),
        };
        test_glyph_scenes(cx, move |window, cx| {
            let origin = point(px(8.), px(8.));
            let height = px(20.);
            for (align, fraction) in [
                (TextAlign::Left, 0.),
                (TextAlign::Center, 0.5),
                (TextAlign::Right, 1.),
            ] {
                window.next_frame.scene.clear();
                line.paint_background(origin, height, align, None, window, cx)
                    .unwrap();
                line.paint(origin, height, align, None, window, cx).unwrap();
                let actual = decoration_columns(&window.next_frame.scene);
                let sprites = window.next_frame.scene.monochrome_sprites.clone();
                assert_eq!(sprites.len(), cells.len());
                window.next_frame.scene.clear();
                for (row, chunk) in order.chunks(columns).enumerate() {
                    let left = origin.x + (width - px(8.) * chunk.len()) * fraction;
                    let y = origin.y + height * row;
                    for (col, &source) in chunk.iter().enumerate() {
                        let x = left + px(8.) * col;
                        let style = &line.decoration_runs[cells[source]];
                        if let Some(color) = style.background_color {
                            window.paint_quad(fill(
                                Bounds::new(point(x, y), size(px(8.), height)),
                                color,
                            ));
                        }
                        if let Some(underline) = style.underline {
                            window.paint_underline(
                                point(x, y + underline_y_offset(height, px(12.), px(4.))),
                                px(8.),
                                &UnderlineStyle {
                                    color: Some(style.color),
                                    ..underline
                                },
                            );
                        }
                        if let Some(strike) = style.strikethrough {
                            window.paint_strikethrough(point(x, y + px(10.)), px(8.), &strike);
                        }
                        window
                            .paint_glyph(
                                point(x, y + px(14.)),
                                FontId(1),
                                GlyphId(source as u32 + 1),
                                px(16.),
                                style.color,
                            )
                            .unwrap();
                    }
                }
                let scene = &window.next_frame.scene;
                assert_eq!(actual, decoration_columns(scene), "{align:?}");
                assert_eq!(sprites.len(), scene.monochrome_sprites.len());
                for (actual, expected) in sprites.iter().zip(&scene.monochrome_sprites) {
                    assert_eq!(
                        (actual.bounds, actual.color, actual.tile),
                        (expected.bounds, expected.color, expected.tile)
                    );
                }
            }
        });
    }

    #[gpui::property_test]
    fn row_culling_preserves_masked_sprites(
        cx: &mut TestAppContext,
        #[strategy = 2usize..10] rows: usize,
        #[strategy = 1usize..6] columns: usize,
        #[strategy = 100u16..250] tenths: u16,
        #[strategy = -5i8..=5] offset: i8,
    ) {
        check_row_culling(
            cx,
            rows,
            columns,
            px(f32::from(tenths) / 10.),
            px(f32::from(offset)),
            Vec::new(),
        );
    }

    #[gpui::test]
    fn test_lines_outside_the_content_mask_paint_the_same_glyphs(cx: &mut TestAppContext) {
        let origins: Vec<_> = (-40..=40)
            .map(|step| px(100. + step as f32 * 1.75))
            .collect();
        check_row_culling(cx, 2, 3, px(20.), px(0.), origins);
    }

    fn check_row_culling(
        cx: &TestAppContext,
        rows: usize,
        columns: usize,
        height: Pixels,
        offset: Pixels,
        origins: Vec<Pixels>,
    ) {
        test_glyph_scenes(cx, move |window, _| {
            let len = rows * columns;
            let mut layout = LineLayout {
                font_size: px(16.),
                ascent: px(12.),
                descent: px(4.),
                width: px(8.) * len,
                len,
                runs: Vec::new(),
            };
            let split = len / 2;
            for (range, font_id) in [(0..split, FontId(500)), (split..len, FontId(1))] {
                layout.runs.push(ShapedRun {
                    font_id,
                    glyphs: range
                        .map(|index| ShapedGlyph {
                            id: GlyphId(index as u32 + 1),
                            index,
                            is_emoji: false,
                            position: point(px(8.) * index, offset),
                        })
                        .collect(),
                });
            }
            let wraps: Vec<_> = (1..rows)
                .map(|i| {
                    let start = i * columns;
                    let run_ix = usize::from(start >= split);
                    WrapBoundary {
                        run_ix,
                        glyph_ix: start - run_ix * split,
                    }
                })
                .collect();
            let plain = DecorationRun {
                len: layout.len as u32,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            // A strikethrough turns culling off without changing which glyphs are painted.
            let struck = DecorationRun {
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(black()),
                }),
                ..plain.clone()
            };
            let bounds = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(30.)));
            window.with_content_mask(Some(crate::ContentMask { bounds }), |window| {
                let mask = window.content_mask().bounds;
                let last_glyph = window
                    .text_system()
                    .bounding_box(FontId(1), layout.font_size)
                    .size;
                let last = height * (rows - 1);
                let placed =
                    PlacedLine::new(&layout, &wraps, height, TextAlign::Left, layout.width);
                let culled = |y, window: &Window| {
                    is_outside_content_mask(
                        placed.at(point(px(4.), y)),
                        std::slice::from_ref(&plain),
                        &mask,
                        window.text_system(),
                    )
                };
                let paint = |y, style, window: &mut Window| {
                    window.next_frame.scene.clear();
                    paint_line(
                        placed.at(point(px(4.), y)),
                        std::slice::from_ref(style),
                        window,
                        &mut |_, _, _, _, _| {},
                    )
                    .unwrap();
                    window
                        .next_frame
                        .scene
                        .monochrome_sprites
                        .iter()
                        .map(|glyph| (glyph.bounds, glyph.tile, glyph.color, glyph.content_mask))
                        .collect::<Vec<_>>()
                };
                for y in [
                    mask.top() - last - last_glyph.height - px(1.),
                    mask.bottom() + px(1.),
                ] {
                    assert!(culled(y, window));
                    assert!(paint(y, &plain, window).is_empty());
                    assert_eq!(
                        window.next_frame.scene.len(),
                        0,
                        "culled line must not open a paint layer"
                    );
                }
                let edges = [
                    mask.top() - last - last_glyph.height,
                    mask.top() - last - last_glyph.height.half(),
                    mask.top() - last,
                    mask.top(),
                    mask.bottom(),
                ];
                let mut visible = false;
                for y in edges
                    .into_iter()
                    .flat_map(|edge| [px(edge.0.next_down()), edge, px(edge.0.next_up())])
                    .chain(origins.iter().copied())
                {
                    let last_bounds = Bounds::new(point(px(4.), y + last), last_glyph);
                    if last_bounds.intersects(&mask) {
                        assert!(!culled(y, window), "last row intersects at {y:?}");
                    }
                    let actual = paint(y, &plain, window);
                    let expected = paint(y, &struck, window);
                    assert_eq!(actual, expected, "y={y:?}");
                    visible |= !expected.is_empty();
                }
                assert!(visible);
            });
        });
    }

    #[test]
    fn test_cursor_preserves_shaping_metadata_across_runs() {
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(50.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(3),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(11),
                                position: point(px(0.0), px(1.0)),
                                index: 0,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(12),
                                position: point(px(17.0), px(1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(13),
                                position: point(px(19.0), px(-1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(8),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(21),
                                position: point(px(25.0), px(1.0)),
                                index: 5,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(22),
                                position: point(px(41.0), px(1.0)),
                                index: 7,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 10,
            }),
            text: "a😀bcdef".into(),
            decoration_runs: SmallVec::new(),
        };
        let mut cursor = line.cursor();
        let first = cursor.take_until(5);
        assert_eq!(first.text.as_ref(), "a😀");
        assert_eq!(first.runs[0].font_id, FontId(3));
        assert_eq!(first.runs[0].glyphs[0].id, GlyphId(11));
        assert!(first.runs[0].glyphs[0].is_emoji);
        assert_eq!(first.runs[0].glyphs[1].index, 1);
        assert_eq!(first.runs[0].glyphs[1].position, point(px(17.0), px(1.0)));
        assert_eq!(first.runs[0].glyphs.len(), 3);
        assert_eq!(first.runs[0].glyphs[2].index, 1);
        assert_eq!(first.runs[0].glyphs[2].position, point(px(19.0), px(-1.0)));
        assert_eq!(cursor.x_offset(), px(25.0));

        let second = cursor.take_until(7);
        assert_eq!(second.text.as_ref(), "bc");
        assert_eq!(second.runs[0].font_id, FontId(8));
        assert_eq!(second.runs[0].glyphs[0].id, GlyphId(21));
        assert_eq!(second.runs[0].glyphs[0].index, 0);
        assert_eq!(second.runs[0].glyphs[0].position, point(px(0.0), px(1.0)));
        assert_eq!(cursor.x_offset(), px(41.0));

        let final_part = cursor.take_until(10);
        assert_eq!(final_part.text.as_ref(), "def");
        assert_eq!(final_part.runs[0].font_id, FontId(8));
        assert_eq!(final_part.runs[0].glyphs[0].id, GlyphId(22));
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(
            final_part.runs[0].glyphs[0].position,
            point(px(0.0), px(1.0))
        );
    }

    #[test]
    fn test_split_at_descending_glyph_indices() {
        // A right-to-left run is shaped in visual order, so its byte indices descend.
        let line = make_shaped_line(
            "abcdef",
            &[
                (5, 0.0),
                (4, 10.0),
                (3, 20.0),
                (2, 30.0),
                (1, 40.0),
                (0, 50.0),
            ],
            60.0,
            &[],
        );

        for split in 0..=6 {
            let (left, right) = line.split_at(split);

            let left_indices: Vec<usize> = left
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();
            let right_indices: Vec<usize> = right
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();

            assert!(
                left_indices.iter().all(|index| *index < split),
                "left glyphs must precede split={split}: {left_indices:?}"
            );
            assert!(
                right_indices.iter().all(|index| *index < 6 - split),
                "right glyphs must be rebased below {} at split={split}: {right_indices:?}",
                6 - split
            );
            assert_eq!(
                left_indices.len() + right_indices.len(),
                6,
                "every glyph must land in exactly one half at split={split}"
            );
            assert_eq!(left.width() + right.width(), line.width());
        }
    }

    #[test]
    fn test_cursor_preserves_existing_visual_order_splitting() {
        let line = make_shaped_line("abc", &[(0, 0.0), (2, 10.0), (1, 20.0)], 30.0, &[]);
        let mut cursor = line.cursor();
        let mut remainder = line.clone();
        let mut previous_boundary = 0;
        for boundary in [0, 1, 2, 3] {
            let (expected, rest) = remainder.split_at(boundary - previous_boundary);
            let actual = cursor.take_until(boundary);
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.width(), expected.width());
            assert_eq!(actual.runs.len(), expected.runs.len());
            for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                assert_eq!(actual.font_id, expected.font_id);
                assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                    assert_eq!(actual.id, expected.id);
                    assert_eq!(actual.index, expected.index);
                    assert_eq!(actual.position, expected.position);
                }
            }
            assert_eq!(cursor.x_offset(), line.x_for_index(boundary));
            remainder = rest;
            previous_boundary = boundary;
        }
    }

    #[test]
    fn test_cursor_partitions_one_decoration_across_three_chunks() {
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[DecorationRun {
                len: 6,
                color: Hsla {
                    h: 0.2,
                    s: 0.4,
                    l: 0.6,
                    a: 1.0,
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
        );
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(2).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(4).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(6).decoration_runs[0].len, 2);
    }

    #[test]
    fn test_cursor_matches_successive_splits_at_ordered_boundaries() {
        let decorations: Vec<_> = [2, 0, 3, 1]
            .into_iter()
            .map(|len| DecorationRun {
                len,
                color: Hsla {
                    h: len as f32 / 10.0,
                    s: 0.5,
                    l: 0.5,
                    a: 1.0,
                },
                background_color: Some(black()),
                underline: None,
                strikethrough: None,
            })
            .collect();
        let line = make_shaped_line(
            "abcdef",
            &[(0, 5.0), (0, 5.0), (2, 15.0), (4, 25.0), (5, 35.0)],
            45.0,
            &decorations,
        );
        for first in 0..=line.len() {
            for second in first..=line.len() {
                let mut cursor = line.cursor();
                let mut remainder = line.clone();
                let mut previous_boundary = 0;
                let mut total_width = px(0.0);
                let mut text = String::new();
                for boundary in [first, second, line.len(), line.len()] {
                    let (expected, rest) = remainder.split_at(boundary - previous_boundary);
                    let actual = cursor.take_until(boundary);
                    assert_eq!(actual.text, expected.text);
                    assert_eq!(actual.len(), expected.len());
                    assert_eq!(actual.width(), expected.width());
                    assert_eq!(actual.runs.len(), expected.runs.len());
                    for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                        assert_eq!(actual.font_id, expected.font_id);
                        assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                        for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                            assert_eq!(actual.id, expected.id);
                            assert_eq!(actual.index, expected.index);
                            assert_eq!(actual.position, expected.position);
                        }
                    }
                    assert_eq!(actual.decoration_runs.len(), expected.decoration_runs.len());
                    for (actual, expected) in
                        actual.decoration_runs.iter().zip(&expected.decoration_runs)
                    {
                        assert_eq!(actual.len, expected.len);
                        assert_eq!(actual.color, expected.color);
                        assert_eq!(actual.background_color, expected.background_color);
                    }
                    total_width += actual.width();
                    text.push_str(&actual.text);
                    remainder = rest;
                    previous_boundary = boundary;
                }
                assert_eq!(total_width, line.width());
                assert_eq!(text, line.text.as_ref());
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn cursor_matches_compacted_source_spans(
            clusters in proptest::collection::vec((0u8..16, 1u8..16, 1usize..4), 1..20),
            cuts in proptest::collection::vec(proptest::prelude::any::<proptest::sample::Index>(), 2..7),
        ) {
            let text = "é".repeat(clusters.len());
            let mut order: Vec<_> = (0..clusters.len()).collect();
            order.sort_by_key(|&i| clusters[i].0);
            let mut x = 0.;
            let mut glyphs = Vec::new();
            for &i in &order {
                let (_, advance, count) = clusters[i];
                glyphs.extend(std::iter::repeat_n((2 * i, x), count));
                x += f32::from(advance);
            }
            let line = make_shaped_line(&text, &glyphs, x, &[]);
            let mut cursor = line.cursor();
            let mut ends: Vec<_> = cuts.iter().map(|cut| cut.index(clusters.len() + 1)).collect();
            ends.sort_unstable();
            ends.push(clusters.len());
            let mut start = 0;
            for end in ends {
                let piece = cursor.take_until(2 * end);
                let mut expected = Vec::new();
                let mut width = Pixels::ZERO;
                for &i in &order {
                    if (start..end).contains(&i) {
                        let (_, advance, count) = clusters[i];
                        expected.extend(std::iter::repeat_n((2 * (i - start), width), count));
                        width += px(f32::from(advance));
                    }
                }
                let actual: Vec<_> = piece.runs.iter().flat_map(|run| &run.glyphs)
                    .map(|glyph| (glyph.index, glyph.position.x)).collect();
                proptest::prop_assert_eq!(piece.text.as_ref(), &text[2 * start..2 * end]);
                proptest::prop_assert_eq!(piece.width(), width);
                proptest::prop_assert_eq!(actual, expected);
                start = end;
            }
        }
    }

    #[test]
    fn test_cursor_empty_chunks_and_repeated_boundaries() {
        let line = make_shaped_line("ab", &[(0, 5.0), (1, 15.0)], 20.0, &[]);
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(1).text.as_ref(), "a");
        assert_eq!(cursor.take_until(2).text.as_ref(), "b");
        assert_eq!(cursor.take_until(2).text.as_ref(), "");
        let empty = make_shaped_line("", &[], 0.0, &[]);
        let piece = empty.cursor().take_until(0);
        assert!(piece.text.is_empty());
        assert!(piece.runs.is_empty());
        assert_eq!(piece.width(), px(0.0));
    }

    #[test]
    fn test_cursor_rejects_invalid_boundaries() {
        let line = make_shaped_line("é", &[(0, 0.0)], 10.0, &[]);
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(1);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        cursor.take_until(2);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(0);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(3);
            }))
            .is_err()
        );
    }
}
