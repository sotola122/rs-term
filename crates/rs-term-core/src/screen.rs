//! `alacritty_terminal::Term` plus the VTE processor.
//!
//! Bytes that reach the processor are already UTF-8. Shift_JIS never does.
//! There is one processor. Its handler is `Logged`, which forwards every
//! call to `Term` and, in the same call, records the characters and newlines
//! for the text log (§5.10, review R19). CSI and OSC do not call `input`.

mod color;
mod reply;
#[cfg(test)]
mod tests;
mod width;

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    self, Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink,
    KeyboardModes, KeyboardModesApplyBehavior, LineClearMode, Mode, PrivateMode, Processor,
    Rgb as VteRgb, StandardCharset, TabulationClearMode,
};

use crate::codec::{Codec, Newline, NewlineConverter, SessionEncoding};

use color::map_color;
pub use color::{AnsiName, CellColor, Rgb};
use reply::ReplyListener;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCell {
    pub text: String,
    pub width: u8,
    pub fg: CellColor,
    pub bg: CellColor,
    pub flags: CellFlags,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenCursor {
    pub line: i32,
    pub column: usize,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenSnapshot {
    pub columns: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub cells: Vec<ScreenCell>,
    /// Indexed overrides from `Term::colors`, including 256/257/258 and dim.
    pub color_overrides: Vec<Option<Rgb>>,
    pub cursor: ScreenCursor,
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
        fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str);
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

pub(crate) struct Screen {
    term: Term<ReplyListener>,
    parser: Processor,
    charsets: Charsets,
    codec: Codec,
    newlines: NewlineConverter,
    replies: Rc<RefCell<Vec<Vec<u8>>>>,
    notes: Rc<RefCell<Vec<String>>>,
    columns: usize,
    rows: usize,
    wide: bool,
}

impl Screen {
    pub(crate) fn new(
        columns: usize,
        rows: usize,
        scrollback: usize,
        encoding: SessionEncoding,
        newline: Newline,
        wide: bool,
    ) -> Self {
        let columns = columns.max(1);
        let rows = rows.max(1);
        let replies = Rc::new(RefCell::new(Vec::new()));
        let notes = Rc::new(RefCell::new(Vec::new()));
        let config = Config {
            scrolling_history: scrollback,
            osc52: Osc52::Disabled,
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
                replies: Rc::clone(&replies),
                notes: Rc::clone(&notes),
            },
        );
        Self {
            term,
            parser: Processor::new(),
            charsets: Charsets::default(),
            codec: Codec::new(encoding),
            newlines: NewlineConverter::new(newline.receive),
            replies,
            notes,
            columns,
            rows,
            wide,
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

    fn feed_utf8(&mut self, decoded: &[u8]) -> ApplyOutcome {
        let converted = self.newlines.push(decoded);
        self.feed_converted(&converted)
    }

    fn feed_converted(&mut self, converted: &[u8]) -> ApplyOutcome {
        let mut text = Vec::new();
        let mut handler = Logged {
            term: &mut self.term,
            out: &mut text,
            charsets: &mut self.charsets,
            wide: self.wide,
        };
        self.parser.advance(&mut handler, converted);
        ApplyOutcome {
            text,
            replies: self.replies.borrow_mut().drain(..).collect(),
            notes: self.notes.borrow_mut().drain(..).collect(),
        }
    }

    /// Local echo. This does not touch the receive codec or the text log.
    pub(crate) fn echo_text(&mut self, text: &str) {
        for ch in text.chars() {
            put_char(&mut self.term, ch, self.wide);
        }
    }

    pub(crate) fn echo_newline(&mut self) {
        self.term.carriage_return();
        self.term.linefeed();
    }

    pub(crate) fn resize(&mut self, columns: usize, rows: usize) {
        let columns = columns.max(1);
        let rows = rows.max(1);
        if columns == self.columns && rows == self.rows {
            return;
        }
        self.columns = columns;
        self.rows = rows;
        self.term.resize(Size {
            columns,
            screen_lines: rows,
        });
    }

    pub(crate) fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    pub(crate) fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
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
        let content = self.term.renderable_content();
        let mut cells = Vec::new();
        for indexed in content.display_iter {
            let cell = indexed.cell;
            let mut text = String::new();
            text.push(cell.c);
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter().copied());
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                0
            } else {
                1
            };
            let selected = content
                .selection
                .as_ref()
                .is_some_and(|range| range.contains(indexed.point));
            cells.push(ScreenCell {
                text,
                width,
                fg: map_color(cell.fg),
                bg: map_color(cell.bg),
                flags: CellFlags {
                    inverse: cell.flags.contains(Flags::INVERSE),
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    dim: cell.flags.contains(Flags::DIM),
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                    strike: cell.flags.contains(Flags::STRIKEOUT),
                },
                selected,
            });
        }
        let mut color_overrides = Vec::with_capacity(269);
        for index in 0..269 {
            color_overrides.push(content.colors[index].map(|rgb| Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            }));
        }
        let shape_hidden = content.cursor.shape == ansi::CursorShape::Hidden;
        ScreenSnapshot {
            columns: self.columns,
            rows: self.rows,
            display_offset: content.display_offset,
            cells,
            color_overrides,
            cursor: ScreenCursor {
                line: content.cursor.point.line.0,
                column: content.cursor.point.column.0,
                visible: !shape_hidden,
            },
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
