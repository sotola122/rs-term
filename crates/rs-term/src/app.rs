//! One serial session and the modal commands around it.

use std::cell::RefCell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rs_term_core::{
    default_palette, palette_by_name, EventRx, Input, KeyInput, Message, OpenedPort,
    ReconnectPolicy, ScreenConfig, ScreenSnapshot, Session, SessionConfig, SessionError, Settings,
    TerminalPalette, MAX_PENDING,
};

use crate::cli::Cli;
use crate::copy::clipboard_text;
use crate::keys::{self, Action, Command, Focus, Prefix};
use crate::status::StatusView;

mod connect;
mod control;
mod device;
#[cfg(test)]
mod flow_tests;
mod format;
mod log;
mod macros;
mod modal;
mod mouse;
mod persist;
mod ports;
mod search;
mod settings;
#[cfg(test)]
mod tests;
mod toggles;
mod transfer;

use format::{frame_text, link_state, log_word, pasted_text, send_pace, sending_text, too_large};
pub use modal::{Modal, ModalBody};
use settings::{apply_cli, combine_startup, load_settings, params_from};

const BREAK_HOLD: Duration = Duration::from_millis(250);
const DRAIN_BUDGET: usize = 512 * 1024;
const WHEEL_LINES: i32 = 3;

pub struct App {
    session: Session,
    events: Option<EventRx>,
    opening: Option<Receiver<OpenedPort>>,
    /// The effective configuration: the settings file with the command-line
    /// options and the changes made while running put over it.
    settings: Settings,
    /// The settings file in use (`--config`, else the default path).
    settings_path: Option<PathBuf>,
    /// The settings file did not load at startup (the defaults stand in), so
    /// saving must not overwrite it.
    settings_load_failed: bool,
    palette: TerminalPalette,
    prefix: Prefix,
    prefix_armed: bool,
    help: bool,
    help_scroll: usize,
    modal: Option<Modal>,
    input: String,
    modal_error: Option<String>,
    ports: Vec<rs_term_core::PortInfo>,
    port_note: Option<String>,
    picker_index: usize,
    /// The theme to restore when the theme picker is cancelled.
    theme_before: Option<&'static str>,
    quit: bool,
    size: (u16, u16),
    last_tick: Instant,
    /// Startup reasons (broken settings, warnings, a `--log` failure) that a
    /// successful connect must not wipe from the status line.
    startup: Option<Message>,
    /// The host terminal as the device drives it: pane title, bell,
    /// clipboard.
    device: device::Device,
    /// The buffer `with_snapshot` refills.
    frame_buffer: RefCell<ScreenSnapshot>,
    /// The scrollback search in progress.
    search: search::Search,
    /// The macro that is running.
    macro_run: Option<macros::MacroRun>,
    /// The control endpoint other processes drive this one through.
    control: Option<crate::control::Host>,
    /// The file transfer menu and the transfer that owns the line.
    transfer: transfer::TransferUi,
}

impl App {
    pub fn new(cli: Cli) -> Self {
        let loaded = load_settings(cli.config.as_deref());
        Self::build(cli, loaded.settings, loaded.note, loaded.path)
    }

    #[cfg(test)]
    fn with_settings(cli: Cli, settings: Settings, load_note: Option<String>) -> Self {
        Self::build(cli, settings, load_note, None)
    }

    /// `settings` come from the file; the command-line options are put over
    /// them here, so `self.settings` is the effective configuration.
    fn build(
        cli: Cli,
        mut settings: Settings,
        load_note: Option<String>,
        settings_path: Option<PathBuf>,
    ) -> Self {
        apply_cli(&mut settings, &cli);
        let palette = palette_by_name(&settings.terminal.palette).unwrap_or_else(default_palette);
        let mut session = Session::new(SessionConfig {
            screen: ScreenConfig {
                columns: settings.terminal.columns,
                rows: settings.terminal.rows,
                scrollback: settings.terminal.scrollback,
            },
            encoding: settings.encoding,
            newline: settings.newline,
            local_echo: settings.terminal.local_echo,
            ambiguous_wide: settings.terminal.ambiguous_width.resolve(),
            backspace: settings.terminal.backspace,
            palette: palette.clone(),
        });
        session.set_reconnect(ReconnectPolicy {
            enabled: settings.serial.reconnect,
            interval: Duration::from_millis(settings.serial.reconnect_interval_ms),
        });
        let params = params_from(&settings, cli.port.clone().unwrap_or_default());
        let _ = session.set_serial_params(params.clone());
        let mut startup = Vec::new();
        let settings_load_failed = load_note.is_some();
        if let Some(note) = load_note {
            startup.push(Message::error(note));
        }
        let mut app = Self {
            session,
            events: None,
            opening: None,
            settings,
            settings_path,
            settings_load_failed,
            palette,
            prefix: cli.prefix,
            prefix_armed: false,
            help: false,
            help_scroll: 0,
            modal: None,
            input: String::new(),
            modal_error: None,
            ports: Vec::new(),
            port_note: None,
            picker_index: 0,
            theme_before: None,
            quit: false,
            size: (80, 24),
            last_tick: Instant::now(),
            startup: None,
            device: device::Device::new(),
            frame_buffer: RefCell::new(ScreenSnapshot::default()),
            search: search::Search::default(),
            macro_run: None,
            control: None,
            transfer: transfer::TransferUi::default(),
        };
        if let Some(path) = cli.log {
            startup.push(app.start_log(path));
        }
        if let Some(path) = cli.log_binary {
            startup.push(app.start_binary_log(path));
        }
        app.startup = combine_startup(startup);
        if let Some(message) = &app.startup {
            app.session.set_message(message.clone());
        }
        if params.path.is_empty() {
            app.open_picker();
        } else {
            app.start_connect(params);
        }
        if let Some(path) = cli.macro_file {
            app.run_macro_file(path);
        }
        if !app.settings.control.name.is_empty() {
            app.open_control(app.settings.control.name.clone());
        }
        app
    }

    /// Prefix `q` or a termination signal (SIGTERM / SIGHUP on Unix).
    pub fn should_quit(&self) -> bool {
        self.quit || crate::signal::requested()
    }

    /// Quit path: stop the log and the port, and wait (bounded) until the
    /// port thread has dropped the port, so the OS never closes a port that
    /// is still marked exclusive. Run it before the terminal is restored.
    pub fn shutdown(&mut self) {
        self.cancel_transfer();
        self.events = None;
        self.opening = None;
        self.session.close();
    }

    pub fn show_help(&self) -> bool {
        self.help
    }

    pub fn help_scroll(&self) -> usize {
        self.help_scroll
    }

    pub fn palette(&self) -> &TerminalPalette {
        &self.palette
    }

    /// Runs `draw` on the viewport as it is now. The snapshot lives in the app
    /// and is refilled in place, so a frame allocates nothing at a steady size.
    pub fn with_snapshot<R>(&self, draw: impl FnOnce(&ScreenSnapshot) -> R) -> R {
        let mut buffer = self.frame_buffer.borrow_mut();
        self.session.snapshot_into(&mut buffer);
        draw(&buffer)
    }

    /// A fresh copy of the viewport, for assertions.
    #[cfg(test)]
    fn snapshot(&self) -> ScreenSnapshot {
        self.session.screen_content()
    }

    pub fn status_view(&self) -> StatusView {
        let params = self.session.params();
        StatusView {
            colors: self.palette.ui,
            prefix: self.prefix_armed,
            port: if params.path.is_empty() {
                "no port".into()
            } else {
                params.path.clone()
            },
            frame: frame_text(params),
            encoding: self.session.encoding().label().into(),
            link: link_state(self.session.link()),
            log: log_word(self.session.log_state()),
            rx: self.session.rx_bytes(),
            tx: self.session.tx_bytes(),
            message: self
                .transfer_message()
                .or_else(|| self.status_message())
                .or_else(|| self.macro_status()),
            modem: self.session.modem_lines(),
        }
    }

    pub fn on_resize(&mut self, width: u16, height: u16) {
        self.size = (width.max(1), height.max(1));
        let columns = self.size.0 as usize;
        let rows = self.size.1.saturating_sub(1).max(1) as usize;
        self.session.resize(columns, rows);
    }

    pub fn drain_serial(&mut self) -> bool {
        self.poll_open();
        if self.last_tick.elapsed() >= Duration::from_secs(1) {
            self.session.tick();
            self.last_tick = Instant::now();
        }
        let mut any = match self.events.as_mut() {
            Some(events) => self.session.poll_events(events, DRAIN_BUDGET),
            None => false,
        };
        any |= self.transfer_tick();
        let text = self.session.take_rx_text();
        any |= self.macro_tick(&text);
        any |= self.control_tick(&text);
        self.poll_reopen();
        any
    }

    pub fn on_paste(&mut self, text: String) {
        if self.help {
            return;
        }
        if self.transfer_active() {
            return;
        }
        if self.modal == Some(Modal::Theme) {
            return;
        }
        if self.modal.is_some() {
            for ch in text.chars() {
                if ch != '\n' && ch != '\r' {
                    self.input.push(ch);
                }
            }
            self.filter_changed();
            return;
        }
        self.prefix_armed = false;
        let note = match self.send_text(&text) {
            Ok(bytes) => Message::info(pasted_text(bytes)),
            Err(error) => Message::error(error.to_string()),
        };
        self.session.set_message(note);
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if self.help {
            match keys::classify(&key, self.prefix, Focus::Help, false) {
                Action::Run(Command::Quit) => self.quit = true,
                Action::Run(Command::Cancel) => self.help = false,
                Action::Scroll { up, page } => self.scroll_help(up, page),
                _ => {}
            }
            return;
        }
        if self.transfer_key(key) {
            return;
        }
        if is_shift_insert(&key) {
            self.paste_clipboard();
            return;
        }
        if self.modal.is_some() {
            self.on_modal_key(key);
            return;
        }
        if self.search_key(&key) {
            return;
        }
        let focus = if self.prefix_armed {
            Focus::Prefix
        } else {
            Focus::Terminal
        };
        let alt_screen = self.session.modes().alt_screen;
        match keys::classify(&key, self.prefix, focus, alt_screen) {
            Action::ArmPrefix => self.prefix_armed = true,
            Action::LiteralPrefix => {
                self.prefix_armed = false;
                self.send_input(Input::Key(KeyInput::Ctrl(self.prefix.ctrl)));
            }
            Action::Run(command) => {
                self.prefix_armed = false;
                self.run(command);
            }
            Action::Input(input) => {
                self.prefix_armed = false;
                self.send_input(input);
            }
            Action::Scroll { up, page } => {
                if page {
                    self.session.scroll_page(up);
                } else {
                    self.session
                        .scroll_lines(if up { WHEEL_LINES } else { -WHEEL_LINES });
                }
            }
            Action::Ignore => {
                if self.prefix_armed {
                    self.prefix_armed = false;
                }
            }
        }
    }

    fn run(&mut self, command: Command) {
        match command {
            Command::Connect => self.connect_command(),
            Command::Disconnect => self.disconnect_command(),
            Command::Reconnect => self.reconnect(),
            Command::Release => self.release_port_command(),
            Command::Break => self.send_input(Input::Break { hold: BREAK_HOLD }),
            Command::LogStart => self.ask_log(),
            Command::LogBinary => self.start_binary_log_command(),
            Command::LogStop => self.stop_log(),
            Command::SendString => self.open_text(Modal::SendString, String::new()),
            Command::SendFile => self.open_text(Modal::SendFile, String::new()),
            Command::Transfer => self.transfer_command(),
            Command::Macro => self.macro_command(),
            Command::Baud => {
                self.open_text(Modal::Baud, self.session.params().baud_rate.to_string())
            }
            Command::Encoding => {
                self.open_text(Modal::Encoding, self.session.encoding().token().into())
            }
            Command::LocalEcho => self.toggle_local_echo(),
            Command::RxNewline => self.cycle_rx_newline(),
            Command::TxNewline => self.cycle_tx_newline(),
            Command::Paste => self.paste_clipboard(),
            Command::Theme => self.open_theme_picker(),
            Command::SaveSettings => self.save_settings_command(),
            Command::Search => self.search_command(),
            Command::Help => {
                self.help = true;
                self.help_scroll = 0;
            }
            Command::Quit => self.quit = true,
            Command::Cancel => {
                self.prefix_armed = false;
                self.help = false;
            }
        }
    }

    fn paste_clipboard(&mut self) {
        match clipboard_text() {
            Some(text) => self.on_paste(text),
            None => self
                .session
                .set_message(Message::error("Cannot read the clipboard")),
        }
    }

    /// Sends a file. With a `[send]` delay set it goes out paced (a
    /// disconnect or a release ends it); without, it is queued in one piece.
    fn send_file(&mut self, path: &str) {
        let bytes = match read_send_file(Path::new(path)) {
            Ok(bytes) => bytes,
            Err(message) => {
                self.session.set_message(Message::error(message));
                return;
            }
        };
        let count = bytes.len();
        let sent = match send_pace(&self.settings.send) {
            Some((char_delay, line_delay)) => self
                .session
                .send_paced(bytes, char_delay, line_delay)
                .map(|_| ()),
            None => self.session.apply_input(Input::Bytes(bytes)),
        };
        let note = match sent {
            Ok(()) => Message::info(sending_text(path, count)),
            Err(error) => Message::error(error.to_string()),
        };
        self.session.set_message(note);
    }

    fn send_input(&mut self, input: Input) {
        if let Err(error) = self.session.apply_input(input) {
            self.session.set_message(Message::error(error.to_string()));
        }
    }

    /// Sends text as a paste does (encoding, transmit newline, bracketed-paste
    /// markers, local echo). With a `[send]` delay set it goes out paced;
    /// returns the bytes queued.
    pub(super) fn send_text(&mut self, text: &str) -> Result<usize, SessionError> {
        match send_pace(&self.settings.send) {
            Some((char_delay, line_delay)) => {
                self.session.paste_paced(text, char_delay, line_delay)
            }
            None => self.session.paste(text),
        }
    }
}

/// Shift+Insert pastes the OS clipboard on every platform. Ctrl+V stays a
/// plain 0x16 for the device.
fn is_shift_insert(key: &KeyEvent) -> bool {
    key.code == KeyCode::Insert
        && key.modifiers.contains(KeyModifiers::SHIFT)
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// Reads a file to send. Only a regular file of at most `MAX_PENDING` bytes
/// is accepted: FIFOs and devices report a length of 0 and never end, and a
/// file can grow after the length check, so the read itself is capped too.
fn read_send_file(path: &Path) -> Result<Vec<u8>, String> {
    let read_error = |error: std::io::Error| format!("Cannot read the file (OS: {error})");
    let meta = std::fs::metadata(path).map_err(read_error)?;
    if !meta.is_file() {
        return Err("Not a regular file; not sent".into());
    }
    if meta.len() > MAX_PENDING as u64 {
        return Err(too_large(meta.len() as usize));
    }
    let file = std::fs::File::open(path).map_err(read_error)?;
    read_at_most(file, MAX_PENDING)?.ok_or_else(|| too_large(MAX_PENDING + 1))
}

/// Everything `reader` yields, or `None` if it yields more than `limit` bytes.
fn read_at_most(reader: impl Read, limit: usize) -> Result<Option<Vec<u8>>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read the file (OS: {error})"))?;
    Ok((bytes.len() <= limit).then_some(bytes))
}
