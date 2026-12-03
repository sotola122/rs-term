//! Terminal colors as the snapshot reports them.
//!
//! `Term` stores each cell color as a `vte::ansi::Color`; the snapshot
//! carries a plain enum instead, so the frontend needs no `vte`.

use alacritty_terminal::vte::ansi::{Color, NamedColor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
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

pub(super) fn map_color(color: Color) -> CellColor {
    match color {
        Color::Spec(rgb) => CellColor::Rgb(Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        }),
        Color::Indexed(index) => CellColor::Indexed(index),
        Color::Named(name) => CellColor::Named(map_named(name)),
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
