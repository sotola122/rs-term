use super::*;

#[test]
fn names_reject_traversal_and_reserved_devices() {
    assert!(validate_log_name("com10.log").is_ok());
    assert!(validate_log_name("COM10.log").is_ok());
    for bad in [
        "COM1.log", "aux.txt", "a/b", r"a\b", "..", "a..b", "ends.", "ends ", "a\tb", "x\u{1}",
    ] {
        assert!(validate_log_name(bad).is_err(), "{bad}");
    }
}

#[test]
fn template_uses_the_port_leaf_and_no_colon() {
    let name = expand_log_name("{port}_{date}_{time}.log", r"\\.\COM10", Local::now());
    assert!(name.starts_with("COM10_"), "{name}");
    assert!(!name.contains(':'));
    assert_eq!(port_token("/dev/ttyUSB0"), "ttyUSB0");
}

#[test]
fn an_unselected_port_gets_a_placeholder_in_the_default_name() {
    let name = expand_log_name("{port}_{date}_{time}.log", "", Local::now());
    assert!(name.starts_with("rs-term_"), "{name}");
    assert!(name.ends_with(".log"));
    let name = expand_log_name("{port}.log", "/dev/", Local::now());
    assert_eq!(name, "rs-term.log");
    let path = suggested_log_path(Path::new("logs"), "{port}_{date}.log", "");
    assert!(path.starts_with("logs"), "{path:?}");
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("rs-term_"),
        "{path:?}"
    );
}

#[test]
fn second_open_of_the_same_path_is_busy() {
    let dir = std::env::temp_dir().join(format!("rs-term-log-busy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("one.log");
    let target = LogTarget::Binary {
        path: path.clone(),
        append: false,
        rotate: Rotate {
            max_bytes: 64 * 1024,
            keep: 1,
        },
    };
    let mut first = LogEngine::default();
    first.command(LogCommand::Start(target.clone())).unwrap();
    let mut second = LogEngine::default();
    assert_eq!(
        second.command(LogCommand::Start(target)),
        Err(LogError::Busy)
    );
    drop(first);
    let _ = fs::remove_dir_all(&dir);
}

fn text_target(path: &Path, timestamp: Option<Timestamp>) -> LogTarget {
    LogTarget::Text {
        path: path.to_path_buf(),
        append: false,
        rotate: Rotate {
            max_bytes: 1024 * 1024,
            keep: 2,
        },
        encoding: LogEncoding::Utf8,
        plain: false,
        bom: false,
        timestamp,
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rs-term-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn dropping_the_engine_writes_the_buffer() {
    let dir = temp_dir("log-drop");
    let path = dir.join("drop.log");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(&path, None)))
        .unwrap();
    log.record_text(&[TextAtom::Char('x'), TextAtom::Lf]);
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    drop(log);
    assert_eq!(fs::read_to_string(&path).unwrap(), "x\n");
    assert!(!lock_path_for(&path).exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_quiet_buffer_is_flushed_by_tick() {
    let dir = temp_dir("log-tick");
    let path = dir.join("tick.log");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(&path, None)))
        .unwrap();
    log.record_text(&[TextAtom::Char('q')]);
    log.tick();
    assert_eq!(fs::metadata(&path).unwrap().len(), 0, "too early");
    log.flushed_at = Instant::now() - FLUSH_AFTER;
    log.tick();
    assert_eq!(fs::read_to_string(&path).unwrap(), "q");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_lone_cr_does_not_start_a_timestamped_line() {
    let dir = temp_dir("log-cr");
    let path = dir.join("cr.log");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(
        &path,
        Some(Timestamp::LocalFixed),
    )))
    .unwrap();
    log.record_text(&[
        TextAtom::Char('a'),
        TextAtom::Cr,
        TextAtom::Char('b'),
        TextAtom::Lf,
        TextAtom::Char('c'),
    ]);
    log.command(LogCommand::Stop).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 2, "{text:?}");
    // "YYYY-MM-DD HH:MM:SS " is 20 characters, once per LF line.
    assert_eq!(&lines[0][20..], "a\rb");
    assert_eq!(&lines[1][20..], "c");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_leftover_lock_file_does_not_block_the_path() {
    let dir = temp_dir("log-stale");
    let path = dir.join("stale.log");
    // A crash leaves the file but not the OS lock.
    fs::write(lock_path_for(&path), b"").unwrap();
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(&path, None)))
        .unwrap();
    log.command(LogCommand::Stop).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_second_target_in_the_same_session_is_already_running() {
    let dir = temp_dir("log-twice");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(&dir.join("a.log"), None)))
        .unwrap();
    assert_eq!(
        log.command(LogCommand::Start(text_target(&dir.join("b.log"), None))),
        Err(LogError::AlreadyRunning)
    );
    log.command(LogCommand::Stop).unwrap();
    let _ = fs::remove_dir_all(&dir);
}
