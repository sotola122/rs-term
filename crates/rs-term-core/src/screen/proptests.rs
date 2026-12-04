//! Properties of the screen: whatever a device sends and whatever the user
//! does to the viewport, nothing panics and the snapshot stays well formed;
//! the result does not depend on how the bytes were cut into reads.

use proptest::prelude::*;

use super::*;
use crate::codec::{ReceiveNewline, TransmitNewline};
use crate::proptest_config::{config, split, terminal_stream};
use crate::theme::default_palette;

fn new_screen(
    columns: usize,
    rows: usize,
    scrollback: usize,
    encoding: SessionEncoding,
    receive: ReceiveNewline,
    wide: bool,
) -> Screen {
    Screen::new(
        columns,
        rows,
        scrollback,
        encoding,
        Newline {
            receive,
            transmit: TransmitNewline::Cr,
        },
        wide,
        default_palette(),
    )
}

fn encoding() -> impl Strategy<Value = SessionEncoding> {
    prop::sample::select(vec![SessionEncoding::Utf8, SessionEncoding::ShiftJis])
}

fn receive() -> impl Strategy<Value = ReceiveNewline> {
    prop::sample::select(vec![
        ReceiveNewline::Cr,
        ReceiveNewline::CrLf,
        ReceiveNewline::Lf,
        ReceiveNewline::Auto,
    ])
}

fn query() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-e. ]{0,4}",
        "re:[a-e.*+?()\\[\\]|^$\\\\{}0-9-]{0,8}",
        prop::sample::select(vec![
            "needle".to_string(),
            "re:".to_string(),
            "re:(".to_string(),
            "re:.*".to_string(),
            "re:.".to_string(),
            "re:[a-".to_string(),
            "re:x{1000}".to_string(),
            "re:(a*)*b".to_string(),
            "re:\\w+".to_string(),
            "re:(?-i)A".to_string(),
            "re:^$".to_string(),
        ]),
    ]
}

/// What happens to a screen besides output arriving.
#[derive(Debug, Clone)]
enum Op {
    Bytes(Vec<u8>),
    Finish,
    Resize(usize, usize),
    SetEncoding(SessionEncoding),
    SetNewline(ReceiveNewline),
    Scroll(i32),
    ScrollPage(bool),
    ScrollTop,
    ScrollBottom,
    SelectStart(i32, usize),
    SelectUpdate(i32, usize),
    SelectClear,
    SearchStart(String),
    SearchStep(bool),
    SearchRefresh,
    SearchClear,
    Echo(String),
    EchoNewline,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => terminal_stream().prop_map(Op::Bytes),
        1 => Just(Op::Finish),
        2 => (2usize..140, 0usize..60).prop_map(|(c, r)| Op::Resize(c, r)),
        1 => encoding().prop_map(Op::SetEncoding),
        1 => receive().prop_map(Op::SetNewline),
        2 => (-300i32..300).prop_map(Op::Scroll),
        1 => any::<bool>().prop_map(Op::ScrollPage),
        1 => Just(Op::ScrollTop),
        1 => Just(Op::ScrollBottom),
        2 => (-400i32..100, 0usize..200).prop_map(|(l, c)| Op::SelectStart(l, c)),
        2 => (-400i32..100, 0usize..200).prop_map(|(l, c)| Op::SelectUpdate(l, c)),
        1 => Just(Op::SelectClear),
        2 => query().prop_map(Op::SearchStart),
        2 => any::<bool>().prop_map(Op::SearchStep),
        1 => Just(Op::SearchRefresh),
        1 => Just(Op::SearchClear),
        1 => "[a-e 日]{0,10}".prop_map(Op::Echo),
        1 => Just(Op::EchoNewline),
    ]
}

/// The snapshot is a full grid with the cursor inside it.
fn check_snapshot(screen: &Screen, scrollback: usize) -> Result<(), TestCaseError> {
    let snapshot = screen.snapshot();
    let viewport = screen.viewport();
    prop_assert_eq!(snapshot.columns, viewport.columns);
    prop_assert_eq!(snapshot.rows, viewport.rows);
    prop_assert!(snapshot.columns >= 1 && snapshot.rows >= 1);
    prop_assert_eq!(snapshot.cells.len(), snapshot.rows * snapshot.columns);
    prop_assert!(
        snapshot.cursor.line >= 0 && (snapshot.cursor.line as usize) < snapshot.rows,
        "cursor line {} of {} rows",
        snapshot.cursor.line,
        snapshot.rows
    );
    prop_assert!(
        snapshot.cursor.column < snapshot.columns,
        "cursor column {} of {} columns",
        snapshot.cursor.column,
        snapshot.columns
    );
    prop_assert!(snapshot.display_offset <= scrollback);
    prop_assert_eq!(snapshot.display_offset, viewport.display_offset);
    prop_assert_eq!(snapshot.color_overrides.len(), COUNT);
    for cell in &snapshot.cells {
        prop_assert!(cell.width <= 2);
        prop_assert!(!cell.text.is_empty());
    }
    // A search status never counts past its matches.
    if let Some(status) = screen.search_status() {
        prop_assert!(status.current <= status.total);
        prop_assert!(status.total > 0 || status.current == 0);
    }
    // `snapshot_into` over an old snapshot gives the same result.
    let mut reused = ScreenSnapshot::default();
    screen.snapshot_into(&mut reused);
    screen.snapshot_into(&mut reused);
    prop_assert_eq!(reused, snapshot);
    Ok(())
}

fn apply(screen: &mut Screen, op: Op) {
    match op {
        Op::Bytes(bytes) => {
            screen.apply_bytes(&bytes);
        }
        Op::Finish => {
            screen.finish_stream();
        }
        Op::Resize(columns, rows) => screen.resize(columns, rows),
        Op::SetEncoding(encoding) => {
            screen.set_encoding(encoding);
        }
        Op::SetNewline(receive) => screen.set_newline(Newline {
            receive,
            transmit: TransmitNewline::Cr,
        }),
        Op::Scroll(delta) => screen.scroll_lines(delta),
        Op::ScrollPage(up) => screen.scroll_page(up),
        Op::ScrollTop => screen.scroll_top(),
        Op::ScrollBottom => screen.scroll_bottom(),
        Op::SelectStart(line, column) => screen.select_start(line, column),
        Op::SelectUpdate(line, column) => screen.select_update(line, column),
        Op::SelectClear => screen.select_clear(),
        Op::SearchStart(query) => {
            let _ = screen.search_start(&query);
        }
        Op::SearchStep(older) => {
            let _ = screen.search_step(older);
        }
        Op::SearchRefresh => screen.search_refresh(),
        Op::SearchClear => screen.search_clear(),
        Op::Echo(text) => screen.echo_text(&text),
        Op::EchoNewline => screen.echo_newline(),
    }
}

/// Feeding `chunks` gives the same snapshot, logged text and replies as
/// feeding `bytes` in one read.
fn same_screen(
    bytes: &[u8],
    chunks: &[&[u8]],
    columns: usize,
    rows: usize,
    encoding: SessionEncoding,
    receive: ReceiveNewline,
) -> Result<(), TestCaseError> {
    let run = |chunks: &[&[u8]]| {
        let mut screen = new_screen(columns, rows, 100, encoding, receive, false);
        let (mut text, mut replies) = (Vec::new(), Vec::new());
        for chunk in chunks {
            let outcome = screen.apply_bytes(chunk);
            text.extend(outcome.text);
            replies.extend(outcome.replies.concat());
        }
        let outcome = screen.finish_stream();
        text.extend(outcome.text);
        replies.extend(outcome.replies.concat());
        (screen.snapshot(), text, replies)
    };
    let (whole, pieces) = (run(&[bytes]), run(chunks));
    prop_assert_eq!(&pieces.1, &whole.1, "logged text");
    prop_assert_eq!(&pieces.2, &whole.2, "replies to the device");
    prop_assert_eq!(pieces.0, whole.0, "snapshot");
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    /// Any stream of operations, snapshot checked after each one.
    #[test]
    fn any_operations_keep_the_snapshot_well_formed(
        columns in 2usize..120,
        rows in 0usize..50,
        scrollback in 0usize..300,
        encoding in encoding(),
        receive in receive(),
        wide in any::<bool>(),
        ops in prop::collection::vec(op(), 1..14),
    ) {
        let mut screen = new_screen(columns, rows, scrollback, encoding, receive, wide);
        check_snapshot(&screen, scrollback)?;
        for op in ops {
            apply(&mut screen, op);
            check_snapshot(&screen, scrollback)?;
            let _ = screen.selected_text();
            let _ = screen.modes();
            if screen.search_stale() {
                screen.search_refresh();
            }
        }
    }

    /// Where the reads end does not change what the screen shows. Shift_JIS
    /// bytes may be cut anywhere: the codec holds a lead byte back.
    #[test]
    fn shift_jis_screens_do_not_depend_on_the_read_boundaries(
        bytes in terminal_stream(),
        cuts in prop::collection::vec(any::<usize>(), 0..8),
        columns in 2usize..60,
        rows in 1usize..20,
        receive in receive(),
    ) {
        same_screen(&bytes, &split(&bytes, &cuts), columns, rows, SessionEncoding::ShiftJis, receive)?;
    }

    /// The same for UTF-8 when no read ends inside a character (every cut
    /// falls before a byte that is not a continuation byte).
    #[test]
    fn utf8_screens_do_not_depend_on_the_read_boundaries_between_characters(
        bytes in terminal_stream(),
        cuts in prop::collection::vec(any::<usize>(), 0..8),
        columns in 2usize..60,
        rows in 1usize..20,
        receive in receive(),
    ) {
        let cuts: Vec<usize> = cuts
            .into_iter()
            .map(|cut| cut % (bytes.len() + 1))
            .filter(|cut| bytes.get(*cut).is_none_or(|byte| byte & 0xC0 != 0x80))
            .collect();
        same_screen(&bytes, &split(&bytes, &cuts), columns, rows, SessionEncoding::Utf8, receive)?;
    }

    /// Reads may end inside a UTF-8 character.
    #[test]
    fn utf8_screens_do_not_depend_on_where_a_read_ends_inside_a_character(
        bytes in terminal_stream(),
        cuts in prop::collection::vec(any::<usize>(), 0..8),
        columns in 2usize..60,
        rows in 1usize..20,
        receive in receive(),
    ) {
        same_screen(&bytes, &split(&bytes, &cuts), columns, rows, SessionEncoding::Utf8, receive)?;
    }

    /// A search over the grid marks only cells of the viewport and agrees
    /// with its own status, also when the grid changed or was resized since.
    #[test]
    fn search_marks_stay_inside_the_viewport(
        bytes in terminal_stream(),
        query in query(),
        resize in (2usize..80, 1usize..30),
        refresh in any::<bool>(),
    ) {
        let mut screen = new_screen(40, 10, 200, SessionEncoding::Utf8, ReceiveNewline::Auto, false);
        screen.apply_bytes(b"needle abc\r\nabc needle\r\n");
        screen.apply_bytes(&bytes);
        let started = screen.search_start(&query);
        screen.resize(resize.0, resize.1);
        if refresh {
            screen.search_refresh();
        }
        let snapshot = screen.snapshot();
        prop_assert_eq!(snapshot.cells.len(), resize.0 * resize.1);
        let marked = snapshot
            .cells
            .iter()
            .filter(|cell| cell.highlight != Highlight::None)
            .count();
        if started.is_err() || screen.search_status().is_some_and(|s| s.total == 0) {
            prop_assert_eq!(marked, 0);
        }
        let current = snapshot
            .cells
            .iter()
            .filter(|cell| cell.highlight == Highlight::Current)
            .count();
        prop_assert!(current <= snapshot.cells.len());
    }
}

/// alacritty_terminal 0.26 indexes past the row when a double-width
/// character is written on a one-column grid (`Term::write_at_cursor`), so
/// the properties above keep the width at 2 or more. A one-column screen is
/// reachable: a tiny terminal window resizes the session to it.
#[test]
fn a_wide_character_on_a_one_column_screen_does_not_panic() {
    let mut screen = new_screen(1, 3, 0, SessionEncoding::Utf8, ReceiveNewline::Cr, false);
    screen.apply_bytes("あ".as_bytes());
    // The grid never gets narrower than two columns.
    assert_eq!(screen.snapshot().columns, MIN_COLUMNS);
    screen.resize(1, 3);
    assert_eq!(screen.snapshot().cells.len(), 3 * MIN_COLUMNS);
}

/// `search_refresh` keeps the position of the current match, so a search that
/// found nothing has no current match to keep: the newest new match is
/// selected instead.
#[test]
fn a_refresh_after_an_empty_search_selects_a_new_match() {
    let mut screen = new_screen(20, 5, 10, SessionEncoding::Utf8, ReceiveNewline::Cr, false);
    assert_eq!(screen.search_start("hello").unwrap().total, 0);
    screen.apply_bytes(b"hello\r\n");
    assert!(screen.search_stale());
    screen.search_refresh();
    let status = screen.search_status().unwrap();
    assert_eq!((status.current, status.total), (1, 1));
}
