use super::*;
use gpui::TestAppContext;
use pretty_assertions::assert_eq;
use settings::SettingsStore;
use terminal::{
    TerminalBuilder,
    terminal_settings::{AlternateScroll, CursorShape as SettingsCursorShape},
};
use util::paths::PathStyle;

fn test_terminal(cx: &mut TestAppContext) -> Entity<Terminal> {
    cx.new(|cx| {
        TerminalBuilder::new_display_only(
            SettingsCursorShape::default(),
            AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            PathStyle::local(),
        )
        .subscribe(cx)
    })
}

fn render(terminal: &Entity<Terminal>, cx: &mut TestAppContext) -> DesktopMessage {
    terminal.read_with(cx, |terminal, _| screen("t1", 3, terminal, None))
}

/// A stand-in for the theme: red, green and blue for those, white text on black.
fn test_color(color: &Color) -> Hsla {
    match color {
        Color::Named(NamedColor::Red) => gpui::rgb(0xff0000).into(),
        Color::Named(NamedColor::Green) => gpui::rgb(0x00ff00).into(),
        Color::Named(NamedColor::Blue) => gpui::rgb(0x0000ff).into(),
        Color::Named(NamedColor::Background) => gpui::rgb(0x000000).into(),
        _ => gpui::rgb(0xffffff).into(),
    }
}

fn lines(message: &DesktopMessage) -> Vec<String> {
    let DesktopMessage::TerminalScreen { lines, .. } = message else {
        panic!()
    };
    lines
        .iter()
        .filter(|line| !line.is_empty())
        .cloned()
        .collect()
}

#[gpui::test]
fn renders_the_screen_as_text(cx: &mut TestAppContext) {
    let terminal = test_terminal(cx);
    // Written straight to the grid; nothing ever draws this terminal,
    // like a CLI thread in the background on the desk.
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"$ claude\r\nDo you want to proceed?\r\n\x1b[1m> 1. Yes\x1b[0m   \r\n  2. No\r\n\xe4\xbd\xa0\xe5\xa5\xbd ok", cx)
    });
    let message = render(&terminal, cx);
    assert_eq!(
        lines(&message),
        vec![
            "$ claude",
            "Do you want to proceed?",
            "> 1. Yes",
            "  2. No",
            "你好 ok"
        ]
    );
    let DesktopMessage::TerminalScreen {
        seq,
        rows,
        columns,
        cursor,
        terminal_id,
        ..
    } = &message
    else {
        panic!()
    };
    assert_eq!((terminal_id.as_str(), *seq), ("t1", 3));
    assert!(*rows > 0 && *columns > 0);
    // After `你好 ok`: two wide characters take four columns.
    assert_eq!(*cursor, Some(TerminalCursor { row: 4, column: 7 }));
}

#[gpui::test]
fn renders_full_screen_programs(cx: &mut TestAppContext) {
    let terminal = test_terminal(cx);
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"shell history\r\n", cx);
        // Switch to the alternate screen, as `top` or a TUI does, clear
        // it, draw at row 3, and hide the cursor.
        terminal.write_output(b"\x1b[?1049h\x1b[2J\x1b[3;5HTUI view\x1b[?25l", cx);
    });
    let message = render(&terminal, cx);
    assert_eq!(lines(&message), vec!["    TUI view"]);
    let DesktopMessage::TerminalScreen {
        lines: all, cursor, ..
    } = &message
    else {
        panic!()
    };
    assert_eq!(all[2], "    TUI view");
    assert_eq!(*cursor, None);
}

#[gpui::test]
fn reads_the_lines_above_the_screen(cx: &mut TestAppContext) {
    let terminal = test_terminal(cx);
    let output: String = (1..=200).map(|n| format!("line {n}\r\n")).collect();
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(output.as_bytes(), cx)
    });
    let (rows, history) = terminal.read_with(cx, |terminal, _| {
        let DesktopMessage::TerminalScreen { rows, .. } = screen("t1", 1, terminal, None) else {
            panic!()
        };
        let mut styler = Styler::new(&test_color, 0.);
        (rows as usize, scrollback(terminal, &mut styler).0)
    });
    // Scrollback and screen together hold every line, oldest first, with nothing repeated.
    let screen_lines = lines(&render(&terminal, cx));
    let all: Vec<String> = history.iter().cloned().chain(screen_lines).collect();
    assert_eq!(
        all,
        (1..=200).map(|n| format!("line {n}")).collect::<Vec<_>>()
    );
    assert_eq!(history.len(), 200 + 1 - rows);
}

#[gpui::test]
fn sends_colors_as_styled_spans(cx: &mut TestAppContext) {
    let terminal = test_terminal(cx);
    let output: String = (1..=60)
        .map(|n| format!("\x1b[31mold {n}\x1b[0m\r\n"))
        .collect();
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(output.as_bytes(), cx);
        // Plain, then green, bold blue, reversed (black on white), and an
        // underlined space, which is trailing whitespace and gets trimmed.
        terminal.write_output(
            b"ok \x1b[32m+add\x1b[0m \x1b[1;34mB\x1b[0m \x1b[7mR\x1b[0m\x1b[4m \x1b[0m",
            cx,
        );
    });
    let (message, history, history_spans, styles) = terminal.read_with(cx, |terminal, _| {
        let mut styler = Styler::new(&test_color, 0.);
        let message = screen("t1", 1, terminal, Some(&mut styler));
        let (history, spans) = scrollback(terminal, &mut styler);
        (message, history, spans, styler.styles)
    });
    let DesktopMessage::TerminalScreen {
        lines,
        line_styles,
        cursor,
        ..
    } = &message
    else {
        panic!()
    };
    let row = cursor.unwrap().row as usize;
    assert_eq!(lines[row], "ok +add B R");
    let spans = &line_styles.as_ref().unwrap()[row];
    let runs: Vec<(u32, u32, TerminalStyle)> = spans
        .chunks(3)
        .map(|span| (span[0], span[1], styles[span[2] as usize].clone()))
        .collect();
    let green = TerminalStyle {
        fg: Some("#00ff00".into()),
        ..Default::default()
    };
    let bold_blue = TerminalStyle {
        fg: Some("#0000ff".into()),
        bold: true,
        ..Default::default()
    };
    let reversed = TerminalStyle {
        fg: Some("#000000".into()),
        bg: Some("#ffffff".into()),
        ..Default::default()
    };
    assert_eq!(
        runs,
        vec![(3, 4, green), (8, 1, bold_blue), (10, 1, reversed)]
    );
    // Scrollback carries its colors too: each red line is one span.
    let red = TerminalStyle {
        fg: Some("#ff0000".into()),
        ..Default::default()
    };
    let first = history.iter().position(|line| line == "old 1").unwrap();
    assert_eq!(history_spans[first][..2], [0, 5]);
    assert_eq!(styles[history_spans[first][2] as usize], red);
}

#[test]
fn every_key_parses() {
    for key in [
        TerminalKey::Enter,
        TerminalKey::Escape,
        TerminalKey::Tab,
        TerminalKey::Backspace,
        TerminalKey::Up,
        TerminalKey::Down,
        TerminalKey::Left,
        TerminalKey::Right,
        TerminalKey::CtrlC,
        TerminalKey::CtrlD,
        TerminalKey::CtrlZ,
        TerminalKey::CtrlL,
    ] {
        assert!(Keystroke::parse(key.keystroke()).is_ok(), "{key:?}");
    }
    // Anything else is refused when parsing the phone's message.
    assert!(serde_json::from_value::<TerminalKey>(serde_json::json!("ctrl-shift-q")).is_err());
}

#[gpui::test]
fn input_needs_the_setting(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
    });
    let terminals = cx.new(|_| Terminals::default());
    let refused = terminals.update(cx, |terminals, cx| {
        terminals.input("nope", Some("rm -rf ~".into()), None, cx)
    });
    assert_eq!(refused.unwrap_err().code, ErrorCode::TerminalInputDisabled);

    cx.update(|cx| {
        use gpui::UpdateGlobal as _;
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.companion.get_or_insert_default().terminal_input = Some(true);
            });
        });
    });
    let missing = terminals.update(cx, |terminals, cx| {
        terminals.input("nope", Some("ls".into()), None, cx)
    });
    assert_eq!(missing.unwrap_err().code, ErrorCode::TerminalNotFound);

    // Renaming isn't gated by the typing setting, only by the terminal existing.
    let missing = terminals.update(cx, |terminals, cx| terminals.rename("nope", "Build", cx));
    assert_eq!(missing.unwrap_err().code, ErrorCode::TerminalNotFound);
}
