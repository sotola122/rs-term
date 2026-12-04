//! `alacritty_terminal::Term` plus the VTE processor.
//!
//! Bytes that reach the processor are already UTF-8. Shift_JIS never does.
//! There is one processor. Its handler is `Logged`, which forwards every
//! call to `Term` and, in the same call, records the characters and newlines
//! for the text log (§5.10, review R19). CSI and OSC do not call `input`.

mod color;
mod modes;
#[cfg(test)]
mod proptests;
mod reply;
mod search;
#[cfg(test)]
mod tests;
mod width;

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::COUNT;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, NamedColor, PrivateMode, Processor,
    Rgb as VteRgb, StandardCharset, TabulationClearMode,
};

use crate::codec::{Codec, Newline, NewlineConverter, SessionEncoding};
use crate::theme::TerminalPalette;

use color::map_color;
pub use color::{AnsiName, CellColor, Rgb};
pub use modes::{MouseEncoding, MouseMode, TermModes};
pub use reply::DeviceEvents;
use reply::{Events, ReplyListener};
pub use search::SearchStatus;
#[cfg(test)]
use width::is_ambiguous_wide;
use width::put_char;
pub use width::{ambiguous_wide_auto, AmbiguousWidth, ConsoleEnv};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellFlags {
    pub inverse: bool,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub strike: bool,
}

/// How a search marks a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Highlight {
    #[default]
    None,
    /// Part of a match.
    Match,
    /// Part of the current match.
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCell {
    pub text: String,
    pub width: u8,
    pub fg: CellColor,
    pub bg: CellColor,
    pub flags: CellFlags,
    pub selected: bool,
    pub highlight: Highlight,
}

impl ScreenCell {
    /// An empty cell, to be filled by `Screen::snapshot_into`.
    fn blank() -> Self {
        Self {
            text: String::new(),
            width: 1,
            fg: CellColor::Named(AnsiName::Foreground),
            bg: CellColor::Named(AnsiName::Background),
            flags: CellFlags::default(),
            selected: false,
            highlight: Highlight::None,
        }
    }
}

/// The cursor shape an application selected (DECSCUSR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Block,
    Underline,
    Beam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenCursor {
    pub line: i32,
    pub column: usize,
    pub visible: bool,
    pub shape: CursorKind,
    pub blinking: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenSnapshot {
    pub columns: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub cells: Vec<ScreenCell>,
    /// Indexed overrides from `Term::colors`, including 256/257/258 and dim.
    /// A named cell color with an override is already `CellColor::Rgb`; the
    /// indexed colors are resolved against this.
    pub color_overrides: Vec<Option<Rgb>>,
    /// The default foreground when the remote changed it (OSC 10).
    pub default_fg: Option<Rgb>,
    /// The default background when the remote changed it (OSC 11).
    pub default_bg: Option<Rgb>,
    /// The cursor color when the remote changed it (OSC 12).
    pub cursor_color: Option<Rgb>,
    pub cursor: ScreenCursor,
}

/// The viewport's size and how far it is scrolled back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    pub columns: usize,
    pub rows: usize,
    pub display_offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextAtom {
    Char(char),
    Cr,
    Lf,
    Bs,
    Tab,
}

pub(crate) struct ApplyOutcome {
    pub text: Vec<TextAtom>,
    pub replies: Vec<Vec<u8>>,
    pub notes: Vec<String>,
    /// A new window title; `Some(None)` resets it.
    pub title: Option<Option<String>>,
    pub bell: bool,
    /// OSC 52 text to store in the clipboard.
    pub clipboard: Option<String>,
}

struct Size {
    columns: usize,
    screen_lines: usize,
}

impl Dimensions for Size {
    fn columns(&self) -> usize {
        self.columns
    }
    fn screen_lines(&self) -> usize {
        self.screen_lines
    }
    fn total_lines(&self) -> usize {
        self.screen_lines
    }
}

/// G0 to G3 and the active set, so the log maps DEC line drawing the same
/// way `Term` does.
#[derive(Clone, Copy, Default)]
struct Charsets {
    sets: [StandardCharset; 4],
    active: usize,
}

impl Charsets {
    fn map(&self, c: char) -> char {
        self.sets[self.active].map(c)
    }
}

fn charset_slot(index: CharsetIndex) -> usize {
    match index {
        CharsetIndex::G0 => 0,
        CharsetIndex::G1 => 1,
        CharsetIndex::G2 => 2,
        CharsetIndex::G3 => 3,
    }
}

/// The handler `Processor::advance` drives. Every call goes to `Term`; the
/// text calls are also appended to `out` in the same order.
struct Logged<'a> {
    term: &'a mut Term<ReplyListener>,
    out: &'a mut Vec<TextAtom>,
    charsets: &'a mut Charsets,
    events: &'a RefCell<Events>,
    palette: &'a TerminalPalette,
    wide: bool,
}

macro_rules! forward {
    ($( fn $name:ident(&mut self $(, $arg:ident : $ty:ty)* ); )*) => {
        $(
            fn $name(&mut self $(, $arg: $ty)*) {
                <Term<ReplyListener> as Handler>::$name(self.term $(, $arg)*)
            }
        )*
    };
}

impl Handler for Logged<'_> {
    fn input(&mut self, c: char) {
        self.out.push(TextAtom::Char(self.charsets.map(c)));
        put_char(self.term, c, self.wide);
    }
    fn carriage_return(&mut self) {
        self.out.push(TextAtom::Cr);
        self.term.carriage_return();
    }
    fn linefeed(&mut self) {
        self.out.push(TextAtom::Lf);
        self.term.linefeed();
    }
    fn newline(&mut self) {
        self.out.push(TextAtom::Lf);
        self.term.newline();
    }
    fn backspace(&mut self) {
        self.out.push(TextAtom::Bs);
        self.term.backspace();
    }
    fn put_tab(&mut self, count: u16) {
        for _ in 0..count {
            self.out.push(TextAtom::Tab);
        }
        self.term.put_tab(count);
    }
    fn set_active_charset(&mut self, index: CharsetIndex) {
        self.charsets.active = charset_slot(index);
        self.term.set_active_charset(index);
    }
    fn configure_charset(&mut self, index: CharsetIndex, charset: StandardCharset) {
        self.charsets.sets[charset_slot(index)] = charset;
        self.term.configure_charset(index, charset);
    }
    fn reset_state(&mut self) {
        *self.charsets = Charsets::default();
        self.term.reset_state();
    }

    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        self.term.dynamic_color_sequence(prefix, index, terminator);
        // Answer now, so a later color change in the same chunk does not
        // alter the answer.
        self.events
            .borrow_mut()
            .answer_color_queries(self.term.colors(), self.palette);
    }

    // `Term` leaves set_mouse_cursor_icon, set_modify_other_keys,
    // report_modify_other_keys and set_scp at the trait defaults (no-ops), so
    // they are not forwarded.
    forward! {
        fn set_title(&mut self, title: Option<String>);
        fn set_cursor_style(&mut self, style: Option<CursorStyle>);
        fn set_cursor_shape(&mut self, shape: CursorShape);
        fn goto(&mut self, line: i32, col: usize);
        fn goto_line(&mut self, line: i32);
        fn goto_col(&mut self, col: usize);
        fn insert_blank(&mut self, count: usize);
        fn move_up(&mut self, count: usize);
        fn move_down(&mut self, count: usize);
        fn identify_terminal(&mut self, intermediate: Option<char>);
        fn device_status(&mut self, arg: usize);
        fn move_forward(&mut self, col: usize);
        fn move_backward(&mut self, col: usize);
        fn move_down_and_cr(&mut self, row: usize);
        fn move_up_and_cr(&mut self, row: usize);
        fn bell(&mut self);
        fn substitute(&mut self);
        fn set_horizontal_tabstop(&mut self);
        fn scroll_up(&mut self, count: usize);
        fn scroll_down(&mut self, count: usize);
        fn insert_blank_lines(&mut self, count: usize);
        fn delete_lines(&mut self, count: usize);
        fn erase_chars(&mut self, count: usize);
        fn delete_chars(&mut self, count: usize);
        fn move_backward_tabs(&mut self, count: u16);
        fn move_forward_tabs(&mut self, count: u16);
        fn save_cursor_position(&mut self);
        fn restore_cursor_position(&mut self);
        fn clear_line(&mut self, mode: LineClearMode);
        fn clear_screen(&mut self, mode: ClearMode);
        fn clear_tabs(&mut self, mode: TabulationClearMode);
        fn set_tabs(&mut self, interval: u16);
        fn reverse_index(&mut self);
        fn terminal_attribute(&mut self, attr: Attr);
        fn set_mode(&mut self, mode: Mode);
        fn unset_mode(&mut self, mode: Mode);
        fn report_mode(&mut self, mode: Mode);
        fn set_private_mode(&mut self, mode: PrivateMode);
        fn unset_private_mode(&mut self, mode: PrivateMode);
        fn report_private_mode(&mut self, mode: PrivateMode);
        fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>);
        fn set_keypad_application_mode(&mut self);
        fn unset_keypad_application_mode(&mut self);
        fn set_color(&mut self, index: usize, color: VteRgb);
        fn reset_color(&mut self, index: usize);
        fn clipboard_store(&mut self, clipboard: u8, data: &[u8]);
        fn clipboard_load(&mut self, clipboard: u8, terminator: &str);
        fn decaln(&mut self);
        fn push_title(&mut self);
        fn pop_title(&mut self);
        fn text_area_size_pixels(&mut self);
        fn text_area_size_chars(&mut self);
        fn set_hyperlink(&mut self, link: Option<Hyperlink>);
        fn report_keyboard_mode(&mut self);
        fn push_keyboard_mode(&mut self, mode: KeyboardModes);
        fn pop_keyboard_modes(&mut self, to_pop: u16);
        fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
    }
}

/// The narrowest grid. `alacritty_terminal` hangs resizing a grid that holds
/// a wide character to one column and panics writing one there, so a pane
/// narrower than this still gets a grid of this width (the view clips it).
const MIN_COLUMNS: usize = 2;

pub(crate) struct Screen {
    term: Term<ReplyListener>,
    parser: Processor,
    charsets: Charsets,
    codec: Codec,
    newlines: NewlineConverter,
    events: Rc<RefCell<Events>>,
    palette: TerminalPalette,
    columns: usize,
    rows: usize,
    wide: bool,
    search: Option<search::SearchState>,
    /// Counts the calls that change the grid, so a search knows its matches
    /// are stale.
    content_gen: u64,
}

impl Screen {
    pub(crate) fn new(
        columns: usize,
        rows: usize,
        scrollback: usize,
        encoding: SessionEncoding,
        newline: Newline,
        wide: bool,
        palette: TerminalPalette,
    ) -> Self {
        let columns = columns.max(MIN_COLUMNS);
        let rows = rows.max(1);
        let events = Rc::new(RefCell::new(Events::default()));
        let config = Config {
            scrolling_history: scrollback,
            // Only stores reach the frontend; `Term` still refuses loads.
            osc52: Osc52::OnlyCopy,
            kitty_keyboard: false,
            ..Config::default()
        };
        let term = Term::new(
            config,
            &Size {
                columns,
                screen_lines: rows,
            },
            ReplyListener {
                events: Rc::clone(&events),
            },
        );
        Self {
            term,
            parser: Processor::new(),
            charsets: Charsets::default(),
            codec: Codec::new(encoding),
            newlines: NewlineConverter::new(newline.receive),
            events,
            palette,
            columns,
            rows,
            wide,
            search: None,
            content_gen: 0,
        }
    }

    pub(crate) fn apply_bytes(&mut self, bytes: &[u8]) -> ApplyOutcome {
        let decoded = self.codec.push(bytes);
        self.feed_utf8(&decoded)
    }

    /// End of a connection: an incomplete lead becomes U+FFFD, and the parser
    /// forgets a half escape sequence. The charset state stays, because `Term`
    /// keeps it too.
    pub(crate) fn finish_stream(&mut self) -> ApplyOutcome {
        let flushed = self.codec.reset();
        let converted = self.newlines.push(&flushed);
        let outcome = self.feed_converted(&converted);
        self.parser = Processor::new();
        outcome
    }

    pub(crate) fn set_encoding(&mut self, encoding: SessionEncoding) -> ApplyOutcome {
        let flushed = self.codec.set_encoding(encoding);
        self.feed_utf8(&flushed)
    }

    pub(crate) fn set_newline(&mut self, newline: Newline) {
        self.newlines.set_mode(newline.receive);
    }

    /// Replace the theme palette that color queries (OSC 4, 10, 11, 12)
    /// answer with. Colors the remote set itself still win.
    pub(crate) fn set_palette(&mut self, palette: TerminalPalette) {
        self.palette = palette;
    }

    fn feed_utf8(&mut self, decoded: &[u8]) -> ApplyOutcome {
        let converted = self.newlines.push(decoded);
        self.feed_converted(&converted)
    }

    fn feed_converted(&mut self, converted: &[u8]) -> ApplyOutcome {
        self.content_gen += 1;
        let mut text = Vec::new();
        let mut handler = Logged {
            term: &mut self.term,
            out: &mut text,
            charsets: &mut self.charsets,
            events: &self.events,
            palette: &self.palette,
            wide: self.wide,
        };
        self.parser.advance(&mut handler, converted);
        let mut events = self.events.borrow_mut();
        ApplyOutcome {
            text,
            replies: std::mem::take(&mut events.replies),
            notes: std::mem::take(&mut events.notes),
            title: events.title.take(),
            bell: std::mem::take(&mut events.bell),
            clipboard: events.clipboard.take(),
        }
    }

    /// Local echo. This does not touch the receive codec or the text log.
    pub(crate) fn echo_text(&mut self, text: &str) {
        self.content_gen += 1;
        for ch in text.chars() {
            put_char(&mut self.term, ch, self.wide);
        }
    }

    pub(crate) fn echo_newline(&mut self) {
        self.content_gen += 1;
        self.term.carriage_return();
        self.term.linefeed();
    }

    pub(crate) fn resize(&mut self, columns: usize, rows: usize) {
        let columns = columns.max(MIN_COLUMNS);
        let rows = rows.max(1);
        if columns == self.columns && rows == self.rows {
            return;
        }
        self.content_gen += 1;
        self.columns = columns;
        self.rows = rows;
        self.term.resize(Size {
            columns,
            screen_lines: rows,
        });
    }

    /// The modes that decide what keys, mouse and focus send.
    pub(crate) fn modes(&self) -> TermModes {
        TermModes::from_term(*self.term.mode())
    }

    pub(crate) fn bracketed_paste(&self) -> bool {
        self.modes().bracketed_paste
    }

    pub(crate) fn scroll_lines(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    pub(crate) fn scroll_page(&mut self, up: bool) {
        self.term
            .scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    pub(crate) fn scroll_top(&mut self) {
        self.term.scroll_display(Scroll::Top);
    }

    pub(crate) fn scroll_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    pub(crate) fn select_clear(&mut self) {
        self.term.selection = None;
    }

    pub(crate) fn select_start(&mut self, line: i32, column: usize) {
        let column = column.min(self.columns.saturating_sub(1));
        self.term.selection = Some(Selection::new(
            SelectionType::Simple,
            Point::new(Line(line), Column(column)),
            Side::Left,
        ));
    }

    pub(crate) fn select_update(&mut self, line: i32, column: usize) {
        let column = column.min(self.columns.saturating_sub(1));
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(Point::new(Line(line), Column(column)), Side::Right);
        }
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    pub(crate) fn snapshot(&self) -> ScreenSnapshot {
        let mut snapshot = ScreenSnapshot::default();
        self.snapshot_into(&mut snapshot);
        snapshot
    }

    /// Fill `out` with the viewport. The cells (and their text) of an earlier
    /// fill are reused, so a steady-size screen allocates nothing.
    pub(crate) fn snapshot_into(&self, out: &mut ScreenSnapshot) {
        let content = self.term.renderable_content();
        let colors = content.colors;
        let mut used = 0;
        for indexed in content.display_iter {
            let cell = indexed.cell;
            if used == out.cells.len() {
                out.cells.push(ScreenCell::blank());
            }
            let slot = &mut out.cells[used];
            used += 1;
            slot.text.clear();
            slot.text.push(cell.c);
            if let Some(extra) = cell.zerowidth() {
                slot.text.extend(extra.iter().copied());
            }
            slot.width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                0
            } else {
                1
            };
            slot.selected = content
                .selection
                .as_ref()
                .is_some_and(|range| range.contains(indexed.point));
            slot.highlight = Highlight::None;
            slot.fg = map_color(cell.fg, colors);
            slot.bg = map_color(cell.bg, colors);
            slot.flags = CellFlags {
                inverse: cell.flags.contains(Flags::INVERSE),
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                dim: cell.flags.contains(Flags::DIM),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
        }
        out.cells.truncate(used);
        self.mark_matches(&mut out.cells);
        out.color_overrides.clear();
        out.color_overrides
            .extend((0..COUNT).map(|index| colors[index].map(Rgb::from)));
        let style = self.term.cursor_style();
        out.columns = self.columns;
        out.rows = self.rows;
        out.display_offset = content.display_offset;
        out.default_fg = colors[NamedColor::Foreground].map(Rgb::from);
        out.default_bg = colors[NamedColor::Background].map(Rgb::from);
        out.cursor_color = colors[NamedColor::Cursor].map(Rgb::from);
        out.cursor = ScreenCursor {
            line: content.cursor.point.line.0,
            column: content.cursor.point.column.0,
            visible: content.cursor.shape != CursorShape::Hidden,
            shape: match style.shape {
                CursorShape::Underline => CursorKind::Underline,
                CursorShape::Beam => CursorKind::Beam,
                _ => CursorKind::Block,
            },
            blinking: style.blinking,
        };
    }

    /// The viewport's size and scroll position, without building a snapshot.
    pub(crate) fn viewport(&self) -> Viewport {
        Viewport {
            columns: self.columns,
            rows: self.rows,
            display_offset: self.term.grid().display_offset(),
        }
    }

    #[cfg(test)]
    pub(crate) fn visible_rows(&self) -> Vec<String> {
        let snap = self.snapshot();
        let mut rows = vec![String::new(); snap.rows];
        for (index, cell) in snap.cells.iter().enumerate() {
            let row = index / snap.columns.max(1);
            if row >= rows.len() || cell.width == 0 {
                continue;
            }
            rows[row].push_str(&cell.text);
        }
        rows.into_iter()
            .map(|row| row.trim_end().to_string())
            .collect()
    }
}
