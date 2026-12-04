//! What the device does to the host terminal: the pane title, the bell, the
//! clipboard store (OSC 52), and the focus reports sent back to it.

use std::io::{self, Write};

use crossterm::execute;
use crossterm::terminal::SetTitle;
use rs_term_core::{Input, Link, Message};

use crate::copy::{copy_with, set_os_clipboard, SetClipboard};

use super::format::frame_text;
use super::App;

/// The BEL byte, which tmux and herdr turn into a flag on the pane.
const BEL: &[u8] = b"\x07";

/// Where host-terminal output goes and how the OS clipboard is set. The
/// terminal itself in the program; tests swap both.
pub(super) struct Host {
    pub(super) out: Box<dyn Write>,
    pub(super) clipboard: SetClipboard,
}

impl Host {
    pub(super) fn terminal() -> Self {
        Self {
            out: Box::new(io::stdout()),
            clipboard: set_os_clipboard,
        }
    }
}

/// The device-driven state of the host terminal.
pub(super) struct Device {
    pub(super) host: Host,
    /// The last title the device set (OSC 0/2); empty when none.
    title: String,
    /// The pane title last written, so an unchanged one is not written again.
    sent_title: Option<String>,
}

impl Device {
    pub(super) fn new() -> Self {
        Self {
            host: Host::terminal(),
            title: String::new(),
            sent_title: None,
        }
    }
}

/// The values a title template can show.
struct TitleVars<'a> {
    port: &'a str,
    baud: u32,
    frame: &'a str,
    encoding: &'a str,
    state: &'static str,
    device_title: &'a str,
}

/// Fills in `{port}` `{baud}` `{frame}` `{encoding}` `{state}` and
/// `{device_title}`. Other text, including unknown `{names}`, stays as
/// written. Control characters are dropped (a device title must not be able
/// to inject escape sequences) and the ends are trimmed.
fn render_title(template: &str, vars: &TitleVars) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let Some(end) = tail.find('}') else {
            out.push_str(tail);
            rest = "";
            break;
        };
        match &tail[1..end] {
            "port" => out.push_str(vars.port),
            "baud" => out.push_str(&vars.baud.to_string()),
            "frame" => out.push_str(vars.frame),
            "encoding" => out.push_str(vars.encoding),
            "state" => out.push_str(vars.state),
            "device_title" => out.push_str(vars.device_title),
            _ => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out.retain(|ch| !ch.is_control());
    out.trim().to_string()
}

fn state_word(link: &Link) -> &'static str {
    match link {
        Link::Open { .. } => "connected",
        Link::Opening { .. } | Link::Waiting { .. } => "waiting",
        Link::Lost { .. } => "lost",
        Link::Disconnected => "disconnected",
    }
}

impl App {
    /// True when a title template is set: the program then owns the pane
    /// title and restores the host's on exit.
    pub fn title_enabled(&self) -> bool {
        !self.settings.terminal.title.is_empty()
    }

    fn title_text(&self) -> String {
        let params = self.session.params();
        let port = if params.path.is_empty() {
            "no port"
        } else {
            params.path.as_str()
        };
        render_title(
            &self.settings.terminal.title,
            &TitleVars {
                port,
                baud: params.baud_rate,
                frame: &frame_text(params),
                encoding: self.session.encoding().label(),
                state: state_word(self.session.link()),
                device_title: &self.device.title,
            },
        )
    }

    /// Writes the pane title when it differs from the one written last.
    fn update_title(&mut self) {
        if !self.title_enabled() {
            return;
        }
        let text = self.title_text();
        if self.device.sent_title.as_ref() == Some(&text) {
            return;
        }
        // A closed terminal shows up as a failed draw, not here.
        let _ = execute!(self.device.host.out, SetTitle(&text));
        self.device.sent_title = Some(text);
    }

    /// Acts on what the device did since the last call (title, bell,
    /// clipboard store) and refreshes the pane title. True when something
    /// happened that the screen should show.
    pub fn sync_device(&mut self) -> bool {
        let events = self.session.take_device_events();
        let happened = !events.is_empty();
        if let Some(title) = events.title {
            self.device.title = title.unwrap_or_default();
        }
        if events.bell && self.settings.terminal.bell {
            let out = &mut self.device.host.out;
            let _ = out.write_all(BEL).and_then(|()| out.flush());
        }
        if let Some(text) = &events.clipboard {
            if self.settings.terminal.device_clipboard {
                self.copy_to_host(text);
            }
        }
        self.update_title();
        happened
    }

    /// Copies `text` to the host's clipboard. A failure of both OSC 52 and
    /// the OS clipboard is a warning on the status line.
    pub(super) fn copy_to_host(&mut self, text: &str) {
        let host = &mut self.device.host;
        if let Err(error) = copy_with(&mut *host.out, text, host.clipboard) {
            self.session
                .set_message(Message::warn(format!("Copy failed: {error}")));
        }
    }

    /// The terminal gained or lost focus. The session sends the report only
    /// when the device asked for focus events.
    pub fn on_focus(&mut self, gained: bool) {
        self.send_input(Input::Focus(gained));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rs_term_core::{IoEvent, Settings, Severity};

    use super::*;
    use crate::cli::Cli;

    #[derive(Clone, Default)]
    struct Capture(Rc<RefCell<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct BrokenOut;

    impl Write for BrokenOut {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn clipboard_ok(_: &str) -> Result<(), String> {
        Ok(())
    }

    fn clipboard_err(_: &str) -> Result<(), String> {
        Err("no display".into())
    }

    /// An app whose host output is captured and whose OS clipboard works.
    fn app_with(settings: Settings) -> (App, Capture) {
        let mut app = App::with_settings(Cli::default(), settings, None);
        let capture = Capture::default();
        app.device.host = Host {
            out: Box::new(capture.clone()),
            clipboard: clipboard_ok,
        };
        (app, capture)
    }

    fn feed(app: &mut App, bytes: &[u8]) {
        app.session.apply_event(IoEvent::Data(bytes.to_vec()));
    }

    fn written(capture: &Capture) -> String {
        String::from_utf8_lossy(&capture.0.borrow()).into_owned()
    }

    fn vars<'a>() -> TitleVars<'a> {
        TitleVars {
            port: "COM3",
            baud: 115_200,
            frame: "115200 8N1",
            encoding: "UTF-8",
            state: "connected",
            device_title: "login",
        }
    }

    #[test]
    fn the_template_fills_every_variable() {
        let text = render_title(
            "{port} @ {baud} [{frame}] {encoding} {state}: {device_title}",
            &vars(),
        );
        assert_eq!(text, "COM3 @ 115200 [115200 8N1] UTF-8 connected: login");
    }

    #[test]
    fn unknown_names_and_stray_braces_stay_as_written() {
        assert_eq!(render_title("{nope} {port", &vars()), "{nope} {port");
        assert_eq!(render_title("a}b {{port}", &vars()), "a}b {{port}");
    }

    #[test]
    fn a_device_title_cannot_inject_escapes_and_an_empty_one_leaves_no_gap() {
        let mut v = vars();
        v.device_title = "a\x1b]0;x\x07b";
        assert_eq!(render_title("{device_title}", &v), "a]0;xb");
        v.device_title = "";
        assert_eq!(render_title("{port} {device_title}", &v), "COM3");
    }

    #[test]
    fn the_title_is_written_once_and_again_only_when_it_changes() {
        let mut settings = Settings::default();
        settings.terminal.title = "{device_title}|{state}".into();
        let (mut app, capture) = app_with(settings);
        app.sync_device();
        assert_eq!(written(&capture), "\x1b]0;|disconnected\x07");
        app.sync_device();
        assert_eq!(written(&capture), "\x1b]0;|disconnected\x07");
        feed(&mut app, b"\x1b]0;hi\x07");
        assert!(app.sync_device());
        assert_eq!(
            written(&capture),
            "\x1b]0;|disconnected\x07\x1b]0;hi|disconnected\x07"
        );
    }

    #[test]
    fn a_title_reset_by_the_device_clears_the_variable() {
        let mut settings = Settings::default();
        settings.terminal.title = "t:{device_title}".into();
        let (mut app, capture) = app_with(settings);
        feed(&mut app, b"\x1b]2;hi\x07");
        app.sync_device();
        feed(&mut app, b"\x1b]2;\x07");
        app.sync_device();
        assert!(
            written(&capture).ends_with("\x1b]0;t:\x07"),
            "{}",
            written(&capture)
        );
    }

    #[test]
    fn an_empty_template_never_touches_the_title() {
        let mut settings = Settings::default();
        settings.terminal.title.clear();
        let (mut app, capture) = app_with(settings);
        assert!(!app.title_enabled());
        feed(&mut app, b"\x1b]0;hi\x07");
        app.sync_device();
        assert_eq!(written(&capture), "");
    }

    #[test]
    fn the_bell_reaches_the_host_only_when_enabled() {
        for (enabled, expected) in [(true, "\x07"), (false, "")] {
            let mut settings = Settings::default();
            settings.terminal.title.clear();
            settings.terminal.bell = enabled;
            let (mut app, capture) = app_with(settings);
            feed(&mut app, b"\x07");
            app.sync_device();
            assert_eq!(written(&capture), expected);
        }
    }

    #[test]
    fn a_clipboard_store_is_honored_only_when_enabled() {
        for (enabled, expected) in [(true, "\x1b]52;c;aGk=\x07"), (false, "")] {
            let mut settings = Settings::default();
            settings.terminal.title.clear();
            settings.terminal.device_clipboard = enabled;
            let (mut app, capture) = app_with(settings);
            feed(&mut app, b"\x1b]52;c;aGk=\x07");
            app.sync_device();
            assert_eq!(written(&capture), expected);
            assert!(app.session.note().is_none());
        }
    }

    #[test]
    fn a_copy_that_fails_both_ways_warns_on_the_status_line() {
        let (mut app, _) = app_with(Settings::default());
        app.device.host = Host {
            out: Box::new(BrokenOut),
            clipboard: clipboard_err,
        };
        app.copy_to_host("hi");
        let note = app.session.note().unwrap();
        assert_eq!(note.severity, Severity::Warn);
        assert!(note.text.starts_with("Copy failed: "), "{}", note.text);
        // The OS clipboard alone is enough.
        app.session.clear_note();
        app.device.host.clipboard = clipboard_ok;
        app.copy_to_host("hi");
        assert!(app.session.note().is_none());
    }
}
