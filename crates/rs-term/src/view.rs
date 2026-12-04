//! Full-screen layout: terminal grid, one status line, modal dialogs.

use std::num::NonZeroU16;
use std::sync::LazyLock;

use crossterm::cursor::SetCursorStyle;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Padding, Paragraph, Widget, Wrap};
use ratatui::Frame;
use rs_term_core::{
    line_to_viewport, AnsiName, CellColor, CursorKind, Highlight, Rgb, ScreenCell, ScreenSnapshot,
    TerminalPalette,
};

use crate::app::{App, ModalBody};
use crate::keys::command_help;
use crate::status::{status_line, StatusView, ELLIPSIS};

/// The help overlay. The command lines come from the command table.
pub static HELP: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Prefix key (default Ctrl+A), then:

{}  Prefix again  send the prefix's control byte

Scrolling   mouse wheel, Shift+PgUp / PgDn; Enter jumps to the latest output
Copy        drag (OSC 52, and the clipboard when it can be opened)
Ctrl+C goes to the port; it does not quit. Quit with the prefix, then q.

Esc closes this (Up / Down scroll on a small screen)
",
        command_help()
    )
});

/// Draws the whole screen. Returns the style the host terminal's cursor must
/// have when it was placed in the terminal pane (see [`cursor_mode`]), `None`
/// when it stays hidden.
#[cfg(test)]
pub fn draw(frame: &mut Frame, app: &App) -> Option<SetCursorStyle> {
    draw_with(frame, app, &app.status_view())
}

/// Draws the frame with the status line the caller already built, so the loop builds
/// it once per frame.
pub fn draw_with(frame: &mut Frame, app: &App, status: &StatusView) -> Option<SetCursorStyle> {
    let area = frame.area();
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    let help = app.show_help();
    let modal = if help { None } else { app.modal_body() };
    let mut host = None;
    frame.render_widget(
        TerminalPane {
            app,
            overlay: help || modal.is_some(),
            host: &mut host,
        },
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(status_line(status, chunks[1].width)),
        chunks[1],
    );
    if help {
        draw_help(frame, app.help_scroll(), app.palette());
    } else if let Some(body) = &modal {
        draw_modal(frame, body, app.palette());
    }
    let HostCursor { position, style } = host?;
    frame.set_cursor_position(position);
    Some(style)
}

/// The host terminal's cursor: where it goes and how it looks.
struct HostCursor {
    position: Position,
    style: SetCursorStyle,
}

/// How the cursor is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorMode {
    /// Not at all: switched off by the device, or scrolled back.
    Hidden,
    /// In the cell: reversed (or in the cursor color the device set), or
    /// underlined.
    Drawn,
    /// By the host terminal's own cursor, which draws underline and beam
    /// shapes and blinks by itself.
    Host(SetCursorStyle),
}

/// Decides how the cursor is shown. `overlay` is true while the help or a
/// dialog covers the pane: the host cursor is left hidden then, so it does
/// not show on top of the box, and the cell is drawn instead. A steady block
/// is always a drawn cell, in the theme's cursor color; a blinking block
/// takes the host cursor, unless the device set a cursor color the host
/// could not show.
fn cursor_mode(snap: &ScreenSnapshot, overlay: bool) -> CursorMode {
    if snap.display_offset != 0 || !snap.cursor.visible {
        return CursorMode::Hidden;
    }
    let blinking = snap.cursor.blinking;
    let host = match snap.cursor.shape {
        CursorKind::Block if blinking && snap.cursor_color.is_none() => {
            SetCursorStyle::BlinkingBlock
        }
        CursorKind::Block => return CursorMode::Drawn,
        CursorKind::Underline if blinking => SetCursorStyle::BlinkingUnderScore,
        CursorKind::Underline => SetCursorStyle::SteadyUnderScore,
        CursorKind::Beam if blinking => SetCursorStyle::BlinkingBar,
        CursorKind::Beam => SetCursorStyle::SteadyBar,
    };
    if overlay {
        CursorMode::Drawn
    } else {
        CursorMode::Host(host)
    }
}

/// Where the host cursor goes in the pane `area`, if the cursor is inside it.
fn host_position(snap: &ScreenSnapshot, area: Rect) -> Option<Position> {
    let row = line_to_viewport(snap.cursor.line, snap.rows, snap.display_offset)?;
    if row >= area.height as usize || snap.cursor.column >= area.width as usize {
        return None;
    }
    Some(Position::new(
        area.x + snap.cursor.column as u16,
        area.y + row as u16,
    ))
}

struct TerminalPane<'a> {
    app: &'a App,
    /// The help or a dialog covers the pane.
    overlay: bool,
    /// Set to the host cursor when the cursor is shown that way.
    host: &'a mut Option<HostCursor>,
}

impl Widget for TerminalPane<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let Self { app, overlay, host } = self;
        app.with_snapshot(|snap| render_pane(snap, app.palette(), overlay, area, buf, host));
    }
}

fn render_pane(
    snap: &ScreenSnapshot,
    theme: &TerminalPalette,
    overlay: bool,
    area: Rect,
    buf: &mut Buffer,
    host: &mut Option<HostCursor>,
) {
    let mode = cursor_mode(snap, overlay);
    if let CursorMode::Host(style) = mode {
        *host = host_position(snap, area).map(|position| HostCursor { position, style });
    }
    let palette = effective_palette(theme, snap);
    let bg = palette.background;
    let fg = palette.foreground;
    buf.set_style(
        area,
        Style::default()
            .fg(Color::Rgb(fg.r, fg.g, fg.b))
            .bg(Color::Rgb(bg.r, bg.g, bg.b)),
    );
    let rows = (area.height as usize).min(snap.rows);
    let cols = (area.width as usize).min(snap.columns);
    for row in 0..rows {
        let mut col = 0;
        while col < cols {
            let cell = &snap.cells[row * snap.columns + col];
            if cell.width == 0 {
                col += 1;
                continue;
            }
            let mut width = (cell.width as usize).max(1);
            let style = cell_style(cell, snap, row, col, &palette, mode);
            // A pane narrower than the grid clips a 2-cell cell at its edge:
            // show a blank there instead of half a character.
            let clipped = col + width > cols;
            if clipped {
                width = 1;
            }
            let text = if cell.text.is_empty() || clipped {
                " "
            } else {
                cell.text.as_str()
            };
            put_cell(
                buf,
                area.x + col as u16,
                area.y + row as u16,
                text,
                width,
                style,
            );
            col += width;
        }
    }
}

/// Draws one grid cell. A 2-cell cell is forced to two columns in the diff:
/// the grid says two, but ratatui may measure one (an ambiguous character),
/// and then the spacer is skipped and the next text is positioned absolutely.
fn put_cell(buf: &mut Buffer, x: u16, y: u16, text: &str, width: usize, style: Style) {
    buf.set_stringn(x, y, text, width, style);
    if width == 2 {
        buf[(x, y)].diff_option = CellDiffOption::ForcedWidth(NonZeroU16::new(2).unwrap());
    }
}

/// The theme with the default colors the device set itself (OSC 10, 11, 12)
/// in place of the theme's own.
fn effective_palette(theme: &TerminalPalette, snap: &ScreenSnapshot) -> TerminalPalette {
    let mut palette = theme.clone();
    if let Some(foreground) = snap.default_fg {
        palette.foreground = foreground;
    }
    if let Some(background) = snap.default_bg {
        palette.background = background;
    }
    if let Some(cursor) = snap.cursor_color {
        palette.cursor = cursor;
    }
    palette
}

/// The style of one grid cell. `palette` is [`effective_palette`]; the cursor
/// shows in the cell only when `mode` is [`CursorMode::Drawn`].
fn cell_style(
    cell: &ScreenCell,
    snap: &ScreenSnapshot,
    row: usize,
    col: usize,
    palette: &TerminalPalette,
    mode: CursorMode,
) -> Style {
    let mut fg = resolve(&cell.fg, palette, &snap.color_overrides);
    let mut bg = resolve(&cell.bg, palette, &snap.color_overrides);
    if cell.flags.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    if cell.selected {
        bg = palette.selection;
    } else {
        match cell.highlight {
            Highlight::None => {}
            Highlight::Match => bg = blend(bg, palette.selection),
            Highlight::Current => bg = palette.selection,
        }
    }
    let mut style = Style::default().fg(rgb_color(fg)).bg(rgb_color(bg));
    for (on, modifier) in [
        (cell.flags.bold, Modifier::BOLD),
        (cell.flags.dim, Modifier::DIM),
        (cell.flags.italic, Modifier::ITALIC),
        (cell.flags.underline, Modifier::UNDERLINED),
        (cell.flags.strike, Modifier::CROSSED_OUT),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    if mode == CursorMode::Drawn {
        let on_row = line_to_viewport(snap.cursor.line, snap.rows, snap.display_offset);
        let width = (cell.width as usize).max(1);
        if on_row == Some(row) && (col..col + width).contains(&snap.cursor.column) {
            style = cursor_style(style, snap, bg);
        }
    }
    style
}

/// The cell under the cursor when the host cursor is not used. A block is
/// the cell reversed, or the cursor color the device set with the text in
/// the cell's background. A beam cannot be drawn inside one cell, so it is an
/// underline like the underline shape.
fn cursor_style(style: Style, snap: &ScreenSnapshot, cell_bg: Rgb) -> Style {
    match snap.cursor.shape {
        CursorKind::Block => match snap.cursor_color {
            Some(color) => style.fg(rgb_color(cell_bg)).bg(rgb_color(color)),
            None => style.add_modifier(Modifier::REVERSED),
        },
        CursorKind::Underline | CursorKind::Beam => style.add_modifier(Modifier::UNDERLINED),
    }
}

fn resolve(color: &CellColor, palette: &TerminalPalette, overrides: &[Option<Rgb>]) -> Rgb {
    match color {
        CellColor::Rgb(rgb) => *rgb,
        CellColor::Indexed(index) => {
            if let Some(Some(rgb)) = overrides.get(*index as usize) {
                return *rgb;
            }
            indexed(*index, palette)
        }
        CellColor::Named(name) => named(*name, palette),
    }
}

fn named(name: AnsiName, palette: &TerminalPalette) -> Rgb {
    let ansi = |index: usize| palette.ansi[index];
    match name {
        AnsiName::Black | AnsiName::DimBlack => ansi(0),
        AnsiName::Red | AnsiName::DimRed => ansi(1),
        AnsiName::Green | AnsiName::DimGreen => ansi(2),
        AnsiName::Yellow | AnsiName::DimYellow => ansi(3),
        AnsiName::Blue | AnsiName::DimBlue => ansi(4),
        AnsiName::Magenta | AnsiName::DimMagenta => ansi(5),
        AnsiName::Cyan | AnsiName::DimCyan => ansi(6),
        AnsiName::White | AnsiName::DimWhite => ansi(7),
        AnsiName::BrightBlack => ansi(8),
        AnsiName::BrightRed => ansi(9),
        AnsiName::BrightGreen => ansi(10),
        AnsiName::BrightYellow => ansi(11),
        AnsiName::BrightBlue => ansi(12),
        AnsiName::BrightMagenta => ansi(13),
        AnsiName::BrightCyan => ansi(14),
        AnsiName::BrightWhite => ansi(15),
        AnsiName::Foreground | AnsiName::BrightForeground | AnsiName::DimForeground => {
            palette.foreground
        }
        AnsiName::Background => palette.background,
        AnsiName::Cursor => palette.cursor,
    }
}

fn indexed(index: u8, palette: &TerminalPalette) -> Rgb {
    if index < 16 {
        return palette.ansi[index as usize];
    }
    if index >= 232 {
        let level = 8 + (index - 232) * 10;
        return Rgb {
            r: level,
            g: level,
            b: level,
        };
    }
    let offset = index - 16;
    let red = offset / 36;
    let green = (offset % 36) / 6;
    let blue = offset % 6;
    let step = |value: u8| {
        if value == 0 {
            0
        } else {
            55 + value * 40
        }
    };
    Rgb {
        r: step(red),
        g: step(green),
        b: step(blue),
    }
}

fn rgb_color(rgb: Rgb) -> Color {
    Color::Rgb(rgb.r, rgb.g, rgb.b)
}

/// Halfway between two colors.
fn blend(a: Rgb, b: Rgb) -> Rgb {
    let mid = |a: u8, b: u8| ((a as u16 + b as u16) / 2) as u8;
    Rgb {
        r: mid(a.r, b.r),
        g: mid(a.g, b.g),
        b: mid(a.b, b.b),
    }
}

/// The boxes are drawn in the theme's default colors, so they stay readable
/// on any theme.
fn box_style(palette: &TerminalPalette) -> Style {
    Style::default()
        .fg(rgb_color(palette.foreground))
        .bg(rgb_color(palette.background))
}

fn draw_modal(frame: &mut Frame, body: &ModalBody, palette: &TerminalPalette) {
    let height = (body.lines.len() as u16 + 2).clamp(5, 16);
    let area = centered(frame.area(), 68, height);
    frame.render_widget(Clear, area);
    let inner = area.width.saturating_sub(2) as usize;
    let rows = area.height.saturating_sub(2) as usize;
    let lines: Vec<Line> = visible_lines(body, rows)
        .into_iter()
        .map(|(text, selected)| {
            let style = if *selected {
                Style::default()
                    .fg(rgb_color(palette.background))
                    .bg(rgb_color(palette.foreground))
            } else {
                box_style(palette)
            };
            let text = match text.strip_prefix("> ") {
                Some(input) => format!("> {}", fit_tail(input, inner.saturating_sub(2))),
                None => text.clone(),
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    let paragraph = Paragraph::new(lines)
        .block(Block::bordered().title(body.title))
        .style(box_style(palette))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

/// The lines to draw in `rows` rows. When they do not all fit, the pinned
/// head stays and the rest is a window that ends at the selected line, so the
/// selection is always on screen.
fn visible_lines(body: &ModalBody, rows: usize) -> Vec<&(String, bool)> {
    if body.lines.len() <= rows {
        return body.lines.iter().collect();
    }
    let pinned = body.pinned.min(body.lines.len());
    let (head, list) = body.lines.split_at(pinned);
    let room = rows.saturating_sub(pinned).max(1);
    let selected = list.iter().position(|(_, selected)| *selected).unwrap_or(0);
    let start = (selected + 1).saturating_sub(room);
    head.iter()
        .chain(list.iter().skip(start).take(room))
        .take(rows)
        .collect()
}

/// `text` if it fits in `width` cells, otherwise `...` and its tail, so the end
/// of a long input (where the cursor is) stays visible on one line.
fn fit_tail(text: &str, width: usize) -> String {
    if Line::from(text).width() <= width {
        return text.to_string();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = ELLIPSIS.len();
    for ch in text.chars().rev() {
        let w = Span::raw(ch.to_string()).width();
        if used + w > width {
            break;
        }
        used += w;
        tail.push(ch);
    }
    format!("{ELLIPSIS}{}", tail.iter().rev().collect::<String>())
}

/// The help box, sized from `HELP`: widest line plus border and padding by
/// line count plus border, both clamped to the area. The second value is how
/// many help lines are visible.
pub fn help_geometry(area: Rect) -> (Rect, usize) {
    let text = Text::from(HELP.as_str());
    let width = text.lines.iter().map(Line::width).max().unwrap_or(0) as u16 + 4;
    let height = text.lines.len() as u16 + 2;
    let rect = centered(area, width, height);
    (rect, rect.height.saturating_sub(2) as usize)
}

/// How far the help can scroll in an area of this size.
pub fn help_max_scroll(area: Rect) -> usize {
    let (_, visible) = help_geometry(area);
    HELP.lines().count().saturating_sub(visible)
}

fn draw_help(frame: &mut Frame, scroll: usize, palette: &TerminalPalette) {
    let (area, _) = help_geometry(frame.area());
    let scroll = scroll.min(help_max_scroll(frame.area())) as u16;
    frame.render_widget(Clear, area);
    let paragraph = Paragraph::new(HELP.as_str())
        .block(
            Block::bordered()
                .title("Help")
                .padding(Padding::horizontal(1)),
        )
        .style(box_style(palette))
        .scroll((scroll, 0));
    frame.render_widget(paragraph, area);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use rs_term_core::default_palette;
    use rs_term_core::{CellFlags, ScreenCursor};

    fn rows(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < buffer.area.width {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += (Line::from(symbol).width() as u16).max(1);
                }
                row
            })
            .collect()
    }

    #[test]
    fn a_two_cell_grid_cell_is_forced_to_two_columns() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
        let style = Style::default();
        put_cell(&mut buf, 0, 0, "\u{2460}", 2, style);
        put_cell(&mut buf, 2, 0, "\u{3042}", 2, style);
        put_cell(&mut buf, 4, 0, "a", 1, style);
        let forced = CellDiffOption::ForcedWidth(NonZeroU16::new(2).unwrap());
        assert_eq!(buf[(0, 0)].symbol(), "\u{2460}");
        assert_eq!(buf[(0, 0)].diff_option, forced);
        // A real wide character keeps working: still two columns.
        assert_eq!(buf[(2, 0)].symbol(), "\u{3042}");
        assert_eq!(buf[(2, 0)].diff_option, forced);
        assert_eq!(buf[(4, 0)].diff_option, CellDiffOption::None);
    }

    fn render_help(width: u16, height: u16, scroll: usize) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_help(frame, scroll, &default_palette()))
            .unwrap();
        rows(terminal.backend().buffer())
    }

    #[test]
    fn help_shows_every_line_on_a_tall_screen() {
        let screen = render_help(80, 40, 0);
        for line in HELP.lines().filter(|line| !line.trim().is_empty()) {
            assert!(
                screen.iter().any(|row| row.contains(line.trim_end())),
                "missing {line:?} in {screen:#?}"
            );
        }
        assert!(screen.iter().any(|row| row.contains("Esc closes")));
    }

    #[test]
    fn help_scrolls_when_the_frame_is_too_small() {
        let area = Rect::new(0, 0, 80, 10);
        let max = help_max_scroll(area);
        assert!(max > 0);
        let top = render_help(80, 10, 0);
        assert!(!top.iter().any(|row| row.contains("Esc closes")));
        let bottom = render_help(80, 10, max + 5);
        assert!(bottom.iter().any(|row| row.contains("Esc closes")));
        assert_eq!(help_max_scroll(Rect::new(0, 0, 80, 40)), 0);
    }

    #[test]
    fn fit_tail_keeps_the_end_and_never_splits_a_wide_char() {
        assert_eq!(fit_tail("abc", 5), "abc");
        assert_eq!(fit_tail("abcdef", 5), "...ef");
        assert_eq!(fit_tail("あいうえお", 7), "...えお");
        assert_eq!(fit_tail("あいうえお", 6), "...お");
        assert_eq!(fit_tail("abc", 0), "...");
    }

    #[test]
    fn a_long_modal_input_stays_on_one_line_with_its_tail_visible() {
        let long = format!("/very/long/{}/end.log█", "d".repeat(100));
        let body = ModalBody {
            title: "Start log",
            lines: vec![
                ("Path of the log file".into(), false),
                (format!("> {long}"), false),
            ],
            pinned: 2,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| draw_modal(frame, &body, &default_palette()))
            .unwrap();
        let screen = rows(terminal.backend().buffer());
        let row = screen
            .iter()
            .find(|row| row.contains("> ..."))
            .unwrap_or_else(|| panic!("{screen:#?}"));
        assert!(row.contains("/end.log█"), "{row:?}");
        assert!(Line::from(row.trim_end()).width() <= 80);
        assert_eq!(screen.iter().filter(|row| row.contains("ddd")).count(), 1);
    }

    fn picker_body(count: usize, selected: usize) -> ModalBody {
        let mut lines = vec![("> ".to_string(), false)];
        for index in 0..count {
            lines.push((format!("/dev/ttyS{index}"), index == selected));
        }
        ModalBody {
            title: "Port",
            lines,
            pinned: 1,
        }
    }

    fn render_modal(body: &ModalBody) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| draw_modal(frame, body, &default_palette()))
            .unwrap();
        rows(terminal.backend().buffer())
    }

    #[test]
    fn the_picker_scrolls_to_keep_the_selection_visible() {
        for selected in [0, 5, 12, 13, 14, 25, 39] {
            let screen = render_modal(&picker_body(40, selected));
            let want = format!("/dev/ttyS{selected} ");
            let hits: Vec<&String> = screen
                .iter()
                .filter(|row| format!("{} ", row.trim_end()).contains(&want))
                .collect();
            assert_eq!(hits.len(), 1, "selected {selected}: {screen:#?}");
            assert!(
                screen.iter().any(|row| row.contains("> ")),
                "the input line must stay: {screen:#?}"
            );
        }
    }

    #[test]
    fn a_short_picker_list_is_not_scrolled() {
        let screen = render_modal(&picker_body(3, 2));
        for index in 0..3 {
            assert!(screen
                .iter()
                .any(|row| row.contains(&format!("/dev/ttyS{index}"))));
        }
    }

    /// Borders and the input cursor are one cell on conhost (measured) and
    /// stay; every other UI character must be the same width in CJK mode.
    #[test]
    fn dialog_chrome_has_no_ambiguous_width_characters() {
        use unicode_width::UnicodeWidthChar;
        let mut screens = render_help(80, 24, 0);
        screens.extend(render_modal(&picker_body(3, 1)));
        let long = format!("> {}", "d".repeat(100));
        let body = ModalBody {
            title: "Start log",
            lines: vec![("Path of the log file".into(), false), (long, false)],
            pinned: 2,
        };
        screens.extend(render_modal(&body));
        for row in &screens {
            for ch in row.chars() {
                if (0x2500..=0x257F).contains(&(ch as u32)) || ch == '█' {
                    continue;
                }
                assert_eq!(ch.width(), ch.width_cjk(), "{ch:?} in {row:?}");
            }
        }
    }

    fn plain_cell(text: &str) -> ScreenCell {
        ScreenCell {
            text: text.into(),
            width: 1,
            fg: CellColor::Named(AnsiName::Foreground),
            bg: CellColor::Named(AnsiName::Background),
            flags: CellFlags::default(),
            selected: false,
            highlight: Highlight::None,
        }
    }

    /// A one-row, two-column grid with the cursor on column 0.
    fn snapshot(cursor: ScreenCursor) -> ScreenSnapshot {
        ScreenSnapshot {
            columns: 2,
            rows: 1,
            display_offset: 0,
            cells: vec![plain_cell("a"), plain_cell("b")],
            color_overrides: Vec::new(),
            default_fg: None,
            default_bg: None,
            cursor_color: None,
            cursor,
        }
    }

    fn cursor(shape: CursorKind) -> ScreenCursor {
        ScreenCursor {
            line: 0,
            column: 0,
            visible: true,
            shape,
            blinking: false,
        }
    }

    fn style_at(snap: &ScreenSnapshot, col: usize) -> Style {
        let palette = effective_palette(&default_palette(), snap);
        // As under a dialog: the cursor is drawn in its cell, never by the host.
        cell_style(
            &snap.cells[col],
            snap,
            0,
            col,
            &palette,
            cursor_mode(snap, true),
        )
    }

    #[test]
    fn a_match_is_halfway_to_the_selection_color_and_the_current_one_is_the_selection() {
        let theme = default_palette();
        let mut snap = snapshot(ScreenCursor {
            visible: false,
            ..cursor(CursorKind::Block)
        });
        snap.cells[0].highlight = Highlight::Current;
        snap.cells[1].highlight = Highlight::Match;
        assert_eq!(style_at(&snap, 0).bg, Some(rgb_color(theme.selection)));
        let blended = style_at(&snap, 1).bg;
        assert_eq!(
            blended,
            Some(rgb_color(blend(theme.background, theme.selection)))
        );
        assert_ne!(blended, Some(rgb_color(theme.selection)));
        assert_ne!(blended, Some(rgb_color(theme.background)));
        // A selection wins over a match.
        snap.cells[1].selected = true;
        assert_eq!(style_at(&snap, 1).bg, Some(rgb_color(theme.selection)));
    }

    #[test]
    fn the_pane_paints_the_highlighted_cells_only() {
        let theme = default_palette();
        let mut snap = snapshot(ScreenCursor {
            visible: false,
            ..cursor(CursorKind::Block)
        });
        snap.cells[1].highlight = Highlight::Current;
        let area = Rect::new(0, 0, 2, 1);
        let mut buf = Buffer::empty(area);
        render_pane(&snap, &theme, false, area, &mut buf, &mut None);
        assert_eq!(buf[(0, 0)].style().bg, Some(rgb_color(theme.background)));
        assert_eq!(buf[(1, 0)].style().bg, Some(rgb_color(theme.selection)));
        assert_eq!(buf[(1, 0)].symbol(), "b");
    }

    #[test]
    fn a_pane_narrower_than_the_grid_clips_a_wide_cell_to_a_blank() {
        let theme = default_palette();
        let mut snap = snapshot(ScreenCursor {
            visible: false,
            ..cursor(CursorKind::Block)
        });
        snap.cells[0] = plain_cell("あ");
        snap.cells[0].width = 2;
        snap.cells[1].width = 0;
        let area = Rect::new(0, 0, 1, 1);
        let mut buf = Buffer::empty(area);
        render_pane(&snap, &theme, false, area, &mut buf, &mut None);
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(0, 0)].diff_option, CellDiffOption::default());
    }

    #[test]
    fn dim_and_strike_become_modifiers() {
        let mut snap = snapshot(ScreenCursor {
            visible: false,
            ..cursor(CursorKind::Block)
        });
        snap.cells[0].flags.dim = true;
        snap.cells[1].flags.strike = true;
        assert_eq!(style_at(&snap, 0).add_modifier, Modifier::DIM);
        assert_eq!(style_at(&snap, 1).add_modifier, Modifier::CROSSED_OUT);
    }

    #[test]
    fn the_default_colors_the_device_set_replace_the_themes() {
        let theme = default_palette();
        let fg = Rgb { r: 1, g: 2, b: 3 };
        let bg = Rgb { r: 4, g: 5, b: 6 };
        let mut snap = snapshot(ScreenCursor {
            visible: false,
            ..cursor(CursorKind::Block)
        });
        let themed = style_at(&snap, 1);
        assert_eq!(themed.fg, Some(rgb_color(theme.foreground)));
        assert_eq!(themed.bg, Some(rgb_color(theme.background)));
        snap.default_fg = Some(fg);
        snap.default_bg = Some(bg);
        let set = style_at(&snap, 1);
        assert_eq!(set.fg, Some(rgb_color(fg)));
        assert_eq!(set.bg, Some(rgb_color(bg)));
        let palette = effective_palette(&theme, &snap);
        assert_eq!((palette.foreground, palette.background), (fg, bg));
        assert_eq!(palette.ansi, theme.ansi);
    }

    #[test]
    fn the_cursor_shape_decides_how_its_cell_is_drawn() {
        let block = style_at(&snapshot(cursor(CursorKind::Block)), 0);
        assert_eq!(block.add_modifier, Modifier::REVERSED);
        for shape in [CursorKind::Underline, CursorKind::Beam] {
            let style = style_at(&snapshot(cursor(shape)), 0);
            assert_eq!(style.add_modifier, Modifier::UNDERLINED, "{shape:?}");
        }
        // Only the cursor cell changes.
        let other = style_at(&snapshot(cursor(CursorKind::Underline)), 1);
        assert_eq!(other.add_modifier, Modifier::empty());
    }

    #[test]
    fn a_block_cursor_takes_the_color_the_device_set() {
        let color = Rgb {
            r: 200,
            g: 10,
            b: 20,
        };
        let mut snap = snapshot(cursor(CursorKind::Block));
        snap.cursor_color = Some(color);
        let style = style_at(&snap, 0);
        assert_eq!(style.bg, Some(rgb_color(color)));
        assert_eq!(style.fg, Some(rgb_color(default_palette().background)));
        assert_eq!(style.add_modifier, Modifier::empty());
    }

    #[test]
    fn the_cursor_is_hidden_when_scrolled_back_or_switched_off() {
        let mut snap = snapshot(cursor(CursorKind::Underline));
        snap.display_offset = 3;
        assert_eq!(style_at(&snap, 0).add_modifier, Modifier::empty());
        snap.display_offset = 0;
        snap.cursor.visible = false;
        assert_eq!(style_at(&snap, 0).add_modifier, Modifier::empty());
    }

    fn blinking(shape: CursorKind) -> ScreenCursor {
        ScreenCursor {
            blinking: true,
            ..cursor(shape)
        }
    }

    #[test]
    fn underline_and_beam_use_the_host_cursor_with_their_own_style() {
        let want = [
            (
                cursor(CursorKind::Underline),
                SetCursorStyle::SteadyUnderScore,
            ),
            (
                blinking(CursorKind::Underline),
                SetCursorStyle::BlinkingUnderScore,
            ),
            (cursor(CursorKind::Beam), SetCursorStyle::SteadyBar),
            (blinking(CursorKind::Beam), SetCursorStyle::BlinkingBar),
        ];
        for (cursor, style) in want {
            let snap = snapshot(cursor);
            assert_eq!(
                cursor_mode(&snap, false),
                CursorMode::Host(style),
                "{cursor:?}"
            );
        }
    }

    #[test]
    fn a_steady_block_is_drawn_and_a_blinking_one_uses_the_host_unless_colored() {
        let snap = snapshot(cursor(CursorKind::Block));
        assert_eq!(cursor_mode(&snap, false), CursorMode::Drawn);
        let mut snap = snapshot(blinking(CursorKind::Block));
        assert_eq!(
            cursor_mode(&snap, false),
            CursorMode::Host(SetCursorStyle::BlinkingBlock)
        );
        snap.cursor_color = Some(Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(cursor_mode(&snap, false), CursorMode::Drawn);
    }

    #[test]
    fn the_host_cursor_stays_hidden_when_scrolled_back_or_switched_off() {
        let mut snap = snapshot(cursor(CursorKind::Beam));
        snap.display_offset = 2;
        assert_eq!(cursor_mode(&snap, false), CursorMode::Hidden);
        snap.display_offset = 0;
        snap.cursor.visible = false;
        assert_eq!(cursor_mode(&snap, false), CursorMode::Hidden);
    }

    #[test]
    fn an_overlay_gets_a_drawn_cursor_instead_of_the_host_one() {
        for shape in [CursorKind::Underline, CursorKind::Beam] {
            let snap = snapshot(blinking(shape));
            assert_eq!(cursor_mode(&snap, true), CursorMode::Drawn, "{shape:?}");
        }
        let snap = snapshot(blinking(CursorKind::Block));
        assert_eq!(cursor_mode(&snap, true), CursorMode::Drawn);
    }

    #[test]
    fn a_host_cursor_leaves_its_cell_undrawn() {
        let snap = snapshot(cursor(CursorKind::Underline));
        let palette = effective_palette(&default_palette(), &snap);
        let mode = cursor_mode(&snap, false);
        let style = cell_style(&snap.cells[0], &snap, 0, 0, &palette, mode);
        assert_eq!(style.add_modifier, Modifier::empty());
    }

    #[test]
    fn the_host_cursor_goes_to_the_cursor_cell_inside_the_pane() {
        let mut snap = snapshot(cursor(CursorKind::Beam));
        snap.cursor.column = 1;
        let area = Rect::new(3, 2, 2, 1);
        assert_eq!(host_position(&snap, area), Some(Position::new(4, 2)));
        // A pane too small for the cursor leaves it hidden.
        assert_eq!(host_position(&snap, Rect::new(3, 2, 1, 1)), None);
        snap.cursor.line = 1;
        assert_eq!(host_position(&snap, area), None);
    }
}
