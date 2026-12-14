//! Terminal messages: terminal lists, styled output and keys.

use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalSummary {
    pub terminal_id: String,
    pub workspace_id: String,
    pub title: String,
    pub kind: TerminalKind,
    pub awaiting_input: bool,
    pub exited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalKind {
    /// A terminal thread in the agent panel, usually a CLI agent.
    Agent,
    /// The terminal panel.
    Panel,
    /// A terminal open as an editor tab.
    Editor,
}

/// How a run of characters looks, in Lathe's theme colors. Unset fields are
/// the terminal's defaults. Colors are `#rrggbb`, or `#rrggbbaa` when dimmed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strikethrough: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalColors {
    pub foreground: String,
    pub background: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCursor {
    pub row: u16,
    pub column: u16,
}

/// The keys a phone can press. A fixed list, so the phone can't send
/// arbitrary escape sequences as a "key".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalKey {
    Enter,
    Escape,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    CtrlC,
    CtrlD,
    CtrlZ,
    CtrlL,
}

impl TerminalKey {
    /// The keystroke as GPUI writes it, for `Terminal::try_keystroke`.
    pub fn keystroke(self) -> &'static str {
        match self {
            TerminalKey::Enter => "enter",
            TerminalKey::Escape => "escape",
            TerminalKey::Tab => "tab",
            TerminalKey::Backspace => "backspace",
            TerminalKey::Up => "up",
            TerminalKey::Down => "down",
            TerminalKey::Left => "left",
            TerminalKey::Right => "right",
            TerminalKey::CtrlC => "ctrl-c",
            TerminalKey::CtrlD => "ctrl-d",
            TerminalKey::CtrlZ => "ctrl-z",
            TerminalKey::CtrlL => "ctrl-l",
        }
    }
}
