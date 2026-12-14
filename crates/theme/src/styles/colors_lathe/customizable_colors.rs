//! Player colors and every customizable color, read from and written to theme styles.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerColorChannel {
    Cursor,
    Background,
    Selection,
}

impl PlayerColorChannel {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::Background => "background",
            Self::Selection => "selection",
        }
    }
}

/// A single customizable color anywhere in the theme: the flat UI colors,
/// status colors, per-player collaboration colors, accent colors, and syntax
/// highlight colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomizableColor {
    Theme(ThemeColorField),
    Status(StatusColorField),
    Player(usize, PlayerColorChannel),
    Accent(usize),
    Syntax(usize),
}

impl CustomizableColor {
    pub fn category(&self) -> ColorCategory {
        match self {
            Self::Theme(field) => field.category(),
            Self::Status(_) => ColorCategory::Status,
            Self::Player(..) => ColorCategory::Player,
            Self::Accent(_) => ColorCategory::Accent,
            Self::Syntax(_) => ColorCategory::Syntax,
        }
    }

    pub fn is_lathe_custom(&self) -> bool {
        match self {
            Self::Theme(field) => field.is_lathe_custom(),
            _ => false,
        }
    }

    /// Stable identifier, also shown as the technical name in the editor pane.
    pub fn key(&self, styles: &ThemeStyles) -> String {
        match self {
            Self::Theme(field) => field.as_ref().to_string(),
            Self::Status(field) => format!("status.{}", field.as_ref()),
            Self::Player(index, channel) => format!("player.{index}.{}", channel.name()),
            Self::Accent(index) => format!("accents.{index}"),
            Self::Syntax(index) => format!(
                "syntax.{}",
                styles.syntax.get_capture_name(*index).unwrap_or("unknown")
            ),
        }
    }

    pub fn display_name(&self, styles: &ThemeStyles) -> String {
        match self {
            Self::Theme(field) => field.display_name(),
            Self::Status(field) => field.display_name(),
            Self::Player(index, channel) => format!("player {} {}", index + 1, channel.name()),
            Self::Accent(index) => format!("accent {}", index + 1),
            Self::Syntax(index) => format!(
                "syntax {}",
                styles.syntax.get_capture_name(*index).unwrap_or("unknown")
            ),
        }
    }
}

impl ThemeStyles {
    /// Every customizable color in this theme, ordered by group: theme colors,
    /// status colors, player colors, accents, then syntax highlights sorted by
    /// capture name.
    pub fn all_customizable_colors(&self) -> Vec<CustomizableColor> {
        let mut fields: Vec<CustomizableColor> = ThemeColorField::iter()
            .map(CustomizableColor::Theme)
            .collect();
        fields.extend(StatusColorField::iter().map(CustomizableColor::Status));
        for index in 0..self.player.0.len() {
            for channel in [
                PlayerColorChannel::Cursor,
                PlayerColorChannel::Background,
                PlayerColorChannel::Selection,
            ] {
                fields.push(CustomizableColor::Player(index, channel));
            }
        }
        fields.extend((0..self.accents.0.len()).map(CustomizableColor::Accent));
        fields.extend(
            self.syntax
                .capture_names_with_indices()
                .map(|(_, index)| CustomizableColor::Syntax(index)),
        );
        fields
    }

    pub fn customizable_color(&self, field: CustomizableColor) -> Hsla {
        match field {
            CustomizableColor::Theme(field) => self.colors.color(field),
            CustomizableColor::Status(field) => self.status.color(field),
            CustomizableColor::Player(index, channel) => {
                let player = self.player.0.get(index).copied().unwrap_or_default();
                match channel {
                    PlayerColorChannel::Cursor => player.cursor,
                    PlayerColorChannel::Background => player.background,
                    PlayerColorChannel::Selection => player.selection,
                }
            }
            CustomizableColor::Accent(index) => {
                self.accents.0.get(index).copied().unwrap_or_default()
            }
            CustomizableColor::Syntax(index) => self
                .syntax
                .highlight_color(index)
                .unwrap_or(self.colors.editor_foreground),
        }
    }

    pub fn set_customizable_color(&mut self, field: CustomizableColor, value: Hsla) {
        match field {
            CustomizableColor::Theme(field) => self.colors.set_color(field, value),
            CustomizableColor::Status(field) => self.status.set_color(field, value),
            CustomizableColor::Player(index, channel) => {
                if let Some(player) = self.player.0.get_mut(index) {
                    match channel {
                        PlayerColorChannel::Cursor => player.cursor = value,
                        PlayerColorChannel::Background => player.background = value,
                        PlayerColorChannel::Selection => player.selection = value,
                    }
                }
            }
            CustomizableColor::Accent(index) => {
                let mut accents = self.accents.0.to_vec();
                if let Some(slot) = accents.get_mut(index) {
                    *slot = value;
                    self.accents.0 = Arc::from(accents);
                }
            }
            CustomizableColor::Syntax(index) => {
                Arc::make_mut(&mut self.syntax).set_highlight_color(index, value);
            }
        }
    }
}
