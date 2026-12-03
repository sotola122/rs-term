//! Tests of the app: key handling, modals, startup messages and file sending.

use super::format::{baud_changed_text, pasted_text};
use super::settings::{combine_startup, keep_startup};
use super::*;
use rs_term_core::{
    theme_names, BackspaceKey, Link, LogSession, LogTarget, ReceiveNewline, SessionEncoding,
    Severity, TransmitNewline,
};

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
        .draw(|frame| {
            crate::view::draw(frame, app);
        })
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
            Focus::Terminal,
            false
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
    app.ports = (0..ports)
        .map(|i| rs_term_core::PortInfo {
            path: format!("/dev/ttyS{i}"),
            kind: rs_term_core::PortKind::Unknown,
            usb: None,
        })
        .collect();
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

/// An app with no port and no dialog open.
fn idle_app() -> App {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    app
}

/// The prefix key, then `key`.
fn prefix_then(app: &mut App, key: char) {
    press_with(app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press_with(app, KeyCode::Char(key), KeyModifiers::NONE);
}

fn note(app: &App) -> (Severity, String) {
    app.status_view().message.expect("a message")
}

#[test]
fn prefix_capital_e_toggles_local_echo_and_says_so() {
    let mut app = idle_app();
    assert!(!app.session.local_echo());
    prefix_then(&mut app, 'E');
    assert!(app.session.local_echo());
    assert!(app.settings.terminal.local_echo);
    assert_eq!(note(&app), (Severity::Info, "Local echo on".into()));
    prefix_then(&mut app, 'E');
    assert!(!app.session.local_echo());
    assert!(!app.settings.terminal.local_echo);
    assert_eq!(note(&app), (Severity::Info, "Local echo off".into()));
}

#[test]
fn prefix_n_cycles_the_receive_newline_only() {
    let mut app = idle_app();
    assert_eq!(app.session.newline().receive, ReceiveNewline::Auto);
    let transmit = app.session.newline().transmit;
    for (token, expect) in [
        ("cr", ReceiveNewline::Cr),
        ("crlf", ReceiveNewline::CrLf),
        ("lf", ReceiveNewline::Lf),
        ("auto", ReceiveNewline::Auto),
    ] {
        prefix_then(&mut app, 'n');
        assert_eq!(app.session.newline().receive, expect);
        assert_eq!(app.settings.newline.receive, expect);
        assert_eq!(note(&app), (Severity::Info, format!("RX newline: {token}")));
    }
    assert_eq!(app.session.newline().transmit, transmit);
}

#[test]
fn prefix_capital_n_cycles_the_transmit_newline_only() {
    let mut app = idle_app();
    assert_eq!(app.session.newline().transmit, TransmitNewline::Cr);
    let receive = app.session.newline().receive;
    for (token, expect) in [
        ("crlf", TransmitNewline::CrLf),
        ("lf", TransmitNewline::Lf),
        ("cr", TransmitNewline::Cr),
    ] {
        prefix_then(&mut app, 'N');
        assert_eq!(app.session.newline().transmit, expect);
        assert_eq!(app.settings.newline.transmit, expect);
        assert_eq!(note(&app), (Severity::Info, format!("TX newline: {token}")));
    }
    assert_eq!(app.session.newline().receive, receive);
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch));
    }
}

fn modal_title(app: &App) -> &'static str {
    app.modal_body().expect("a dialog").title
}

#[test]
fn prefix_x_without_an_open_port_is_an_error() {
    let mut app = idle_app();
    prefix_then(&mut app, 'x');
    assert_eq!(
        note(&app),
        (Severity::Error, "No open port to transfer on".into())
    );
    assert!(app.modal.is_none() && !app.prefix_armed);
}

#[test]
fn the_transfer_menu_picks_protocol_and_direction_then_asks_for_the_path() {
    let mut app = idle_app();
    app.open_text(Modal::TransferMenu, String::new());
    let body = app.modal_body().unwrap();
    assert_eq!(body.title, "File transfer");
    assert!(body.lines[1].0.contains("XMODEM") && body.lines[1].1);
    assert!(body.lines[2].0.contains("Send") && !body.lines[2].1);
    press(&mut app, KeyCode::Right);
    assert!(app.modal_body().unwrap().lines[1].0.contains("XMODEM-1K"));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    assert!(
        app.modal_body().unwrap().lines[1].0.contains("ZMODEM"),
        "wraps around"
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert!(app.modal_body().unwrap().lines[2].0.contains("Receive"));
    assert!(app.modal_body().unwrap().lines[2].1);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.modal, Some(Modal::TransferPath));
    assert_eq!(modal_title(&app), "ZMODEM receive");
    assert_eq!(app.input, ".", "the current directory by default");
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
}

#[test]
fn the_receive_prompt_starts_in_the_configured_directory() {
    let mut settings = Settings::default();
    settings.transfer.directory = "/tmp/in".into();
    let mut app = App::with_settings(Cli::default(), settings, None);
    press(&mut app, KeyCode::Esc);
    app.open_text(Modal::TransferMenu, String::new());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(modal_title(&app), "YMODEM receive");
    assert_eq!(app.input, "/tmp/in");
    press(&mut app, KeyCode::Esc);
    app.open_text(Modal::TransferMenu, String::new());
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    assert_eq!(modal_title(&app), "XMODEM receive");
    assert_eq!(app.input, format!("/tmp/in{}", std::path::MAIN_SEPARATOR));
}

#[test]
fn a_transfer_path_that_cannot_start_keeps_the_prompt_open_with_the_reason() {
    let dir = temp_dir("transfer-prompt");
    let mut app = idle_app();
    app.open_text(Modal::TransferMenu, String::new());
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.modal_error.as_deref(), Some("Path is empty"));
    let missing = dir.join("missing.bin");
    type_text(&mut app, &missing.display().to_string());
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.modal, Some(Modal::TransferPath));
    assert!(app.modal_error.as_deref().unwrap().contains("Cannot read"));
    assert!(!app.transfer_active());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_transfer_ends_as_failed_when_the_port_is_gone_and_leaves_no_partial_file() {
    let dir = temp_dir("transfer-lost");
    let target = dir.join("in.bin");
    let mut app = idle_app();
    app.open_text(Modal::TransferMenu, String::new());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, &target.display().to_string());
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert!(!app.transfer_active());
    assert_eq!(
        note(&app),
        (Severity::Error, "Transfer failed: Port lost".into())
    );
    assert!(!target.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A control endpoint name no other test or process uses.
fn control_name(tag: &str) -> String {
    format!("t{}-{tag}", std::process::id())
}

fn app_with_control(name: &str) -> App {
    let cli = Cli {
        control: Some(name.to_string()),
        ..Cli::default()
    };
    App::with_settings(cli, Settings::default(), None)
}

#[test]
fn the_control_endpoint_opens_from_the_option_or_the_settings() {
    let name = control_name("opt");
    let app = app_with_control(&name);
    assert!(app.control.is_some());
    assert!(crate::control::Endpoint::named(&name)
        .unwrap()
        .connect()
        .is_ok());
    // Closing the app removes the endpoint.
    #[cfg(unix)]
    {
        let endpoint = crate::control::Endpoint::named(&name).unwrap();
        drop(app);
        assert!(endpoint.connect().is_err());
    }

    let mut settings = Settings::default();
    settings.control.name = control_name("file");
    let app = App::with_settings(Cli::default(), settings, None);
    assert!(app.control.is_some());
}

#[test]
fn a_bad_or_taken_control_name_is_reported_on_the_status_line() {
    let app = app_with_control("bad name");
    assert!(app.control.is_none());
    let (severity, text) = note(&app);
    assert_eq!(severity, Severity::Error);
    assert!(text.starts_with("Control name must be"), "{text}");

    let name = control_name("taken");
    let first = app_with_control(&name);
    let second = app_with_control(&name);
    assert!(first.control.is_some() && second.control.is_none());
    let (severity, text) = note(&second);
    assert_eq!(severity, Severity::Error);
    assert!(text.contains(&name) && text.contains("listening"), "{text}");
}

#[test]
fn control_requests_are_served_by_the_tick() {
    use crate::control::client::request_once;
    use crate::control::Reply;

    let name = control_name("tick");
    let mut app = app_with_control(&name);
    let endpoint = crate::control::Endpoint::named(&name).unwrap();
    let mut ask = |line: &'static str| {
        let endpoint = endpoint.clone();
        let client =
            std::thread::spawn(move || request_once(&endpoint.connect().unwrap(), line).unwrap());
        while !client.is_finished() {
            app.control_tick("");
            std::thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap()
    };
    let Reply::Ok(status) = ask("status") else {
        panic!("status failed");
    };
    assert!(status.contains("link: disconnected\n"), "{status}");
    assert!(status.contains("rx: 0\ntx: 0\n"), "{status}");
    // No port is open, so sending fails and the reply says so.
    assert!(matches!(ask("send hi"), Reply::Err(_)));
    assert!(matches!(ask("sendhex 00"), Reply::Err(_)));
}

#[test]
fn command_line_options_become_the_effective_settings() {
    let cli = Cli {
        baud: Some(9600),
        data_bits: Some(rs_term_core::DataBits::Seven),
        parity: Some(rs_term_core::Parity::Even),
        stop_bits: Some(rs_term_core::StopBits::Two),
        flow: Some(rs_term_core::Flow::RtsCts),
        dtr: Some(true),
        rts: Some(true),
        reconnect: Some(false),
        encoding: Some(SessionEncoding::Utf8),
        newline_rx: Some(ReceiveNewline::CrLf),
        newline_tx: Some(TransmitNewline::Lf),
        ambiguous_width: Some(rs_term_core::AmbiguousWidth::Two),
        local_echo: Some(true),
        scrollback: Some(50),
        backspace: Some(BackspaceKey::Del),
        theme: Some("nord"),
        title: Some("".into()),
        log_timestamp: Some(true),
        log_append: Some(true),
        control: Some("bench1".into()),
        ..Cli::default()
    };
    let app = App::with_settings(cli, Settings::default(), None);
    let settings = &app.settings;
    assert_eq!(settings.serial.baud_rate, 9600);
    assert_eq!(settings.serial.data_bits, rs_term_core::DataBits::Seven);
    assert_eq!(settings.serial.parity, rs_term_core::Parity::Even);
    assert_eq!(settings.serial.stop_bits, rs_term_core::StopBits::Two);
    assert_eq!(settings.serial.flow, rs_term_core::Flow::RtsCts);
    assert!(settings.serial.dtr && settings.serial.rts);
    assert!(!settings.serial.reconnect);
    assert_eq!(settings.encoding, SessionEncoding::Utf8);
    assert_eq!(settings.newline.receive, ReceiveNewline::CrLf);
    assert_eq!(settings.newline.transmit, TransmitNewline::Lf);
    assert_eq!(
        settings.terminal.ambiguous_width,
        rs_term_core::AmbiguousWidth::Two
    );
    assert!(settings.terminal.local_echo);
    assert_eq!(settings.terminal.scrollback, 50);
    assert_eq!(settings.terminal.backspace, BackspaceKey::Del);
    assert_eq!(settings.terminal.palette, "nord");
    assert_eq!(settings.terminal.title, "");
    assert!(settings.log.timestamp && settings.log.append);
    assert_eq!(settings.control.name, "bench1");
    // The session starts from the effective values too.
    assert_eq!(app.session.encoding(), SessionEncoding::Utf8);
    assert_eq!(app.session.newline(), settings.newline);
    assert!(app.session.local_echo());
    assert_eq!(app.session.params().baud_rate, 9600);
    assert_eq!(app.palette().name, "nord");
}

#[test]
fn options_that_were_not_given_leave_the_loaded_settings_alone() {
    let mut loaded = Settings::default();
    loaded.serial.baud_rate = 9600;
    loaded.serial.reconnect = false;
    loaded.terminal.title = "{state}".into();
    loaded.terminal.palette = "nord".into();
    loaded.log.append = true;
    let mut effective = loaded.clone();
    settings::apply_cli(&mut effective, &Cli::default());
    assert_eq!(effective, loaded);
    let cli = Cli {
        baud: Some(19_200),
        ..Cli::default()
    };
    settings::apply_cli(&mut effective, &cli);
    assert_eq!(effective.serial.baud_rate, 19_200);
    assert!(!effective.serial.reconnect);
    assert_eq!(effective.terminal.title, "{state}");
    assert_eq!(effective.terminal.palette, "nord");
    assert!(effective.log.append);
}

#[test]
fn the_config_option_loads_that_file_and_remembers_its_path() {
    let dir = temp_dir("config-opt");
    let path = dir.join("alt.toml");
    std::fs::write(
        &path,
        "[serial]\nbaud_rate = 9600\n[send]\nline_delay_ms = 5\n",
    )
    .unwrap();
    let loaded = settings::load_settings(Some(&path));
    assert!(loaded.note.is_none());
    assert_eq!(loaded.settings.serial.baud_rate, 9600);
    assert_eq!(loaded.settings.send.line_delay_ms, 5);
    assert_eq!(loaded.path.as_deref(), Some(path.as_path()));

    std::fs::write(&path, "bogus = 1\n").unwrap();
    let loaded = settings::load_settings(Some(&path));
    assert_eq!(loaded.settings, Settings::default());
    let note = loaded.note.unwrap();
    assert!(
        note.contains("Cannot load") && note.contains("alt.toml"),
        "{note}"
    );
    assert_eq!(loaded.path.as_deref(), Some(path.as_path()));

    let missing = dir.join("missing.toml");
    let loaded = settings::load_settings(Some(&missing));
    assert!(loaded.note.unwrap().contains("missing.toml"));
    assert_eq!(loaded.path.as_deref(), Some(missing.as_path()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_status_line_help_overlay_and_cli_help_list_the_same_commands() {
    for spec in crate::keys::COMMANDS {
        let item = format!("{} {}", spec.key_text(), spec.label);
        assert!(crate::status::PREFIX_COMMANDS.contains(&item), "{item}");
        let line = format!("  {:<5}{}", spec.key_text(), spec.help);
        assert!(crate::view::HELP.contains(&line), "{line}");
        assert!(crate::cli::HELP.contains(&line), "{line}");
    }
}

#[test]
fn changes_made_while_running_update_the_effective_settings() {
    let mut app = idle_app();
    app.set_baud(9600);
    assert_eq!(app.settings.serial.baud_rate, 9600);
    app.open_text(Modal::Encoding, String::new());
    app.input = "utf8".into();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.settings.encoding, SessionEncoding::Utf8);
    prefix_then(&mut app, 't');
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.settings.terminal.palette, "light");
}

#[test]
fn prefix_capital_b_asks_for_a_bin_path_and_starts_a_binary_log() {
    let dir = temp_dir("app-binlog");
    let mut app = idle_app();
    app.settings.log.directory = dir.display().to_string();
    app.settings.log.append = true;
    prefix_then(&mut app, 'B');
    assert_eq!(app.modal, Some(Modal::BinaryLogPath));
    let suggested = PathBuf::from(&app.input);
    assert_eq!(suggested.parent(), Some(dir.as_path()));
    assert_eq!(suggested.extension().unwrap(), "bin");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(note(&app).0, Severity::Info);
    match app.session.log_state() {
        LogSession::Running(LogTarget::Binary {
            path,
            append,
            rotate,
        }) => {
            assert_eq!(path, &suggested);
            assert!(*append);
            assert_eq!(rotate.max_bytes, app.settings.log.rotate_bytes);
            assert_eq!(rotate.keep, app.settings.log.rotate_keep);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(super::format::log_word(app.session.log_state()), "LOG bin");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_one_log_runs_and_prefix_capital_l_stops_a_binary_log() {
    let dir = temp_dir("app-onelog");
    let mut app = idle_app();
    let first = app.start_binary_log(dir.join("one.bin"));
    assert_eq!(first.severity, Severity::Info);
    prefix_then(&mut app, 'B');
    assert!(app.modal.is_none());
    assert_eq!(note(&app).0, Severity::Error);
    prefix_then(&mut app, 'l');
    assert!(app.modal.is_none());
    assert_eq!(note(&app).0, Severity::Error);
    let second = app.start_log(dir.join("two.log"));
    assert_eq!(second.severity, Severity::Error);
    prefix_then(&mut app, 'L');
    assert_eq!(*app.session.log_state(), LogSession::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_log_binary_option_starts_a_binary_log_at_startup() {
    let dir = temp_dir("app-startbin");
    let path = dir.join("run.bin");
    let cli = Cli {
        log_binary: Some(path.clone()),
        ..Cli::default()
    };
    let app = App::with_settings(cli, Settings::default(), None);
    assert!(matches!(
        app.session.log_state(),
        LogSession::Running(LogTarget::Binary { path: started, .. }) if *started == path
    ));
    assert!(note(&app).1.contains("Log started"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An app whose port is opening: the open thread has started but nobody
/// has collected its result, so the link stays `Opening`.
fn opening_app() -> App {
    let cli = Cli {
        port: Some("/dev/rs-term-test-none".into()),
        ..Cli::default()
    };
    let app = App::with_settings(cli, Settings::default(), None);
    assert!(matches!(app.session.link(), Link::Opening { .. }));
    app
}

#[test]
fn prefix_h_releases_the_port_and_waits_for_it() {
    let mut app = opening_app();
    prefix_then(&mut app, 'h');
    assert!(matches!(
        app.session.link(),
        Link::Waiting {
            reason: rs_term_core::WaitReason::Released,
            ..
        }
    ));
    assert_eq!(
        note(&app),
        (
            Severity::Info,
            "Released /dev/rs-term-test-none; reopening when it is free".into()
        )
    );
    assert!(!app.prefix_armed && app.modal.is_none());
}

#[test]
fn releasing_without_a_port_is_an_error() {
    let mut app = idle_app();
    prefix_then(&mut app, 'h');
    assert_eq!(note(&app).0, Severity::Error);
    assert!(matches!(app.session.link(), Link::Disconnected));
}

#[test]
fn a_waiting_port_shows_the_tilde_and_what_it_waits_for() {
    let mut app = opening_app();
    prefix_then(&mut app, 'h');
    app.session.clear_note();
    let view = app.status_view();
    assert_eq!(view.link, crate::status::LinkState::Waiting);
    assert_eq!(view.message, Some((Severity::Info, "Released".into())));
    let line = crate::status::status_line(&view, 80);
    assert_eq!(line.spans[0].content, "~");

    let lost = Link::Waiting {
        params: rs_term_core::SerialParams {
            path: "COM3".into(),
            ..rs_term_core::SerialParams::default()
        },
        reason: rs_term_core::WaitReason::Lost(rs_term_core::PortError::Io {
            message: "gone".into(),
        }),
    };
    assert_eq!(
        super::format::waiting_text(&lost).as_deref(),
        Some("Waiting for COM3")
    );
    assert_eq!(super::format::waiting_text(&Link::Disconnected), None);
}

#[test]
fn prefix_d_stops_waiting_and_prefix_c_reconnects_at_once() {
    let mut app = opening_app();
    prefix_then(&mut app, 'h');
    prefix_then(&mut app, 'd');
    assert!(matches!(app.session.link(), Link::Disconnected));
    assert_eq!(
        note(&app),
        (
            Severity::Info,
            "Stopped waiting for /dev/rs-term-test-none".into()
        )
    );
    prefix_then(&mut app, 'h');
    assert_eq!(note(&app).0, Severity::Error, "nothing left to release");

    let mut app = opening_app();
    prefix_then(&mut app, 'h');
    prefix_then(&mut app, 'c');
    assert!(matches!(app.session.link(), Link::Opening { .. }));
}

#[test]
fn a_send_is_paced_only_when_a_delay_is_set() {
    use super::format::send_pace;
    let mut send = Settings::default().send;
    send.char_delay_ms = 0;
    send.line_delay_ms = 0;
    assert_eq!(send_pace(&send), None);
    send.char_delay_ms = 5;
    assert_eq!(
        send_pace(&send),
        Some((Duration::from_millis(5), Duration::ZERO))
    );
    send.char_delay_ms = 0;
    send.line_delay_ms = 200;
    assert_eq!(
        send_pace(&send),
        Some((Duration::ZERO, Duration::from_millis(200)))
    );
}

#[test]
fn the_send_message_names_the_file_and_counts_bytes() {
    use super::format::sending_text;
    assert_eq!(
        sending_text("/tmp/a/boot.bin", 12),
        "Sending boot.bin (12 bytes)"
    );
    assert_eq!(sending_text("boot.bin", 1), "Sending boot.bin (1 byte)");
}

#[test]
fn sending_a_file_without_an_open_port_is_an_error_paced_or_not() {
    let dir = temp_dir("send-no-port");
    let path = dir.join("a.txt");
    std::fs::write(&path, b"abc\r\n").unwrap();
    for delay in [0, 5] {
        let mut settings = Settings::default();
        settings.send.char_delay_ms = delay;
        let mut app = App::with_settings(Cli::default(), settings, None);
        press(&mut app, KeyCode::Esc);
        app.send_file(&path.display().to_string());
        assert_eq!(note(&app).0, Severity::Error, "delay {delay}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_ctrl_key_after_the_prefix_is_sent_and_disarms_the_prefix() {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    press(&mut app, KeyCode::Esc);
    press_with(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(app.prefix_armed);
    press_with(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!app.prefix_armed, "the key was used up");
    // It reached the session, which has no port: that is an error note.
    assert_eq!(note(&app).0, Severity::Error);
}
