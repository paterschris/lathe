//! Terminal screens and scrollback as styled lines for phones.

use super::*;

/// Turns terminal cells into a line of text and its styled spans, in the
/// colors Lathe's terminal draws them with, collecting the distinct styles.
pub(crate) struct Styler<'a> {
    /// Lathe's mapping from a terminal color to a theme color.
    color: &'a dyn Fn(&Color) -> Hsla,
    minimum_contrast: f32,
    foreground: String,
    pub(crate) styles: Vec<TerminalStyle>,
    index: HashMap<TerminalStyle, u32>,
}

impl<'a> Styler<'a> {
    pub(crate) fn new(color: &'a dyn Fn(&Color) -> Hsla, minimum_contrast: f32) -> Self {
        let foreground = hex(color(&Color::Named(NamedColor::Foreground)));
        Self {
            color,
            minimum_contrast,
            foreground,
            styles: Vec::new(),
            index: HashMap::default(),
        }
    }

    pub(crate) fn colors(&self) -> TerminalColors {
        TerminalColors {
            foreground: self.foreground.clone(),
            background: hex((self.color)(&Color::Named(NamedColor::Background))),
        }
    }

    /// The style of one cell, as `TerminalElement::cell_style` draws it.
    /// `None` for the terminal's defaults. Without `text_color` the cell's
    /// text color is left out, as a space shows none.
    fn style_of(&self, cell: &Cell, text_color: bool) -> Option<TerminalStyle> {
        let mut fg = cell.foreground();
        let mut bg = cell.background();
        if cell.is_inverse() {
            std::mem::swap(&mut fg, &mut bg);
        }
        let bg_color = (self.color)(&bg);
        let mut fg_color = (self.color)(&fg);
        if !is_app_chosen_exact_color(fg) {
            fg_color = ensure_minimum_contrast(fg_color, bg_color, self.minimum_contrast);
        }
        if cell.is_dim() {
            fg_color.a *= 0.7;
        }
        let fg = hex(fg_color);
        let style = TerminalStyle {
            fg: (text_color && fg != self.foreground).then_some(fg),
            bg: (!is_default_background_color(bg)).then(|| hex(bg_color)),
            bold: cell.is_bold(),
            italic: cell.is_italic(),
            underline: cell.has_underline(),
            strikethrough: cell.has_strikeout(),
        };
        (style != TerminalStyle::default()).then_some(style)
    }

    /// One row as text, trailing spaces trimmed and wide characters once, and
    /// its spans as flat `[start, length, style]` triples in characters.
    pub(crate) fn row<'c>(
        &mut self,
        cells: impl IntoIterator<Item = &'c Cell>,
    ) -> (String, Vec<u32>) {
        let mut text = String::new();
        let mut spans: Vec<u32> = Vec::new();
        let mut at = 0u32;
        for cell in cells {
            // The second column of a wide character is a spacer; keeping it
            // would split "你好" into "你 好".
            if cell.is_wide_char_spacer() {
                continue;
            }
            text.push(cell.character());
            let mut width = 1;
            if let Some(zerowidth) = cell.zerowidth() {
                text.extend(zerowidth);
                width += zerowidth.len() as u32;
            }
            // A space continues the run before it if it would look the same
            // there; otherwise its text color doesn't matter.
            let full = self.style_of(cell, true);
            let continues = |spans: &[u32], styles: &[TerminalStyle]| match spans {
                [.., start, length, index] => {
                    start + length == at && Some(&styles[*index as usize]) == full.as_ref()
                }
                _ => false,
            };
            let style = if cell.character() == ' ' && !continues(&spans, &self.styles) {
                self.style_of(cell, false)
            } else {
                full
            };
            if let Some(style) = style {
                let index = self.intern(style);
                match spans.len() {
                    len if len >= 3
                        && spans[len - 1] == index
                        && spans[len - 3] + spans[len - 2] == at =>
                    {
                        spans[len - 2] += width;
                    }
                    _ => spans.extend([at, width, index]),
                }
            }
            at += width;
        }
        let trimmed = text.trim_end().chars().count() as u32;
        text.truncate(text.trim_end().len());
        let mut kept = Vec::with_capacity(spans.len());
        for span in spans.chunks(3) {
            let end = (span[0] + span[1]).min(trimmed);
            if end > span[0] {
                kept.extend([span[0], end - span[0], span[2]]);
            }
        }
        (text, kept)
    }

    fn intern(&mut self, style: TerminalStyle) -> u32 {
        if let Some(index) = self.index.get(&style) {
            return *index;
        }
        let index = self.styles.len() as u32;
        self.styles.push(style.clone());
        self.index.insert(style, index);
        index
    }
}

fn hex(color: Hsla) -> String {
    let rgba = Rgba::from(color);
    let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    let mut out = format!(
        "#{:02x}{:02x}{:02x}",
        byte(rgba.r),
        byte(rgba.g),
        byte(rgba.b)
    );
    if rgba.a < 0.995 {
        out.push_str(&format!("{:02x}", byte(rgba.a)));
    }
    out
}

/// The visible screen: one line per row, with its styled spans when a
/// `styler` is given.
pub(crate) fn screen(
    terminal_id: &str,
    seq: u64,
    terminal: &Terminal,
    styler: Option<&mut Styler>,
) -> DesktopMessage {
    // Read live: a terminal that isn't on screen never refreshes `last_content`.
    let content = terminal.current_content();
    let rows = content.screen_lines;
    let columns = content.columns;
    let offset = content.display_offset as i32;
    let blank = Cell::default();
    let mut grid: Vec<Vec<&Cell>> = vec![vec![&blank; columns]; rows];
    for cell in &content.cells {
        let row = cell.point.line + offset;
        let column = cell.point.column;
        if row < 0 || row as usize >= rows || column >= columns {
            continue;
        }
        grid[row as usize][column] = cell;
    }
    let mut own = Styler::new(&|_| Hsla::default(), 0.);
    let styled = styler.is_some();
    let styler = styler.unwrap_or(&mut own);
    let (lines, spans): (Vec<String>, Vec<Vec<u32>>) =
        grid.into_iter().map(|row| styler.row(row)).unzip();
    let line_styles = (styled && spans.iter().any(|spans| !spans.is_empty())).then_some(spans);
    let cursor_row = content.cursor.point.line + offset;
    let cursor = (content.cursor.shape != CursorShape::Hidden
        && cursor_row >= 0
        && (cursor_row as usize) < rows)
        .then(|| TerminalCursor {
            row: cursor_row as u16,
            column: content.cursor.point.column.min(columns.saturating_sub(1)) as u16,
        });
    DesktopMessage::TerminalScreen {
        terminal_id: terminal_id.to_string(),
        seq,
        columns: columns as u16,
        rows: rows as u16,
        lines,
        cursor,
        exited: terminal.pid().is_none(),
        scrollback: None,
        styles: Vec::new(),
        line_styles,
        scrollback_styles: None,
        colors: None,
    }
}

/// The scrollback, oldest first, within the line and byte limits, and its
/// spans. Rows are counted from the newest, so the limits drop the oldest.
pub(crate) fn scrollback(terminal: &Terminal, styler: &mut Styler) -> (Vec<String>, Vec<Vec<u32>>) {
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut bytes = 0;
    for row in terminal.scrollback_rows(MAX_SCROLLBACK_LINES) {
        let (text, row_spans) = styler.row(&row);
        // About what a triple costs in JSON.
        bytes += text.len() + 1 + row_spans.len() * 4;
        if bytes > MAX_SCROLLBACK_BYTES {
            break;
        }
        lines.push(text);
        spans.push(row_spans);
    }
    lines.reverse();
    spans.reverse();
    (lines, spans)
}
