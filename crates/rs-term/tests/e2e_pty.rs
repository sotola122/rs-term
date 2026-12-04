//! Black-box tests of the built `rs-term` binary. It runs in a pty that is
//! rendered with `vt100`, and its serial port is a second pty held by the
//! test, so everything a user sees and does can be checked without hardware.
//! Linux only: the fake device is a pseudo-terminal pair.
#![cfg(target_os = "linux")]

#[path = "support/pty.rs"]
mod pty;
#[path = "support/rig.rs"]
mod rig;
#[path = "support/screen.rs"]
mod screen;

use std::fs;
use std::time::{Duration, Instant};

use rs_term_core::{
    palette_by_name, start, theme_names, Protocol, TransferJob, TransferStatus, DEFAULT_THEME,
};

use rig::{Device, Instance, Rig, PATIENCE, RELEASE_SETTLE};
use screen::Screen;

const DOWN: &[u8] = b"\x1b[B";
const RIGHT: &[u8] = b"\x1b[C";

/// A rig with a device plugged in and rs-term connected to it.
fn connected(label: &str, args: &[&str]) -> (Rig, Device, Instance) {
    let rig = Rig::new(label);
    let device = Device::new();
    rig.plug(&device);
    let mut app = rig.spawn(args);
    app.wait_link('*');
    (rig, device, app)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn start_up_connects_and_text_flows_both_ways() {
    let (rig, mut device, mut app) = connected("start", &[]);

    let status = app.screen.status();
    assert!(status.starts_with("* "), "status row: {status:?}");
    assert!(
        status.contains(&rig.port().display().to_string()),
        "status row: {status:?}"
    );
    assert!(status.contains("115200 8N1"), "status row: {status:?}");
    assert!(app.screen.alternate_screen(), "rs-term uses the alt screen");

    device.write(b"hello from the device\r\n");
    app.screen.wait_until("the device text", PATIENCE, |s| {
        s.contains("hello from the device")
    });

    app.screen.send(b"typed text\r");
    app.wait_device_gets(&mut device, b"typed text\r");
    assert_eq!(text(device.received()), "typed text\r");
}

#[test]
fn a_device_that_vanishes_is_waited_for_and_found_again() {
    let (rig, device, mut app) = connected("vanish", &[]);

    drop(device);
    rig.unplug();
    app.wait_link('~');

    let mut device = Device::new();
    rig.plug(&device);
    app.wait_link('*');

    device.write(b"back again\r\n");
    app.screen
        .wait_until("data after the device came back", PATIENCE, |s| {
            s.contains("back again")
        });
    app.screen.send(b"ping");
    app.wait_device_gets(&mut device, b"ping");
}

#[test]
fn release_hands_the_port_over_and_reopens_it_after_the_settle_time() {
    let (_rig, mut device, mut app) = connected("handover", &[]);

    app.screen.prefix('h');
    app.wait_link('~');

    // Another program has the port: rs-term must not take it back.
    let holder = device.open_slave();
    app.screen.stays(
        "the released port stays closed while another process holds it",
        RELEASE_SETTLE + Duration::from_millis(600),
        |s| s.status().starts_with('~'),
    );

    drop(holder);
    let freed = Instant::now();
    app.wait_link('*');
    assert!(
        freed.elapsed() >= RELEASE_SETTLE - Duration::from_millis(400),
        "reopened {:?} after the port was free, settle time is {RELEASE_SETTLE:?}",
        freed.elapsed()
    );

    device.write(b"reopened\r\n");
    app.screen
        .wait_until("data on the reopened port", PATIENCE, |s| {
            s.contains("reopened")
        });
    app.screen.send(b"q?");
    app.wait_device_gets(&mut device, b"q?");
}

#[test]
fn the_control_endpoint_drives_the_running_instance() {
    let (rig, mut device, mut app) = connected("ctl", &["--control", "bench"]);

    let list = app.ctl(&["--list"]);
    assert!(list.status.success());
    assert_eq!(text(&list.stdout).trim(), "bench");

    let status = app.ctl(&["bench", "status"]);
    assert!(status.status.success(), "{}", text(&status.stderr));
    let reply = text(&status.stdout);
    assert!(reply.contains("link: open"), "{reply}");
    assert!(reply.contains("115200 8N1"), "{reply}");
    assert!(reply.contains(&rig.port().display().to_string()), "{reply}");

    let sent = app.ctl(&["bench", "sendln", "AT+GMR"]);
    assert!(sent.status.success(), "{}", text(&sent.stderr));
    app.wait_device_gets(&mut device, b"AT+GMR\r");

    // `expect` waits only for text that arrives after it, so the device
    // answers until the client has seen it.
    let expect = app.spawn_ctl(&["bench", "expect", "3000", "OK\\r\\n"]);
    let answer = app.finish_ctl(expect, |_| device.write(b"OK\r\n"));
    assert!(answer.status.success(), "{}", text(&answer.stderr));
    assert!(
        text(&answer.stdout).contains("OK"),
        "{}",
        text(&answer.stdout)
    );

    let refused = app.ctl(&["bench", "no-such-request"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(!refused.stderr.is_empty());
    let missing = app.ctl(&["nobody", "status"]);
    assert_eq!(missing.status.code(), Some(2));
}

/// The first theme whose background differs from the default theme's.
fn other_theme() -> (usize, usize, &'static str) {
    let names: Vec<_> = theme_names().collect();
    let dark = names.iter().position(|n| *n == DEFAULT_THEME).unwrap();
    let dark_bg = palette_by_name(DEFAULT_THEME).unwrap().background;
    let (index, name) = names
        .iter()
        .enumerate()
        .find(|(_, n)| palette_by_name(n).unwrap().background != dark_bg)
        .expect("a theme with another background");
    (dark, index, name)
}

fn background_of(name: &str) -> vt100::Color {
    let bg = palette_by_name(name).unwrap().background;
    vt100::Color::Rgb(bg.r, bg.g, bg.b)
}

#[test]
fn w_saves_the_theme_and_a_restart_loads_it() {
    let (rig, _device, mut app) = connected("save", &[]);
    let (from, to, name) = other_theme();

    app.screen.prefix('t');
    app.screen.wait_until("the theme list", PATIENCE, |s| {
        s.contains("Up/Down preview")
    });
    for _ in 0..from.abs_diff(to) {
        app.screen.send(if to > from { DOWN } else { b"\x1b[A" });
    }
    let wanted = background_of(name);
    app.screen.wait_until("the theme preview", PATIENCE, |s| {
        s.background(0, 0) == Some(wanted)
    });
    app.screen.send(b"\r");
    app.screen
        .wait_until("the theme to be kept", PATIENCE, |s| {
            s.contains(&format!("Theme: {name}"))
        });

    app.screen.prefix('W');
    app.screen.wait_until("the save message", PATIENCE, |s| {
        s.contains("Saved settings")
    });
    let saved = fs::read_to_string(rig.config()).unwrap();
    assert!(
        saved.contains(&format!("palette = \"{name}\"")),
        "settings file:\n{saved}"
    );
    assert!(
        saved.contains("reconnect_interval_ms = 100"),
        "keys already in the file are kept:\n{saved}"
    );

    app.screen.prefix('q');
    assert!(app.wait_exit().success());

    let mut again = rig.spawn(&[]);
    again.wait_link('*');
    assert_eq!(again.screen.background(0, 0), Some(wanted));
    assert!(
        !again.screen.contains("ERR"),
        "the saved file loads without error:\n{}",
        again.screen.text()
    );
    again.screen.prefix('q');
    assert!(again.wait_exit().success());
}

/// Plays the receiving end of an XMODEM-1K transfer on the device pty until
/// it ends.
fn receive_xmodem_1k(app: &mut Instance, device: &mut Device, target: &std::path::Path) -> String {
    let mut receiver = start(
        Protocol::Xmodem1k,
        TransferJob::Receive {
            target: target.to_path_buf(),
        },
        Instant::now(),
    )
    .expect("start the receiver");
    device.write(&receiver.take_output());
    let deadline = Instant::now() + PATIENCE;
    loop {
        assert!(
            Instant::now() < deadline,
            "the transfer did not end\n--- screen ---\n{}\n--- end ---",
            app.screen.text()
        );
        device.collect(Duration::from_millis(10));
        let incoming = device.take();
        let now = Instant::now();
        if !incoming.is_empty() {
            receiver.feed(&incoming, now);
        }
        let status = receiver.poll(now);
        let output = receiver.take_output();
        if !output.is_empty() {
            device.write(&output);
        }
        match status {
            TransferStatus::Running => {
                app.screen.pump(Duration::ZERO);
            }
            TransferStatus::Done(summary) => return summary,
            TransferStatus::Failed(reason) => panic!("the receiver failed: {reason}"),
        }
    }
}

#[test]
fn xmodem_1k_send_reaches_a_receiver_on_the_device() {
    let (rig, mut device, mut app) = connected("xfer", &[]);

    // Not a multiple of 1024, and not ending in the SUB padding byte.
    let mut data: Vec<u8> = (0..3000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    *data.last_mut().unwrap() = 0x55;
    let source = rig.dir().join("s.bin");
    fs::write(&source, &data).unwrap();

    app.screen.prefix('x');
    app.screen.wait_until("the transfer menu", PATIENCE, |s| {
        s.contains("File transfer")
    });
    app.screen.send(RIGHT);
    app.screen.wait_until("XMODEM-1K chosen", PATIENCE, |s| {
        s.contains("Protocol   < XMODEM-1K >")
    });
    app.screen.send(b"\r");
    app.screen.wait_until("the path prompt", PATIENCE, |s| {
        s.contains("Path of the file to send")
    });
    app.screen.send(source.display().to_string().as_bytes());
    app.screen.send(b"\r");
    // The sender waits for the receiver's start character, so the receiver
    // starts only once it is in transfer mode and would not lose it.
    app.screen.wait_until("the sender to wait", PATIENCE, |s| {
        s.contains("XFER X-1K send")
    });

    let target = rig.dir().join("r.bin");
    let summary = receive_xmodem_1k(&mut app, &mut device, &target);
    assert!(summary.starts_with("Received"), "{summary}");

    app.screen
        .wait_until("the send to finish", PATIENCE, |s| s.contains("Sent s.bin"));
    assert_eq!(fs::read(&target).unwrap(), data);
}

fn assert_left_alternate_screen(screen: &Screen) {
    assert!(
        !screen.alternate_screen(),
        "still on the alternate screen:\n{}",
        screen.text()
    );
}

#[test]
fn prefix_q_quits_and_restores_the_terminal() {
    let (_rig, _device, mut app) = connected("quit", &[]);
    assert!(app.screen.alternate_screen());

    app.screen.prefix('q');
    let status = app.wait_exit();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_left_alternate_screen(&app.screen);
}

#[test]
fn sigterm_quits_cleanly() {
    let (_rig, _device, mut app) = connected("term", &[]);
    assert!(app.screen.alternate_screen());

    app.signal(libc::SIGTERM);
    let status = app.wait_exit();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_left_alternate_screen(&app.screen);
}
