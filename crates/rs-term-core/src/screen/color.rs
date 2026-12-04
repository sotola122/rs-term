//! Terminal colors as the snapshot reports them.
//!
//! `Term` stores each cell color as a `vte::ansi::Color`; the snapshot
//! carries a plain enum instead, so the frontend needs no `vte`.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb as VteRgb};

use crate::theme::TerminalPalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<VteRgb> for Rgb {
    fn from(rgb: VteRgb) -> Self {
        Self {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        }
    }
}

impl From<Rgb> for VteRgb {
    fn from(rgb: Rgb) -> Self {
        Self {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellColor {
    Named(AnsiName),
    Indexed(u8),
    Rgb(Rgb),
}

/// Names `vte` uses. Dim names stay distinct so the palette can prefer a
/// dynamic dim color without inventing a second palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsiName {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
    Foreground,
    Background,
    Cursor,
    DimBlack,
    DimRed,
    DimGreen,
    DimYellow,
    DimBlue,
    DimMagenta,
    DimCyan,
    DimWhite,
    BrightForeground,
    DimForeground,
}

/// A cell color for the snapshot. A named color whose palette slot has a
/// dynamic override (OSC 4, 10, 11, 12) is already the override as RGB.
pub(super) fn map_color(color: Color, colors: &Colors) -> CellColor {
    match color {
        Color::Spec(rgb) => CellColor::Rgb(rgb.into()),
        Color::Indexed(index) => CellColor::Indexed(index),
        Color::Named(name) => match colors[name] {
            Some(rgb) => CellColor::Rgb(rgb.into()),
            None => CellColor::Named(map_named(name)),
        },
    }
}

/// The color of a palette slot (`Term::colors` numbering) when nothing
/// overrode it: the theme for the named slots, the xterm cube and gray ramp
/// for the rest. This is what a color query answers.
pub(super) fn default_rgb(slot: usize, palette: &TerminalPalette) -> Rgb {
    const BACKGROUND: usize = NamedColor::Background as usize;
    const CURSOR: usize = NamedColor::Cursor as usize;
    const DIM_BLACK: usize = NamedColor::DimBlack as usize;
    match slot {
        0..=15 => palette.ansi[slot],
        16..=231 => {
            let offset = (slot - 16) as u8;
            let step = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            Rgb {
                r: step(offset / 36),
                g: step((offset % 36) / 6),
                b: step(offset % 6),
            }
        }
        232..=255 => {
            let level = 8 + (slot - 232) as u8 * 10;
            Rgb {
                r: level,
                g: level,
                b: level,
            }
        }
        BACKGROUND => palette.background,
        CURSOR => palette.cursor,
        DIM_BLACK..=266 => palette.ansi[slot - DIM_BLACK],
        // The foreground and its bright and dim variants.
        _ => palette.foreground,
    }
}

fn map_named(name: NamedColor) -> AnsiName {
    match name {
        NamedColor::Black => AnsiName::Black,
        NamedColor::Red => AnsiName::Red,
        NamedColor::Green => AnsiName::Green,
        NamedColor::Yellow => AnsiName::Yellow,
        NamedColor::Blue => AnsiName::Blue,
        NamedColor::Magenta => AnsiName::Magenta,
        NamedColor::Cyan => AnsiName::Cyan,
        NamedColor::White => AnsiName::White,
        NamedColor::BrightBlack => AnsiName::BrightBlack,
        NamedColor::BrightRed => AnsiName::BrightRed,
        NamedColor::BrightGreen => AnsiName::BrightGreen,
        NamedColor::BrightYellow => AnsiName::BrightYellow,
        NamedColor::BrightBlue => AnsiName::BrightBlue,
        NamedColor::BrightMagenta => AnsiName::BrightMagenta,
        NamedColor::BrightCyan => AnsiName::BrightCyan,
        NamedColor::BrightWhite => AnsiName::BrightWhite,
        NamedColor::Foreground => AnsiName::Foreground,
        NamedColor::Background => AnsiName::Background,
        NamedColor::Cursor => AnsiName::Cursor,
        NamedColor::DimBlack => AnsiName::DimBlack,
        NamedColor::DimRed => AnsiName::DimRed,
        NamedColor::DimGreen => AnsiName::DimGreen,
        NamedColor::DimYellow => AnsiName::DimYellow,
        NamedColor::DimBlue => AnsiName::DimBlue,
        NamedColor::DimMagenta => AnsiName::DimMagenta,
        NamedColor::DimCyan => AnsiName::DimCyan,
        NamedColor::DimWhite => AnsiName::DimWhite,
        NamedColor::BrightForeground => AnsiName::BrightForeground,
        NamedColor::DimForeground => AnsiName::DimForeground,
    }
}
