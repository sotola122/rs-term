use super::*;
use crate::codec::{Newline, ReceiveNewline, TransmitNewline};
use crate::theme::default_palette;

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
        default_palette(),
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
        default_palette(),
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
        default_palette(),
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

fn xterm_rgb(rgb: Rgb) -> String {
    format!(
        "rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}",
        rgb.r, rgb.g, rgb.b
    )
}

#[test]
fn cursor_shape_and_blink_follow_decscusr() {
    let mut screen = screen();
    let cursor = screen.snapshot().cursor;
    assert_eq!((cursor.shape, cursor.blinking), (CursorKind::Block, false));
    let cases: [(&[u8], CursorKind, bool); 6] = [
        (b"\x1b[5 q", CursorKind::Beam, true),
        (b"\x1b[6 q", CursorKind::Beam, false),
        (b"\x1b[3 q", CursorKind::Underline, true),
        (b"\x1b[4 q", CursorKind::Underline, false),
        (b"\x1b[1 q", CursorKind::Block, true),
        (b"\x1b[2 q", CursorKind::Block, false),
    ];
    for (bytes, shape, blinking) in cases {
        screen.apply_bytes(bytes);
        let cursor = screen.snapshot().cursor;
        assert_eq!(
            (cursor.shape, cursor.blinking),
            (shape, blinking),
            "{bytes:?}"
        );
        assert!(cursor.visible);
    }
    screen.apply_bytes(b"\x1b[?25l");
    assert!(!screen.snapshot().cursor.visible);
}

#[test]
fn osc_4_override_turns_a_named_cell_color_into_rgb() {
    let mut screen = screen();
    screen.apply_bytes(b"\x1b]4;1;rgb:ff/80/00\x07\x1b[31mR\x1b[32mG\x1b[38;5;1mI");
    let snap = screen.snapshot();
    let orange = Rgb {
        r: 255,
        g: 128,
        b: 0,
    };
    assert_eq!(snap.cells[0].fg, CellColor::Rgb(orange));
    assert_eq!(snap.cells[1].fg, CellColor::Named(AnsiName::Green));
    // An indexed color stays indexed; the snapshot carries its override.
    assert_eq!(snap.cells[2].fg, CellColor::Indexed(1));
    assert_eq!(snap.color_overrides[1], Some(orange));
    screen.apply_bytes(b"\x1b]104;1\x07\x1b[H\x1b[31mR");
    assert_eq!(
        screen.snapshot().cells[0].fg,
        CellColor::Named(AnsiName::Red)
    );
}

#[test]
fn osc_10_11_12_override_the_defaults_and_the_cursor() {
    let mut screen = screen();
    let snap = screen.snapshot();
    assert_eq!(
        (snap.default_fg, snap.default_bg, snap.cursor_color),
        (None, None, None)
    );
    screen.apply_bytes(b"\x1b]10;#102030\x07\x1b]11;#405060\x07\x1b]12;#708090\x07x");
    let snap = screen.snapshot();
    let fg = Rgb {
        r: 0x10,
        g: 0x20,
        b: 0x30,
    };
    let bg = Rgb {
        r: 0x40,
        g: 0x50,
        b: 0x60,
    };
    let cursor = Rgb {
        r: 0x70,
        g: 0x80,
        b: 0x90,
    };
    assert_eq!(snap.default_fg, Some(fg));
    assert_eq!(snap.default_bg, Some(bg));
    assert_eq!(snap.cursor_color, Some(cursor));
    // Text with the default colors paints with the overrides.
    assert_eq!(snap.cells[0].fg, CellColor::Rgb(fg));
    assert_eq!(snap.cells[0].bg, CellColor::Rgb(bg));
    assert_eq!(snap.cells[5].bg, CellColor::Rgb(bg));
}

#[test]
fn title_set_and_reset_are_reported_once() {
    let mut screen = screen();
    assert_eq!(screen.apply_bytes(b"text").title, None);
    let set = screen.apply_bytes(b"\x1b[22t\x1b]2;nexia\x07");
    assert_eq!(set.title, Some(Some("nexia".to_string())));
    assert_eq!(screen.apply_bytes(b"more").title, None);
    // Popping the saved (default) title resets it.
    let reset = screen.apply_bytes(b"\x1b[23t");
    assert_eq!(reset.title, Some(None));
}

#[test]
fn bell_is_reported_once_per_ring() {
    let mut screen = screen();
    assert!(!screen.apply_bytes(b"quiet").bell);
    assert!(screen.apply_bytes(b"\x07").bell);
    assert!(!screen.apply_bytes(b"after").bell);
}

#[test]
fn osc_52_store_reaches_the_outcome_and_load_is_never_answered() {
    let mut screen = screen();
    let store = screen.apply_bytes(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07");
    assert_eq!(store.clipboard, Some("hello world".to_string()));
    assert!(store.replies.is_empty());
    let load = screen.apply_bytes(b"\x1b]52;c;?\x07");
    assert_eq!(load.clipboard, None);
    assert!(load.replies.is_empty());
}

#[test]
fn color_queries_answer_the_current_color_with_the_same_terminator() {
    let palette = default_palette();
    let mut screen = screen();
    let answers: [(&[u8], String); 6] = [
        (
            b"\x1b]10;?\x07",
            format!("\x1b]10;{}\x07", xterm_rgb(palette.foreground)),
        ),
        (
            b"\x1b]11;?\x1b\\",
            format!("\x1b]11;{}\x1b\\", xterm_rgb(palette.background)),
        ),
        (
            b"\x1b]12;?\x07",
            format!("\x1b]12;{}\x07", xterm_rgb(palette.cursor)),
        ),
        (
            b"\x1b]4;1;?\x07",
            format!("\x1b]4;1;{}\x07", xterm_rgb(palette.ansi[1])),
        ),
        // The cube and gray ramp: 196 is 255,0,0 and 244 is 128.
        (
            b"\x1b]4;196;?\x07",
            format!("\x1b]4;196;{}\x07", xterm_rgb(Rgb { r: 255, g: 0, b: 0 })),
        ),
        (
            b"\x1b]4;244;?\x07",
            format!(
                "\x1b]4;244;{}\x07",
                xterm_rgb(Rgb {
                    r: 128,
                    g: 128,
                    b: 128
                })
            ),
        ),
    ];
    for (query, expected) in answers {
        let outcome = screen.apply_bytes(query);
        assert_eq!(outcome.replies, vec![expected.into_bytes()], "{query:?}");
    }
    screen.apply_bytes(b"\x1b]11;rgb:11/22/33\x07");
    let changed = screen.apply_bytes(b"\x1b]11;?\x07");
    assert_eq!(
        changed.replies,
        vec![b"\x1b]11;rgb:1111/2222/3333\x07".to_vec()]
    );
}

#[test]
fn a_query_answers_the_color_in_effect_when_it_was_asked() {
    let mut screen = screen();
    let outcome =
        screen.apply_bytes(b"\x1b]11;rgb:11/22/33\x07\x1b]11;?\x07\x1b]11;rgb:aa/bb/cc\x07");
    assert_eq!(
        outcome.replies,
        vec![b"\x1b]11;rgb:1111/2222/3333\x07".to_vec()]
    );
}

#[test]
fn modes_follow_the_private_mode_sequences() {
    let mut screen = screen();
    assert_eq!(screen.modes(), TermModes::default());
    screen.apply_bytes(b"\x1b[?1h\x1b=\x1b[?1004h\x1b[?2004h\x1b[?1000h");
    let modes = screen.modes();
    assert!(modes.app_cursor && modes.app_keypad);
    assert!(modes.focus_reporting && modes.bracketed_paste);
    assert_eq!(modes.mouse, MouseMode::Normal);
    assert_eq!(modes.mouse_encoding, MouseEncoding::Default);

    screen.apply_bytes(b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(screen.modes().mouse, MouseMode::ButtonEvent);
    assert_eq!(screen.modes().mouse_encoding, MouseEncoding::Sgr);
    screen.apply_bytes(b"\x1b[?1003h\x1b[?1005h");
    assert_eq!(screen.modes().mouse, MouseMode::AnyEvent);
    assert_eq!(screen.modes().mouse_encoding, MouseEncoding::Utf8);

    screen.apply_bytes(b"\x1b[?1l\x1b>\x1b[?1004l\x1b[?2004l\x1b[?1003l\x1b[?1005l");
    assert_eq!(screen.modes(), TermModes::default());
}

#[test]
fn alt_screen_mode_follows_the_alternate_screen_sequences() {
    let mut screen = screen();
    assert!(!screen.modes().alt_screen);
    screen.apply_bytes(b"\x1b[?1049h");
    assert!(screen.modes().alt_screen);
    screen.apply_bytes(b"\x1b[?1049l");
    assert!(!screen.modes().alt_screen);
}

#[test]
fn a_new_palette_answers_the_color_queries_that_follow() {
    let light = crate::theme::palette_by_name("light").unwrap();
    let mut screen = screen();
    screen.set_palette(light.clone());
    let outcome = screen.apply_bytes(b"\x1b]11;?\x07\x1b]10;?\x07");
    assert_eq!(
        outcome.replies,
        vec![
            format!("\x1b]11;{}\x07", xterm_rgb(light.background)).into_bytes(),
            format!("\x1b]10;{}\x07", xterm_rgb(light.foreground)).into_bytes(),
        ]
    );
}
