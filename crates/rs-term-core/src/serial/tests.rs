use std::sync::Arc;

#[cfg(windows)]
use super::errors::{is_access_denied, probe_access_denied};
use super::errors::{open_error_text, serial_error_text};
use super::worker::spawn_with;
use super::*;

struct DropFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl PortIo for DropFlag {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn apply(&mut self, _: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<(), PortError> {
        Ok(())
    }
}

#[derive(Default)]
struct LineLog(Vec<(&'static str, bool)>);

impl PortIo for LineLog {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn apply(&mut self, _: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<(), PortError> {
        Ok(())
    }
    fn set_dtr(&mut self, on: bool) -> Result<(), PortError> {
        self.0.push(("dtr", on));
        Ok(())
    }
    fn set_rts(&mut self, on: bool) -> Result<(), PortError> {
        self.0.push(("rts", on));
        Ok(())
    }
}

#[test]
fn lines_default_to_low_and_follow_the_params() {
    let mut log = LineLog::default();
    apply_lines(&mut log, &SerialParams::default());
    assert_eq!(log.0, [("dtr", false), ("rts", false)]);
    let mut log = LineLog::default();
    let params = SerialParams {
        dtr: true,
        rts: true,
        ..SerialParams::default()
    };
    apply_lines(&mut log, &params);
    assert_eq!(log.0, [("dtr", true), ("rts", true)]);
}

#[test]
fn hardware_flow_control_leaves_rts_alone() {
    let mut log = LineLog::default();
    let params = SerialParams {
        dtr: true,
        rts: true,
        flow: Flow::RtsCts,
        ..SerialParams::default()
    };
    apply_lines(&mut log, &params);
    assert_eq!(log.0, [("dtr", true)]);
}

#[test]
fn a_thread_that_cannot_start_is_an_error_and_closes_the_port() {
    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let port = Box::new(DropFlag(dropped.clone()));
    let result = spawn_with(port, 1, Arc::default(), |_body| {
        Err(io::Error::other("resource exhausted"))
    });
    let message = match result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("the spawn must fail"),
    };
    assert!(
        message.contains("Cannot start the port thread"),
        "{message}"
    );
    assert!(message.contains("resource exhausted"), "{message}");
    assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn frame_spellings_are_shared_and_case_insensitive() {
    assert_eq!(DataBits::parse("8"), Some(DataBits::Eight));
    assert_eq!(DataBits::parse("Five"), Some(DataBits::Five));
    assert_eq!(DataBits::parse("9"), None);
    assert_eq!(Parity::parse("E"), Some(Parity::Even));
    assert_eq!(Parity::parse("none"), Some(Parity::None));
    assert_eq!(Parity::parse("mark"), None);
    assert_eq!(parse_switch("ON"), Some(true));
    assert_eq!(parse_switch("off"), Some(false));
    assert_eq!(parse_switch("1"), None);
    assert_eq!(StopBits::parse("2"), Some(StopBits::Two));
    assert_eq!(StopBits::parse("three"), None);
    assert_eq!(Flow::parse("RTS/CTS"), Some(Flow::RtsCts));
    assert_eq!(Flow::parse("xonxoff"), Some(Flow::XonXoff));
    assert_eq!(Flow::parse("dtr"), None);
}

#[test]
fn busy_is_not_reported_as_missing() {
    let busy = serial_error_text(&serialport::ErrorKind::NoDevice, "Device or resource busy");
    assert!(busy.contains("busy"), "{busy}");
    assert!(!busy.contains("not found"), "{busy}");
    assert!(busy.contains("Device or resource busy"), "{busy}");

    let locked = serial_error_text(
        &serialport::ErrorKind::NoDevice,
        "Unable to acquire exclusive lock on serial port",
    );
    assert!(locked.contains("busy"), "{locked}");

    let missing = serial_error_text(&serialport::ErrorKind::NoDevice, "");
    assert!(missing.contains("not found"), "{missing}");
    assert!(!missing.contains("busy"), "{missing}");

    let resource = serial_error_text(&serialport::ErrorKind::Io(io::ErrorKind::ResourceBusy), "");
    assert!(resource.contains("busy"), "{resource}");
}

#[test]
fn access_denied_on_open_is_busy_not_missing() {
    // Windows: serialport reports ERROR_ACCESS_DENIED as NoDevice with
    // localized text, so the text must not matter.
    let text = open_error_text(
        &serialport::ErrorKind::NoDevice,
        "アクセスが拒否されました。",
        true,
    );
    assert!(text.contains("Port is busy"), "{text}");
    assert!(!text.contains("not found"), "{text}");
    assert!(text.contains("アクセスが拒否されました。"), "{text}");
    // A missing port (COM77) stays "not found".
    let missing = open_error_text(
        &serialport::ErrorKind::NoDevice,
        "指定されたファイルが見つかりません。",
        false,
    );
    assert!(missing.contains("not found"), "{missing}");
    assert!(!missing.contains("busy"), "{missing}");
}

#[cfg(windows)]
#[test]
fn access_denied_is_detected_by_code_not_text() {
    assert!(is_access_denied(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
    assert!(!is_access_denied(&io::Error::from(io::ErrorKind::NotFound)));
    assert!(is_access_denied(&io::Error::from_raw_os_error(5)));
    assert!(!is_access_denied(&io::Error::from_raw_os_error(2)));
}

#[cfg(windows)]
#[test]
fn a_missing_windows_port_is_not_probed_as_busy() {
    assert!(!probe_access_denied("COM77"));
}
