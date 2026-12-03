//! Tests of the app: key handling, modals, startup messages and file sending.

use super::format::{baud_changed_text, pasted_text};
use super::settings::{combine_startup, keep_startup};
use super::*;
use rs_term_core::{theme_names, Link, Severity};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rs-term-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn press_with(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.on_key(KeyEvent::new(code, modifiers));
}

/// The colors of the top-left terminal cell and of the first status cell.
fn drawn_colors(app: &App) -> (ratatui::style::Color, ratatui::style::Color) {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (buffer[(0, 0)].bg, buffer[(0, 23)].bg)
}

#[test]
fn shift_insert_is_the_paste_key_and_ctrl_v_is_not() {
    let key = |code, modifiers| KeyEvent::new(code, modifiers);
    assert!(is_shift_insert(&key(KeyCode::Insert, KeyModifiers::SHIFT)));
    assert!(!is_shift_insert(&key(KeyCode::Insert, KeyModifiers::NONE)));
    assert!(!is_shift_insert(&key(
        KeyCode::Char('v'),
        KeyModifiers::CONTROL
    )));
    assert_eq!(
        crate::keys::classify(
            &key(KeyCode::Char('v'), KeyModifiers::CONTROL),
            Prefix::default(),
            Focus::Terminal
        ),
        Action::Input(Input::Key(KeyInput::Ctrl('v')))
    );
}

#[test]
fn the_paste_message_counts_bytes() {
    assert_eq!(pasted_text(0), "Pasted 0 bytes");
    assert_eq!(pasted_text(1), "Pasted 1 byte");
    assert_eq!(pasted_text(12), "Pasted 12 bytes");
}

#[test]
fn a_paste_without_a_port_is_an_error_not_a_count() {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    press_with(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    app.on_paste("abc".into());
    let (severity, text) = app.status_view().message.unwrap();
    assert_eq!(severity, Severity::Error);
    assert!(!text.contains("Pasted"), "{text}");
}

/// An app with no port picker open, the theme picker opened by `Ctrl+A t`.
fn theme_picker_app() -> App {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    press_with(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    press_with(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press_with(&mut app, KeyCode::Char('t'), KeyModifiers::NONE);
    app
}

#[test]
fn prefix_t_opens_the_theme_picker_with_the_current_theme_selected() {
    let mut settings = Settings::default();
    settings.terminal.palette = "nord".into();
    let mut app = App::with_settings(Cli::default(), settings, None);
    press_with(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    press_with(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press_with(&mut app, KeyCode::Char('t'), KeyModifiers::NONE);
    assert_eq!(app.modal, Some(Modal::Theme));
    let body = app.modal_body().unwrap();
    assert_eq!(body.title, "Theme");
    let selected: Vec<_> = body.lines.iter().filter(|(_, sel)| *sel).collect();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].0, "nord");
    let names = body.lines.iter().skip(body.pinned).count();
    assert_eq!(names, theme_names().count());
    // Typing is ignored; no message is set by opening.
    press(&mut app, KeyCode::Char('x'));
    assert!(app.input.is_empty());
    assert_eq!(app.palette().name, "nord");
    // Opening sets no message.
    assert!(app.session.note().is_none());
}

#[test]
fn down_previews_the_next_palette_and_redraws_in_its_colors() {
    use ratatui::style::Color;
    let mut app = theme_picker_app();
    assert_eq!(app.palette().name, "dark");
    let (terminal_bg, status_bg) = drawn_colors(&app);
    assert_eq!(terminal_bg, Color::Rgb(0, 0, 0));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.palette().name, "light");
    assert!(app.session.note().is_none(), "a preview sets no message");
    assert_eq!(app.modal, Some(Modal::Theme));
    let (light_terminal, light_status) = drawn_colors(&app);
    assert_eq!(light_terminal, Color::Rgb(0xFF, 0xFF, 0xFF));
    assert_ne!(light_status, status_bg);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.palette().name, "dark");
    press(&mut app, KeyCode::Up);
    assert_eq!(
        app.palette().name,
        "dark",
        "the selection clamps at the top"
    );
}

#[test]
fn enter_keeps_the_previewed_theme_and_sets_a_message() {
    let mut app = theme_picker_app();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(app.palette().name, "light");
    let (severity, text) = app.status_view().message.unwrap();
    assert_eq!((severity, text.as_str()), (Severity::Info, "Theme: light"));
}

#[test]
fn esc_restores_the_original_theme_without_a_message() {
    let mut app = theme_picker_app();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_ne!(app.palette().name, "dark");
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(app.palette().name, "dark");
    assert!(app.session.note().is_none());
}

#[test]
fn the_theme_comes_from_the_command_line_then_the_settings() {
    let mut settings = Settings::default();
    settings.terminal.palette = "nord".into();
    let app = App::with_settings(Cli::default(), settings.clone(), None);
    assert_eq!(app.palette().name, "nord");
    let cli = Cli {
        theme: Some("light"),
        ..Cli::default()
    };
    let app = App::with_settings(cli, settings, None);
    assert_eq!(app.palette().name, "light");
}

#[test]
fn send_file_reads_a_regular_file() {
    let dir = temp_dir("send-ok");
    let path = dir.join("a.bin");
    std::fs::write(&path, b"hello\0").unwrap();
    assert_eq!(read_send_file(&path).unwrap(), b"hello\0");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn send_file_rejects_a_directory_and_a_missing_path() {
    let dir = temp_dir("send-dir");
    let error = read_send_file(&dir).unwrap_err();
    assert!(error.contains("Not a regular file"), "{error}");
    let error = read_send_file(&dir.join("none")).unwrap_err();
    assert!(error.contains("Cannot read the file"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn send_file_rejects_an_oversized_file_before_reading() {
    let dir = temp_dir("send-big");
    let path = dir.join("big.bin");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_PENDING as u64 + 1).unwrap();
    drop(file);
    let error = read_send_file(&path).unwrap_err();
    assert!(error.contains("16 MiB limit"), "{error}");
    assert!(error.contains(&(MAX_PENDING + 1).to_string()), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_read_stops_at_the_limit_even_for_an_endless_source() {
    assert_eq!(read_at_most(&b"abc"[..], 3).unwrap(), Some(b"abc".to_vec()));
    assert_eq!(read_at_most(&b"abcd"[..], 3).unwrap(), None);
    assert_eq!(read_at_most(std::io::repeat(0), 1000).unwrap(), None);
}

#[test]
fn baud_change_has_a_confirmation_text() {
    assert_eq!(baud_changed_text(9600), "Baud rate set to 9600");
}

#[test]
fn startup_messages_are_joined_with_the_highest_severity() {
    let combined = combine_startup(vec![
        Message::info("Log started: run.log"),
        Message::warn("careful"),
        Message::error("broken"),
    ])
    .unwrap();
    assert_eq!(combined.severity, Severity::Error);
    assert_eq!(combined.text, "Log started: run.log  careful  broken");
    assert!(combine_startup(Vec::new()).is_none());
    let only_info = combine_startup(vec![Message::info("Log started: run.log")]).unwrap();
    assert_eq!(only_info.severity, Severity::Info);
}

#[test]
fn a_connect_keeps_the_startup_message_unless_something_replaced_it() {
    let startup = Message::error("Cannot load settings.toml: bad");
    assert_eq!(
        keep_startup(Some(&startup), Some(&startup)),
        Some(startup.clone())
    );
    let open_error = Message::error("COM1: Port not found");
    assert_eq!(keep_startup(Some(&open_error), Some(&startup)), None);
    assert_eq!(keep_startup(None, Some(&startup)), None);
    assert_eq!(keep_startup(Some(&startup), None), None);
}

#[test]
fn startup_reasons_all_reach_the_status_line() {
    let dir = std::env::temp_dir();
    let cli = Cli {
        log: Some(dir),
        ..Cli::default()
    };
    let settings = Settings {
        ..Settings::default()
    };
    let app = App::with_settings(cli, settings, Some("Cannot load settings.toml: bad".into()));
    let (severity, text) = app.status_view().message.unwrap();
    assert_eq!(severity, Severity::Error);
    assert!(text.contains("Cannot load settings.toml: bad"), "{text}");
    assert!(!text.contains("Log started"), "{text}");
    assert_eq!(Some(&Message { severity, text }), app.startup.as_ref());
}

/// The only test that touches the process-wide termination flag.
#[test]
fn a_termination_signal_makes_the_quit_check_true() {
    let app = App::with_settings(Cli::default(), Settings::default(), None);
    assert!(!app.should_quit());
    crate::signal::request_for_test(true);
    assert!(app.should_quit());
    crate::signal::request_for_test(false);
    assert!(!app.should_quit());
    #[cfg(unix)]
    {
        crate::signal::install().unwrap();
        // SAFETY: raising a signal whose handler was just installed.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        assert!(app.should_quit());
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        crate::signal::request_for_test(false);
        assert!(!app.should_quit());
    }
}

fn picker_app(ports: usize) -> App {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    app.ports = (0..ports).map(|i| format!("/dev/ttyS{i}")).collect();
    app.port_note = None;
    app.picker_index = 0;
    app.input.clear();
    app.modal = Some(Modal::Picker);
    app
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn picker_enter_with_nothing_listed_and_nothing_typed_does_nothing() {
    let mut app = picker_app(0);
    app.session.clear_note();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.modal, Some(Modal::Picker));
    assert!(app.modal_error.is_none());
    assert!(app.session.note().is_none());
    assert!(matches!(app.session.link(), Link::Disconnected));
}

#[test]
fn picker_selection_returns_to_the_top_when_the_filter_changes() {
    let mut app = picker_app(30);
    for _ in 0..7 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.picker_index, 7);
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(app.picker_index, 0);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.picker_index, 0);
    app.picker_index = 4;
    app.on_paste("ttyS1".into());
    assert_eq!(app.picker_index, 0);
    // The index is also clamped to a shrunken list.
    app.picker_index = 99;
    let selected = app
        .modal_body()
        .unwrap()
        .lines
        .iter()
        .filter(|(_, selected)| *selected)
        .count();
    assert_eq!(selected, 1);
}

#[test]
fn the_default_log_name_without_a_port_has_a_placeholder() {
    let mut app = picker_app(0);
    app.close_modal();
    assert!(app.session.params().path.is_empty());
    app.ask_log();
    assert_eq!(app.modal, Some(Modal::LogPath));
    let name = Path::new(&app.input)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("rs-term_"), "{name}");
}
