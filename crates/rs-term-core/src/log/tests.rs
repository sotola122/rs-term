use chrono::TimeZone;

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
        plain: false,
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

fn binary_target(path: &Path, append: bool, max_bytes: u64, keep: u32) -> LogTarget {
    LogTarget::Binary {
        path: path.to_path_buf(),
        append,
        rotate: Rotate { max_bytes, keep },
    }
}

fn fixed_clock() -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 11, 12, 9, 30, 5).unwrap()
}

#[test]
fn a_binary_log_writes_the_raw_bytes_and_ignores_text() {
    let dir = temp_dir("log-raw");
    let path = dir.join("raw.bin");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(binary_target(&path, false, 1 << 20, 2)))
        .unwrap();
    log.record_binary(&[0x00, 0xff, 0x1b, b'[', b'\r', b'\n', 0x80]);
    log.record_text(&[TextAtom::Char('x'), TextAtom::Lf]);
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        [0x00, 0xff, 0x1b, b'[', b'\r', b'\n', 0x80]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_text_log_ignores_raw_bytes() {
    let dir = temp_dir("log-text-only");
    let path = dir.join("text.log");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(text_target(&path, None)))
        .unwrap();
    log.record_binary(b"raw");
    log.record_text(&[TextAtom::Char('t')]);
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "t");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn append_keeps_the_old_content_and_truncate_drops_it() {
    let dir = temp_dir("log-append");
    let path = dir.join("a.bin");
    for (append, expect) in [(true, &b"oldNEW"[..]), (false, &b"NEW"[..])] {
        fs::write(&path, b"old").unwrap();
        let mut log = LogEngine::default();
        log.command(LogCommand::Start(binary_target(&path, append, 1 << 20, 2)))
            .unwrap();
        log.record_binary(b"NEW");
        log.command(LogCommand::Stop).unwrap();
        assert_eq!(fs::read(&path).unwrap(), expect, "append {append}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rotation_keeps_numbered_files_and_drops_the_oldest() {
    let dir = temp_dir("log-rotate");
    let path = dir.join("r.bin");
    let numbered = |index: u32| dir.join(format!("r.bin.{index}"));
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(binary_target(&path, false, 5, 2)))
        .unwrap();
    for chunk in [b"AAAA", b"BBBB", b"CCCC", b"DDDD"] {
        log.record_binary(chunk);
    }
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"DDDD");
    assert_eq!(fs::read(numbered(1)).unwrap(), b"CCCC");
    assert_eq!(fs::read(numbered(2)).unwrap(), b"BBBB");
    assert!(!numbered(3).exists(), "keep 2 leaves no third file");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn data_at_or_below_the_threshold_does_not_rotate() {
    let dir = temp_dir("log-threshold");
    let path = dir.join("t.bin");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(binary_target(&path, false, 8, 2)))
        .unwrap();
    log.record_binary(b"AAAA");
    log.record_binary(b"BBBB");
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"AAAABBBB");
    assert!(!dir.join("t.bin.1").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_chunk_larger_than_the_limit_is_not_split_or_rotated_on_an_empty_file() {
    let dir = temp_dir("log-big");
    let path = dir.join("big.bin");
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(binary_target(&path, false, 4, 2)))
        .unwrap();
    log.record_binary(b"0123456789");
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"0123456789");
    assert!(!dir.join("big.bin.1").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_appended_file_counts_its_existing_size_toward_rotation() {
    let dir = temp_dir("log-append-rotate");
    let path = dir.join("p.bin");
    fs::write(&path, b"12345678").unwrap();
    let mut log = LogEngine::default();
    log.command(LogCommand::Start(binary_target(&path, true, 10, 1)))
        .unwrap();
    log.record_binary(b"NEW!");
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read(dir.join("p.bin.1")).unwrap(), b"12345678");
    assert_eq!(fs::read(&path).unwrap(), b"NEW!");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_timestamp_starts_every_line_that_has_text() {
    let dir = temp_dir("log-stamp");
    let path = dir.join("s.log");
    let mut log = LogEngine::default();
    log.clock = fixed_clock;
    log.command(LogCommand::Start(text_target(
        &path,
        Some(Timestamp::LocalFixed),
    )))
    .unwrap();
    log.record_text(&[TextAtom::Char('a'), TextAtom::Char('b'), TextAtom::Lf]);
    log.record_text(&[TextAtom::Lf, TextAtom::Char('c'), TextAtom::Lf]);
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "2026-11-12 09:30:05 ab\n\n2026-11-12 09:30:05 c\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn without_a_timestamp_option_lines_are_not_prefixed() {
    let dir = temp_dir("log-nostamp");
    let path = dir.join("n.log");
    let mut log = LogEngine::default();
    log.clock = fixed_clock;
    log.command(LogCommand::Start(text_target(&path, None)))
        .unwrap();
    log.record_text(&[TextAtom::Char('a'), TextAtom::Lf]);
    log.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_lock_file_lives_while_the_log_runs_and_the_path_is_reusable_after_stop() {
    let dir = temp_dir("log-lock");
    let path = dir.join("l.bin");
    let target = binary_target(&path, true, 1 << 20, 2);
    let mut first = LogEngine::default();
    first.command(LogCommand::Start(target.clone())).unwrap();
    assert!(lock_path_for(&path).exists());
    let mut other = LogEngine::default();
    assert_eq!(
        other.command(LogCommand::Start(target.clone())),
        Err(LogError::Busy)
    );
    first.record_binary(b"one");
    first.command(LogCommand::Stop).unwrap();
    assert!(!lock_path_for(&path).exists());
    other.command(LogCommand::Start(target)).unwrap();
    other.record_binary(b"two");
    other.command(LogCommand::Stop).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"onetwo");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_open_leaves_no_lock_file() {
    let dir = temp_dir("log-nolock");
    // A directory in the log's place cannot be opened as a file.
    let path = dir.join("d.bin");
    fs::create_dir(&path).unwrap();
    let mut log = LogEngine::default();
    assert!(matches!(
        log.command(LogCommand::Start(binary_target(&path, false, 1 << 20, 2))),
        Err(LogError::Io { .. })
    ));
    assert!(!lock_path_for(&path).exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_suggested_binary_name_uses_the_template_with_a_bin_extension() {
    let dir = Path::new("logs");
    assert_eq!(
        suggested_binary_log_path(dir, "{port}_fixed.log", "/dev/ttyUSB0"),
        dir.join("ttyUSB0_fixed.bin")
    );
    assert_eq!(
        suggested_binary_log_path(dir, "{port}", "COM3"),
        dir.join("COM3.bin")
    );
}
