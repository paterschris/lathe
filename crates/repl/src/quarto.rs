//! Quarto (`.qmd`) conventions that differ from plain Markdown.

use std::sync::Arc;

use language::{BufferSnapshot, File, Language};

/// Quarto writes this name by default and resolves it to the active environment's
/// interpreter, so it does not identify a particular kernel.
const DEFAULT_PYTHON_KERNEL: &str = "python3";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DeclaredKernel {
    pub name: String,
    pub language: Option<String>,
}

pub(crate) fn is_quarto(language: Option<&Arc<Language>>, file: Option<&Arc<dyn File>>) -> bool {
    language.is_some_and(|language| language.name() == "Quarto")
        || file.is_some_and(|file| file.path().extension() == Some("qmd"))
}

/// Whether the code starting at `content_row` belongs to a cell Quarto executes
/// (` ```{python} `), as opposed to a block it only displays (` ```python `).
pub(crate) fn is_executable_cell(buffer: &BufferSnapshot, content_row: u32) -> bool {
    // `{{python}}` is Quarto's escape for showing a cell's source, and `{.python}` is a
    // Pandoc class. Neither executes.
    fence_info(buffer, content_row).is_some_and(|info| {
        info.strip_prefix('{')
            .is_some_and(|info| info.starts_with(|c: char| c.is_ascii_alphabetic()))
    })
}

/// Whether `target_row` is part of a fenced block, counting the fences themselves.
pub(crate) fn is_in_fenced_block(buffer: &BufferSnapshot, target_row: u32) -> bool {
    let mut open_fence: Option<(char, usize)> = None;
    for row in 0..=target_row.min(buffer.max_point().row) {
        let line = line(buffer, row);
        let line = line.trim();
        let fence = line.chars().next().filter(|c| matches!(c, '`' | '~'));
        let Some(fence) = fence else {
            continue;
        };
        let info = line.trim_start_matches(fence);
        let length = line.len() - info.len();
        match open_fence {
            None if length >= 3 && !(fence == '`' && info.contains('`')) => {
                open_fence = Some((fence, length));
            }
            Some((open, open_length))
                if fence == open && length >= open_length && info.is_empty() =>
            {
                if row == target_row {
                    return true;
                }
                open_fence = None;
            }
            _ => {}
        }
    }
    open_fence.is_some()
}

/// The language written on the fence of the block whose content includes `content_row`,
/// whether or not the editor knows that language.
pub(crate) fn fence_language(buffer: &BufferSnapshot, content_row: u32) -> Option<String> {
    let info = fence_info(buffer, content_row)?;
    let language = info
        .strip_prefix('{')
        .unwrap_or(&info)
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+' | '#'))
        .collect::<String>()
        .to_lowercase();
    (!language.is_empty()).then_some(language)
}

fn fence_info(buffer: &BufferSnapshot, content_row: u32) -> Option<String> {
    // Some grammars report a block line by line, so the fence can be further up than the
    // row directly above.
    (0..content_row)
        .rev()
        .map(|row| line(buffer, row))
        .find_map(|line| {
            let line = line.trim_start();
            let fence = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
            let info = line.trim_start_matches(fence);
            (line.len() - info.len() >= 3).then(|| info.trim().to_string())
        })
}

/// The kernel named by the `jupyter` key in the document's front matter.
pub(crate) fn declared_kernel(buffer: &BufferSnapshot) -> Option<DeclaredKernel> {
    if line(buffer, 0).trim_end() != "---" {
        return None;
    }

    let mut front_matter = String::new();
    let mut is_closed = false;
    for row in 1..=buffer.max_point().row {
        let line = line(buffer, row);
        if matches!(line.trim_end(), "---" | "...") {
            is_closed = true;
            break;
        }
        front_matter.push_str(&line);
        front_matter.push('\n');
    }
    if !is_closed {
        return None;
    }

    // Front matter is routinely invalid while it is being edited.
    let front_matter: serde_yaml_ng::Value = serde_yaml_ng::from_str(&front_matter).ok()?;
    let jupyter = front_matter.get("jupyter")?;
    let declared = if let Some(name) = jupyter.as_str() {
        DeclaredKernel {
            name: name.to_string(),
            language: None,
        }
    } else {
        let kernelspec = jupyter.get("kernelspec")?;
        DeclaredKernel {
            name: kernelspec.get("name")?.as_str()?.to_string(),
            language: kernelspec
                .get("language")
                .and_then(|language| language.as_str())
                .map(ToString::to_string),
        }
    };
    (declared.name != DEFAULT_PYTHON_KERNEL).then_some(declared)
}

fn line(buffer: &BufferSnapshot, row: u32) -> String {
    let start = language::Point::new(row, 0);
    let end = language::Point::new(row, buffer.line_len(row));
    buffer.text_for_range(start..end).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{App, AppContext as _};
    use language::Buffer;

    fn snapshot(text: &str, cx: &mut App) -> BufferSnapshot {
        cx.new(|cx| Buffer::local(text, cx)).read(cx).snapshot()
    }

    #[gpui::test]
    fn test_executable_cells(cx: &mut App) {
        for (fence, expected) in [
            ("```{python}", true),
            ("```{r, echo=FALSE}", true),
            ("``` {python}", true),
            ("  ~~~{julia}", true),
            ("```python", false),
            ("```{.python}", false),
            ("```{{python}}", false),
            ("```", false),
        ] {
            let snapshot = snapshot(&format!("prose\n\n{fence}\none\ntwo\n```\n"), cx);
            assert_eq!(is_executable_cell(&snapshot, 3), expected, "{fence}");
            assert_eq!(is_executable_cell(&snapshot, 4), expected, "{fence}");
        }
        let snapshot = snapshot("```{python}\none\n```\nprose\n", cx);
        assert!(!is_executable_cell(&snapshot, 3));
    }

    #[gpui::test]
    fn test_fence_language(cx: &mut App) {
        for (fence, expected) in [
            ("```{r}", Some("r")),
            ("```{r, echo=FALSE}", Some("r")),
            ("```R", Some("r")),
            ("```julia title", Some("julia")),
            ("```{.r}", None),
            ("```", None),
        ] {
            let snapshot = snapshot(&format!("{fence}\none\n```\nprose\n"), cx);
            assert_eq!(fence_language(&snapshot, 1).as_deref(), expected, "{fence}");
            assert_eq!(fence_language(&snapshot, 3), None);
        }
    }

    #[gpui::test]
    fn test_is_in_fenced_block(cx: &mut App) {
        let snapshot = snapshot(
            "prose\n````{python}\n```\n````\nprose ```inline```\n```inline``` prose\n~~~\ncode",
            cx,
        );
        let rows = (0..=7)
            .map(|row| is_in_fenced_block(&snapshot, row))
            .collect::<Vec<_>>();
        assert_eq!(rows, [false, true, true, true, false, false, true, true]);
    }

    #[gpui::test]
    fn test_declared_kernel(cx: &mut App) {
        let mut declared = |text: &str| declared_kernel(&snapshot(text, cx));
        assert_eq!(
            declared("---\ntitle: A\njupyter: analysis\n---\n"),
            Some(DeclaredKernel {
                name: "analysis".into(),
                language: None
            })
        );
        assert_eq!(
            declared(
                "---\njupyter:\n  kernelspec:\n    name: ir\n    language: R\n    display_name: R\n---\n"
            ),
            Some(DeclaredKernel {
                name: "ir".into(),
                language: Some("R".into())
            })
        );
        assert_eq!(declared("---\njupyter: python3\n---\n"), None);
        assert_eq!(declared("---\ntitle: A\n---\n"), None);
        assert_eq!(declared("---\njupyter: analysis\n"), None);
        assert_eq!(declared("---\njupyter: [\n---\n"), None);
        assert_eq!(declared("prose\n"), None);
    }
}
