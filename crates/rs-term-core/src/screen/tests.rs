use super::*;
use crate::codec::{Newline, ReceiveNewline, TransmitNewline};

fn screen_with(columns: usize, wide: bool) -> Screen {
    Screen::new(
        columns,
        24,
        1000,
        SessionEncoding::Utf8,
        Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        wide,
    )
}

fn screen() -> Screen {
    screen_with(80, false)
}

#[test]
fn hello_crlf_is_visible_without_a_port() {
    let mut screen = screen();
    screen.apply_bytes(b"hello\r\n");
    assert_eq!(screen.visible_rows()[0], "hello");
}

#[test]
fn auto_newline_keeps_a_redrawn_prompt_on_one_row() {
    let mut screen = Screen::new(
        80,
        24,
        1000,
        SessionEncoding::Utf8,
        Newline {
            receive: ReceiveNewline::Auto,
            transmit: TransmitNewline::Cr,
        },
        false,
    );
    screen.apply_bytes(b"line one\r\nline two\nnexia> ");
    let mut typed = String::new();
    for ch in "serial".chars() {
        typed.push(ch);
        let redraw = format!("\rnexia> {typed}\x1b[0K\r\x1b[{}C", 7 + typed.len());
        screen.apply_bytes(redraw.as_bytes());
    }
    let rows = screen.visible_rows();
    assert_eq!(&rows[..3], ["line one", "line two", "nexia> serial"]);
    assert!(rows[3..].iter().all(|row| row.is_empty()));
}

#[test]
fn sgr_red_then_reset() {
    let mut screen = screen();
    screen.apply_bytes(b"\x1b[31mR\x1b[0mD");
    let snap = screen.snapshot();
    assert_eq!(snap.cells[0].text, "R");
    assert_eq!(snap.cells[0].fg, CellColor::Named(AnsiName::Red));
    assert_eq!(snap.cells[1].fg, CellColor::Named(AnsiName::Foreground));
}

#[test]
fn wide_character_occupies_two_cells() {
    let mut screen = screen();
    screen.apply_bytes("あ".as_bytes());
    let snap = screen.snapshot();
    assert_eq!(snap.cells[0].text, "あ");
    assert_eq!(snap.cells[0].width, 2);
    assert_eq!(snap.cells[1].width, 0);
}

#[test]
fn combining_mark_stays_on_the_cell() {
    let mut screen = screen();
    screen.apply_bytes("e\u{0301}".as_bytes());
    let snap = screen.snapshot();
    assert!(snap.cells[0].text.contains('e'));
    assert!(snap.cells[0].text.contains('\u{0301}'));
    assert_eq!(snap.cells[0].width, 1);
}

#[test]
fn primary_da_and_status_are_ascii_replies() {
    let mut screen = screen();
    let da = screen.apply_bytes(b"\x1b[c");
    assert_eq!(da.replies, vec![b"\x1b[?6c".to_vec()]);
    let status = screen.apply_bytes(b"\x1b[5n");
    assert_eq!(status.replies, vec![b"\x1b[0n".to_vec()]);
}

#[test]
fn alt_screen_switch_restores_primary_text() {
    let mut screen = screen();
    screen.apply_bytes(b"primary");
    screen.apply_bytes(b"\x1b[?1049h");
    screen.apply_bytes(b"alternate");
    let alt = screen.visible_rows()[0].trim().to_string();
    screen.apply_bytes(b"\x1b[?1049l");
    let primary = screen.visible_rows()[0].trim().to_string();
    // Term clears the alternate screen on entry and restores the primary
    // grid on exit. The expectation follows Term, not a pixel match with
    // Tera Term.
    assert_eq!(alt, "alternate");
    assert_eq!(primary, "primary");
}

#[test]
fn shift_jis_escape_is_a_cursor_command_not_a_prolonged_sound() {
    let mut screen = Screen::new(
        80,
        24,
        100,
        SessionEncoding::ShiftJis,
        Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        false,
    );
    screen.apply_bytes(&[0x81, 0x1B, 0x5B, 0x48]);
    let row = &screen.visible_rows()[0];
    assert!(row.contains('\u{FFFD}'));
    assert!(!row.contains('ー'), "{row}");
}

#[test]
fn the_ambiguous_rule_follows_unicode_width() {
    for c in ['\u{2460}', '\u{00B0}', '\u{00D7}', '\u{03B1}', '\u{2605}'] {
        assert!(is_ambiguous_wide(c), "{c:?}");
    }
    // Box drawing and blocks stay narrow; ASCII and Latin-1 letters
    // are narrow in both tables; CJK is wide in both (not ambiguous).
    for c in [
        '\u{2500}', '\u{2502}', '\u{2588}', '\u{259F}', 'A', '\u{00E9}',
    ] {
        assert!(!is_ambiguous_wide(c), "{c:?}");
    }
    for c in ['\u{3042}', '\u{6F22}', '\u{FF21}'] {
        assert!(!is_ambiguous_wide(c), "{c:?}");
    }
}

#[test]
fn an_ambiguous_char_takes_two_cells_and_keeps_its_identity() {
    let mut screen = screen_with(80, true);
    screen.apply_bytes("a\u{2460}b".as_bytes());
    let snap = screen.snapshot();
    assert_eq!(snap.cells[1].text, "\u{2460}");
    assert_eq!(snap.cells[1].width, 2);
    assert_eq!(snap.cells[2].width, 0);
    assert_eq!(snap.cells[3].text, "b");
    assert_eq!(snap.cursor.column, 4);
    assert_eq!(screen.visible_rows()[0], "a\u{2460}b");
}

#[test]
fn mode_off_leaves_ambiguous_chars_narrow() {
    let mut screen = screen_with(80, false);
    screen.apply_bytes("a\u{2460}b".as_bytes());
    let snap = screen.snapshot();
    assert_eq!(snap.cells[1].width, 1);
    assert_eq!(snap.cells[2].text, "b");
    assert_eq!(snap.cursor.column, 3);
}

#[test]
fn real_wide_characters_are_unchanged_in_either_mode() {
    for wide in [false, true] {
        let mut screen = screen_with(80, wide);
        screen.apply_bytes("\u{3042}x".as_bytes());
        let snap = screen.snapshot();
        assert_eq!(snap.cells[0].text, "\u{3042}");
        assert_eq!(snap.cells[0].width, 2);
        assert_eq!(snap.cells[2].text, "x");
    }
}

#[test]
fn a_wide_ambiguous_char_in_the_last_column_wraps_whole() {
    let mut screen = screen_with(10, true);
    screen.apply_bytes("123456789\u{2460}z".as_bytes());
    let snap = screen.snapshot();
    let row1 = &snap.cells[10..20];
    assert_eq!(row1[0].text, "\u{2460}");
    assert_eq!(row1[0].width, 2);
    assert_eq!(row1[1].width, 0);
    assert_eq!(row1[2].text, "z");
    // The last cell of row 0 is a leading spacer, not the character.
    assert_eq!(snap.cells[9].width, 0);
    assert_eq!(screen.visible_rows()[0], "123456789");
}

#[test]
fn a_pair_that_ends_the_row_exactly_keeps_the_real_char() {
    let mut screen = screen_with(10, true);
    screen.apply_bytes("12345678\u{2460}".as_bytes());
    let snap = screen.snapshot();
    assert_eq!(snap.cells[8].text, "\u{2460}");
    assert_eq!(snap.cells[8].width, 2);
    assert_eq!(snap.cells[9].width, 0);
    screen.apply_bytes(b"z");
    assert_eq!(screen.snapshot().cells[10].text, "z");
}

#[test]
fn copied_text_has_the_real_chars_and_no_spacers() {
    let mut screen = screen_with(20, true);
    screen.apply_bytes("a\u{2460}\u{00B0}b".as_bytes());
    screen.select_start(0, 0);
    screen.select_update(0, 5);
    assert_eq!(
        screen.selected_text().unwrap().trim_end(),
        "a\u{2460}\u{00B0}b"
    );
}

#[test]
fn the_log_atoms_and_echo_keep_the_real_char() {
    let mut screen = screen_with(20, true);
    let outcome = screen.apply_bytes("\u{2460}".as_bytes());
    assert_eq!(outcome.text, vec![TextAtom::Char('\u{2460}')]);
    screen.echo_text("\u{00D7}");
    assert_eq!(screen.visible_rows()[0], "\u{2460}\u{00D7}");
    assert_eq!(screen.snapshot().cells[2].width, 2);
}

#[test]
fn auto_follows_the_console() {
    let env = |windows, visible, page| ConsoleEnv {
        windows,
        visible_console_window: visible,
        code_page: page,
    };
    for page in [932, 936, 949, 950] {
        assert!(ambiguous_wide_auto(&env(true, true, Some(page))));
    }
    assert!(!ambiguous_wide_auto(&env(true, true, Some(437))));
    assert!(!ambiguous_wide_auto(&env(true, true, Some(65001))));
    assert!(!ambiguous_wide_auto(&env(true, true, None)));
    // A hidden console window is a ConPTY host (or no console at all).
    assert!(!ambiguous_wide_auto(&env(true, false, Some(932))));
    assert!(!ambiguous_wide_auto(&env(false, true, Some(932))));
}

#[test]
fn the_setting_parses_and_fixed_values_ignore_the_console() {
    assert_eq!(AmbiguousWidth::parse("1"), Some(AmbiguousWidth::One));
    assert_eq!(AmbiguousWidth::parse("2"), Some(AmbiguousWidth::Two));
    assert_eq!(AmbiguousWidth::parse("AUTO"), Some(AmbiguousWidth::Auto));
    assert_eq!(AmbiguousWidth::parse("3"), None);
    assert!(!AmbiguousWidth::One.resolve());
    assert!(AmbiguousWidth::Two.resolve());
}
