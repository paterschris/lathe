use std::ops::Range;

use gpui::{Hsla, Rgba};

#[derive(Clone, Copy, Debug, PartialEq)]
enum FunctionKind {
    Rgb,
    Hsl,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ColorSyntax {
    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    Hash { digits: usize, uppercase: bool },
    /// `0xrrggbb` or `0xrrggbbaa`, the form GPUI's `rgb` and `rgba` take.
    ZeroX {
        digits: usize,
        uppercase: bool,
        uppercase_prefix: bool,
    },
    /// `rgb()`, `rgba()`, `hsl()` or `hsla()`, in either the comma-separated
    /// or the space-separated CSS syntax.
    Function {
        kind: FunctionKind,
        uppercase: bool,
        named_with_alpha: bool,
        commas: bool,
        has_alpha: bool,
        alpha_percent: bool,
        hue_degrees_suffix: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColorLiteral {
    /// Byte range within the line the literal was found on.
    pub(super) range: (usize, usize),
    pub(super) color: Rgba,
    syntax: ColorSyntax,
}

impl ColorLiteral {
    pub(crate) fn range(&self) -> Range<usize> {
        self.range.0..self.range.1
    }

    pub(crate) fn color(&self) -> Rgba {
        self.color
    }

    /// `#123` and `#1234` are as likely to be issue references as colors.
    pub(crate) fn is_ambiguous_with_issue_number(&self, line: &str) -> bool {
        matches!(self.syntax, ColorSyntax::Hash { digits: 3 | 4, .. })
            && line
                .get(self.range.0 + 1..self.range.1)
                .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
    }

    /// Writes `color` back out in the syntax this literal was written in, so
    /// picking a color never changes the notation the file uses. Alpha is
    /// added only when the new color needs it.
    pub(super) fn format(&self, color: Rgba) -> String {
        let [red, green, blue, alpha] = to_bytes(color);
        let needs_alpha = alpha != 255;
        match self.syntax {
            ColorSyntax::Hash { digits, uppercase } => {
                let with_alpha = needs_alpha || digits == 4 || digits == 8;
                let short = (digits == 3 || digits == 4)
                    && [red, green, blue, alpha].iter().all(|byte| byte % 17 == 0);
                let text = match (short, with_alpha) {
                    (true, false) => format!("#{:x}{:x}{:x}", red / 17, green / 17, blue / 17),
                    (true, true) => format!(
                        "#{:x}{:x}{:x}{:x}",
                        red / 17,
                        green / 17,
                        blue / 17,
                        alpha / 17
                    ),
                    (false, false) => format!("#{red:02x}{green:02x}{blue:02x}"),
                    (false, true) => format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}"),
                };
                if uppercase { text.to_uppercase() } else { text }
            }
            ColorSyntax::ZeroX {
                digits,
                uppercase,
                uppercase_prefix,
            } => {
                let mut digits_text = format!("{red:02x}{green:02x}{blue:02x}");
                if needs_alpha || digits == 8 {
                    digits_text.push_str(&format!("{alpha:02x}"));
                }
                if uppercase {
                    digits_text = digits_text.to_uppercase();
                }
                let prefix = if uppercase_prefix { "0X" } else { "0x" };
                format!("{prefix}{digits_text}")
            }
            ColorSyntax::Function {
                kind,
                uppercase,
                named_with_alpha,
                commas,
                has_alpha,
                alpha_percent,
                hue_degrees_suffix,
            } => {
                let with_alpha = has_alpha || needs_alpha;
                let channels = match kind {
                    FunctionKind::Rgb => [red.to_string(), green.to_string(), blue.to_string()],
                    FunctionKind::Hsl => {
                        let hsla = Hsla::from(color);
                        let hue = (hsla.h * 360.).round() as u32 % 360;
                        let suffix = if hue_degrees_suffix { "deg" } else { "" };
                        [
                            format!("{hue}{suffix}"),
                            format!("{}%", (hsla.s * 100.).round() as u32),
                            format!("{}%", (hsla.l * 100.).round() as u32),
                        ]
                    }
                };
                let alpha_text = if alpha_percent {
                    format!("{}%", (color.a * 100.).round() as u32)
                } else {
                    format_fraction(color.a)
                };
                let base = match kind {
                    FunctionKind::Rgb => "rgb",
                    FunctionKind::Hsl => "hsl",
                };
                // The legacy comma syntax needs the `a` name to take a fourth
                // argument; the space syntax takes `/ alpha` under either name.
                let name_alpha = named_with_alpha || (commas && with_alpha);
                let mut name = format!("{base}{}", if name_alpha { "a" } else { "" });
                if uppercase {
                    name = name.to_uppercase();
                }
                let arguments = match (commas, with_alpha) {
                    (true, true) => format!("{}, {alpha_text}", channels.join(", ")),
                    (true, false) => channels.join(", "),
                    (false, true) => format!("{} / {alpha_text}", channels.join(" ")),
                    (false, false) => channels.join(" "),
                };
                format!("{name}({arguments})")
            }
        }
    }
}

pub(super) fn to_bytes(color: Rgba) -> [u8; 4] {
    [color.r, color.g, color.b, color.a].map(|channel| (channel.clamp(0., 1.) * 255.).round() as u8)
}

fn format_fraction(value: f32) -> String {
    let text = format!("{:.2}", value.clamp(0., 1.));
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn hex_run(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|byte| byte.is_ascii_hexdigit())
        .count()
}

fn parse_hex_digits(digits: &[u8]) -> Option<Rgba> {
    let nibble = |index: usize| -> Option<f32> {
        let byte = *digits.get(index)?;
        Some((byte as char).to_digit(16)? as f32)
    };
    let byte = |index: usize| -> Option<f32> { Some(nibble(index)? * 16. + nibble(index + 1)?) };
    let (red, green, blue, alpha) = match digits.len() {
        3 => (nibble(0)? * 17., nibble(1)? * 17., nibble(2)? * 17., 255.),
        4 => (
            nibble(0)? * 17.,
            nibble(1)? * 17.,
            nibble(2)? * 17.,
            nibble(3)? * 17.,
        ),
        6 => (byte(0)?, byte(2)?, byte(4)?, 255.),
        8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
        _ => return None,
    };
    Some(Rgba {
        r: red / 255.,
        g: green / 255.,
        b: blue / 255.,
        a: alpha / 255.,
    })
}

struct Number {
    value: f32,
    percent: bool,
    degrees: bool,
}

fn parse_number(token: &str) -> Option<Number> {
    let (token, percent) = match token.strip_suffix('%') {
        Some(token) => (token, true),
        None => (token, false),
    };
    let (token, degrees) = match token.strip_suffix("deg") {
        Some(token) => (token, true),
        None => (token, false),
    };
    let value = token.parse::<f32>().ok()?;
    value.is_finite().then_some(Number {
        value,
        percent,
        degrees,
    })
}

fn parse_function(kind: FunctionKind, name: &str, arguments: &str) -> Option<ColorLiteral> {
    let (channels, slash_alpha) = match arguments.split_once('/') {
        Some((channels, alpha)) => (channels, Some(alpha.trim())),
        None => (arguments, None),
    };
    let commas = channels.contains(',');
    let mut tokens: Vec<&str> = if commas {
        channels.split(',').map(str::trim).collect()
    } else {
        channels.split_whitespace().collect()
    };
    if tokens.iter().any(|token| token.is_empty()) {
        return None;
    }
    let alpha_token = match slash_alpha {
        Some(alpha) if !commas && tokens.len() == 3 => Some(alpha),
        Some(_) => return None,
        None if commas && tokens.len() == 4 => tokens.pop(),
        None => None,
    };
    if tokens.len() != 3 {
        return None;
    }
    let channels = tokens
        .iter()
        .map(|token| parse_number(token))
        .collect::<Option<Vec<_>>>()?;
    let alpha = match alpha_token {
        Some(token) => Some(parse_number(token)?),
        None => None,
    };

    let alpha_value = alpha.as_ref().map_or(1., |alpha| {
        if alpha.percent {
            alpha.value / 100.
        } else {
            alpha.value
        }
    });
    let color = match kind {
        FunctionKind::Rgb => {
            let channel = |number: &Number| {
                let value = if number.percent {
                    number.value / 100.
                } else {
                    number.value / 255.
                };
                value.clamp(0., 1.)
            };
            Rgba {
                r: channel(&channels[0]),
                g: channel(&channels[1]),
                b: channel(&channels[2]),
                a: alpha_value.clamp(0., 1.),
            }
        }
        FunctionKind::Hsl => Hsla {
            h: channels[0].value.rem_euclid(360.) / 360.,
            s: (channels[1].value / 100.).clamp(0., 1.),
            l: (channels[2].value / 100.).clamp(0., 1.),
            a: alpha_value.clamp(0., 1.),
        }
        .to_rgb(),
    };
    Some(ColorLiteral {
        range: (0, 0),
        color,
        syntax: ColorSyntax::Function {
            kind,
            uppercase: name.bytes().any(|byte| byte.is_ascii_uppercase()),
            named_with_alpha: name.len() == 4,
            commas,
            has_alpha: alpha.is_some(),
            alpha_percent: alpha.is_some_and(|alpha| alpha.percent),
            hue_degrees_suffix: kind == FunctionKind::Hsl && channels[0].degrees,
        },
    })
}

/// Every color literal on `line`, in order.
pub(crate) fn color_literals(line: &str) -> Vec<ColorLiteral> {
    let bytes = line.as_bytes();
    let mut literals = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let preceded_by_word = index > 0 && is_word_byte(bytes[index - 1]);
        let followed_by_word = |end: usize| bytes.get(end).copied().is_some_and(is_word_byte);

        // `&#123;` is an HTML character reference and `r#add` a Rust raw
        // identifier, neither of them a color.
        if bytes[index] == b'#' && !preceded_by_word && (index == 0 || bytes[index - 1] != b'&') {
            let digits = hex_run(&bytes[index + 1..]);
            let end = index + 1 + digits;
            if matches!(digits, 3 | 4 | 6 | 8)
                && !followed_by_word(end)
                && let Some(color) = parse_hex_digits(&bytes[index + 1..end])
            {
                literals.push(ColorLiteral {
                    range: (index, end),
                    color,
                    syntax: ColorSyntax::Hash {
                        digits,
                        uppercase: bytes[index + 1..end].iter().any(u8::is_ascii_uppercase),
                    },
                });
                index = end;
                continue;
            }
        }

        if bytes[index] == b'0'
            && !preceded_by_word
            && matches!(bytes.get(index + 1), Some(b'x' | b'X'))
        {
            let digits = hex_run(&bytes[index + 2..]);
            let end = index + 2 + digits;
            if matches!(digits, 6 | 8)
                && !followed_by_word(end)
                && let Some(color) = parse_hex_digits(&bytes[index + 2..end])
            {
                literals.push(ColorLiteral {
                    range: (index, end),
                    color,
                    syntax: ColorSyntax::ZeroX {
                        digits,
                        uppercase: bytes[index + 2..end].iter().any(u8::is_ascii_uppercase),
                        uppercase_prefix: bytes[index + 1] == b'X',
                    },
                });
                index = end;
                continue;
            }
        }

        if !preceded_by_word {
            let function = [
                ("rgba(", FunctionKind::Rgb),
                ("rgb(", FunctionKind::Rgb),
                ("hsla(", FunctionKind::Hsl),
                ("hsl(", FunctionKind::Hsl),
            ]
            .into_iter()
            .find(|(prefix, _)| {
                bytes
                    .get(index..index + prefix.len())
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix.as_bytes()))
            });
            if let Some((prefix, kind)) = function {
                let open = index + prefix.len();
                let close = bytes[open..]
                    .iter()
                    .position(|byte| *byte == b')')
                    .map(|offset| open + offset);
                if let Some(close) = close
                    && let Ok(arguments) = std::str::from_utf8(&bytes[open..close])
                    && let Ok(name) = std::str::from_utf8(&bytes[index..open - 1])
                    && let Some(mut literal) = parse_function(kind, name, arguments)
                {
                    literal.range = (index, close + 1);
                    literals.push(literal);
                    index = close + 1;
                    continue;
                }
            }
        }

        index += 1;
    }
    literals
}

/// The color literal on `line` that `column` touches. A column just past the
/// end counts, so a cursor left right after typing a color still finds it.
pub(super) fn color_literal_at(line: &str, column: usize) -> Option<ColorLiteral> {
    color_literals(line)
        .into_iter()
        .find(|literal| literal.range.0 <= column && column <= literal.range.1)
}
