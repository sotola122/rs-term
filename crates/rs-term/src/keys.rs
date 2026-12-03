//! Crossterm keys to session input, and the prefix-key state machine.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rs_term_core::{encode_key, Direction, Input, KeyInput};

/// Ctrl plus an ASCII letter (stored lowercase), `\` or `]`. Default is
/// Ctrl+A. `cli::parse_prefix` is the only place that builds a non-default one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix {
    pub ctrl: char,
}

impl Prefix {
    /// The control byte the prefix stands for (Ctrl+A is 0x01), from the same
    /// table the session uses for Ctrl keys.
    pub fn byte(self) -> u8 {
        encode_key(&KeyInput::Ctrl(self.ctrl), false)
            .ok()
            .and_then(|bytes| bytes.first().copied())
            .unwrap_or(0)
    }

    /// Some terminals report Ctrl+\ and Ctrl+] as Ctrl+4 and Ctrl+5.
    fn digit_alias(self) -> Option<char> {
        match self.ctrl {
            '\\' => Some('4'),
            ']' => Some('5'),
            _ => None,
        }
    }
}

impl Default for Prefix {
    fn default() -> Self {
        Self { ctrl: 'a' }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Terminal,
    Prefix,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Connect,
    Disconnect,
    Reconnect,
    /// Hand the port to another program until it is free again.
    Release,
    Break,
    LogStart,
    LogBinary,
    LogStop,
    SendString,
    SendFile,
    /// XMODEM / YMODEM / ZMODEM file transfer.
    Transfer,
    Macro,
    Baud,
    Encoding,
    LocalEcho,
    RxNewline,
    TxNewline,
    Paste,
    /// Open the theme picker.
    Theme,
    SaveSettings,
    Search,
    Help,
    Quit,
    Cancel,
}

/// The key `Esc` has in [`COMMANDS`].
pub const ESC_KEY: char = '\u{1b}';

/// One command after the prefix key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// The key pressed after the prefix ([`ESC_KEY`] stands for Esc).
    pub key: char,
    pub command: Command,
    /// A short word for the status line.
    pub label: &'static str,
    /// One line for the help overlay and the command-line help.
    pub help: &'static str,
}

impl CommandSpec {
    /// The key as it is printed: the character, or `Esc`.
    pub fn key_text(&self) -> String {
        if self.key == ESC_KEY {
            "Esc".into()
        } else {
            self.key.to_string()
        }
    }
}

const fn spec(key: char, command: Command, label: &'static str, help: &'static str) -> CommandSpec {
    CommandSpec {
        key,
        command,
        label,
        help,
    }
}

/// Every command after the prefix key, in display order. The key handling,
/// the status line, the help overlay and `--help` all read this table.
pub const COMMANDS: &[CommandSpec] = &[
    spec('c', Command::Connect, "connect", "connect to the port"),
    spec('d', Command::Disconnect, "disconnect", "disconnect"),
    spec('r', Command::Reconnect, "reconnect", "reconnect"),
    spec(
        'h',
        Command::Release,
        "release",
        "release the port to another program; reopen when it is free",
    ),
    spec('b', Command::Break, "break", "send a break (250 ms)"),
    spec('l', Command::LogStart, "log", "start a text log"),
    spec('B', Command::LogBinary, "binary log", "start a binary log"),
    spec('L', Command::LogStop, "stop log", "stop the log"),
    spec('s', Command::SendString, "send", "send a string"),
    spec('f', Command::SendFile, "file", "send a file"),
    spec(
        'x',
        Command::Transfer,
        "transfer",
        "transfer a file (XMODEM, YMODEM or ZMODEM)",
    ),
    spec('m', Command::Macro, "macro", "run a macro file"),
    spec('u', Command::Baud, "baud", "change the baud rate"),
    spec('e', Command::Encoding, "encoding", "change the encoding"),
    spec('E', Command::LocalEcho, "local echo", "toggle local echo"),
    spec(
        'n',
        Command::RxNewline,
        "rx newline",
        "cycle the receive newline (auto, cr, crlf, lf)",
    ),
    spec(
        'N',
        Command::TxNewline,
        "tx newline",
        "cycle the transmit newline (cr, crlf, lf)",
    ),
    spec(
        'p',
        Command::Paste,
        "paste",
        "paste the clipboard (Shift+Insert does it without the prefix)",
    ),
    spec('t', Command::Theme, "theme", "pick a theme from a list"),
    spec(
        'W',
        Command::SaveSettings,
        "save",
        "save the current settings to settings.toml",
    ),
    spec('/', Command::Search, "search", "search the scrollback"),
    spec('?', Command::Help, "help", "this help"),
    spec('q', Command::Quit, "quit", "quit"),
    spec(ESC_KEY, Command::Cancel, "cancel", "cancel"),
];

/// The command lines of the help overlay and of `--help`: the key, then
/// what it does, one command per line.
pub fn command_help() -> String {
    let mut text = String::new();
    for spec in COMMANDS {
        text.push_str(&format!("  {:<5}{}\n", spec.key_text(), spec.help));
    }
    text
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    ArmPrefix,
    LiteralPrefix,
    Run(Command),
    Input(Input),
    /// `page` is PgUp / PgDn, with or without Shift. Otherwise the caller uses a few lines.
    Scroll {
        up: bool,
        page: bool,
    },
    Ignore,
}

pub fn classify(key: &KeyEvent, prefix: Prefix, focus: Focus) -> Action {
    if key.kind == KeyEventKind::Release {
        return Action::Ignore;
    }
    match focus {
        Focus::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('?') => Action::Run(Command::Cancel),
            KeyCode::Char('q') => Action::Run(Command::Quit),
            KeyCode::Up | KeyCode::PageUp => Action::Scroll {
                up: true,
                page: key.code == KeyCode::PageUp,
            },
            KeyCode::Down | KeyCode::PageDown => Action::Scroll {
                up: false,
                page: key.code == KeyCode::PageDown,
            },
            _ => Action::Ignore,
        },
        Focus::Prefix => prefix_action(key, prefix),
        Focus::Terminal => {
            if is_prefix(key, prefix) {
                return Action::ArmPrefix;
            }
            if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                return Action::Scroll {
                    up: key.code == KeyCode::PageUp,
                    page: true,
                };
            }
            match key_to_input(key) {
                Some(input) => Action::Input(input),
                None => Action::Ignore,
            }
        }
    }
}

pub fn key_to_input(key: &KeyEvent) -> Option<Input> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let input = match key.code {
        KeyCode::Enter => KeyInput::Enter,
        KeyCode::Backspace => KeyInput::Backspace,
        KeyCode::Tab if !ctrl && !alt => KeyInput::Tab,
        KeyCode::Esc => KeyInput::Escape,
        KeyCode::Delete => KeyInput::Delete,
        KeyCode::Home => KeyInput::Home,
        KeyCode::End => KeyInput::End,
        KeyCode::Up => KeyInput::Arrow(Direction::Up),
        KeyCode::Down => KeyInput::Arrow(Direction::Down),
        KeyCode::Left => KeyInput::Arrow(Direction::Left),
        KeyCode::Right => KeyInput::Arrow(Direction::Right),
        KeyCode::F(n) if (1..=12).contains(&n) => KeyInput::Function(n),
        KeyCode::Char(ch) if alt && !ctrl => KeyInput::Alt(ch),
        KeyCode::Char(ch) if ctrl => KeyInput::Ctrl(ch),
        KeyCode::Char(ch) if !ctrl => KeyInput::Char(ch),
        _ => return None,
    };
    Some(Input::Key(input))
}

fn prefix_action(key: &KeyEvent, prefix: Prefix) -> Action {
    if is_prefix(key, prefix) {
        return Action::LiteralPrefix;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return Action::Ignore;
    }
    let ch = match key.code {
        KeyCode::Esc => ESC_KEY,
        // Some terminals report Shift+letter as the lowercase letter with
        // the Shift modifier.
        KeyCode::Char(ch) if key.modifiers.contains(KeyModifiers::SHIFT) => ch.to_ascii_uppercase(),
        KeyCode::Char(ch) => ch,
        _ => return Action::Ignore,
    };
    match COMMANDS.iter().find(|spec| spec.key == ch) {
        Some(spec) => Action::Run(spec.command),
        None => Action::Ignore,
    }
}

pub fn is_prefix(key: &KeyEvent, prefix: Prefix) -> bool {
    if key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::SHIFT) {
        return false;
    }
    let KeyCode::Char(ch) = key.code else {
        return false;
    };
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return ch.to_ascii_lowercase() == prefix.ctrl || Some(ch) == prefix.digit_alias();
    }
    (ch as u32) < 32 && ch as u8 == prefix.byte()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_term_core::encode_key;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn bytes(input: &Input) -> Vec<u8> {
        let Input::Key(key) = input else {
            panic!("expected a key");
        };
        encode_key(key, false).unwrap()
    }

    #[test]
    fn keys_become_the_wire_bytes() {
        let prefix = Prefix::default();
        let up = classify(
            &key(KeyCode::Up, KeyModifiers::empty()),
            prefix,
            Focus::Terminal,
        );
        let Action::Input(input) = up else {
            panic!("up: {up:?}");
        };
        assert_eq!(bytes(&input), b"\x1b[A");

        let f1 = classify(
            &key(KeyCode::F(1), KeyModifiers::empty()),
            prefix,
            Focus::Terminal,
        );
        let Action::Input(input) = f1 else {
            panic!("f1: {f1:?}");
        };
        assert_eq!(bytes(&input), b"\x1bOP");

        let ctrl_c = classify(
            &key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            prefix,
            Focus::Terminal,
        );
        let Action::Input(input) = ctrl_c else {
            panic!("ctrl-c: {ctrl_c:?}");
        };
        assert_eq!(bytes(&input), vec![0x03]);

        let kana = classify(
            &key(KeyCode::Char('あ'), KeyModifiers::empty()),
            prefix,
            Focus::Terminal,
        );
        let Action::Input(input) = kana else {
            panic!("kana: {kana:?}");
        };
        // Encoding a character is the session's job (core tests cover it).
        assert_eq!(input, Input::Key(KeyInput::Char('あ')));
    }

    #[test]
    fn prefix_dispatch() {
        let prefix = Prefix { ctrl: 'a' };
        let ctrl_a = key(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(
            classify(&ctrl_a, prefix, Focus::Terminal),
            Action::ArmPrefix
        );
        assert_eq!(
            classify(&ctrl_a, prefix, Focus::Prefix),
            Action::LiteralPrefix
        );
        assert_eq!(encode_key(&KeyInput::Ctrl('a'), false).unwrap(), vec![0x01]);

        assert_eq!(
            classify(
                &key(KeyCode::Char('c'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix
            ),
            Action::Run(Command::Connect)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('q'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix
            ),
            Action::Run(Command::Quit)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('L'), KeyModifiers::SHIFT),
                prefix,
                Focus::Prefix
            ),
            Action::Run(Command::LogStop)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('z'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix
            ),
            Action::Ignore
        );
        assert_eq!(
            classify(
                &key(KeyCode::PageUp, KeyModifiers::empty()),
                prefix,
                Focus::Terminal
            ),
            Action::Scroll {
                up: true,
                page: true
            }
        );
        assert_eq!(
            classify(
                &key(KeyCode::PageDown, KeyModifiers::empty()),
                prefix,
                Focus::Terminal
            ),
            Action::Scroll {
                up: false,
                page: true
            }
        );
        assert_eq!(
            classify(
                &key(KeyCode::PageUp, KeyModifiers::SHIFT),
                prefix,
                Focus::Terminal
            ),
            Action::Scroll {
                up: true,
                page: true
            }
        );

        let mut release = ctrl_a;
        release.kind = KeyEventKind::Release;
        assert_eq!(classify(&release, prefix, Focus::Terminal), Action::Ignore);
    }

    #[test]
    fn help_scrolls_with_up_down_and_pages() {
        let prefix = Prefix::default();
        let scroll = |code| classify(&key(code, KeyModifiers::empty()), prefix, Focus::Help);
        assert_eq!(
            scroll(KeyCode::Up),
            Action::Scroll {
                up: true,
                page: false
            }
        );
        assert_eq!(
            scroll(KeyCode::PageDown),
            Action::Scroll {
                up: false,
                page: true
            }
        );
        assert_eq!(scroll(KeyCode::Esc), Action::Run(Command::Cancel));
        assert_eq!(scroll(KeyCode::Char('?')), Action::Run(Command::Cancel));
    }

    #[test]
    fn is_prefix_agrees_with_the_parsed_prefix() {
        let ctrl = |ch| key(KeyCode::Char(ch), KeyModifiers::CONTROL);
        let z = crate::cli::parse_prefix("C-z").unwrap();
        assert!(is_prefix(&ctrl('z'), z));
        assert!(is_prefix(&ctrl('Z'), z));
        assert!(!is_prefix(&ctrl('a'), z));
        assert!(!is_prefix(
            &key(KeyCode::Char('z'), KeyModifiers::empty()),
            z
        ));
        assert_eq!(z.byte(), 0x1A);

        let backslash = crate::cli::parse_prefix("ctrl+\\").unwrap();
        assert_eq!(backslash.byte(), 0x1C);
        assert!(is_prefix(&ctrl('\\'), backslash));
        assert!(is_prefix(&ctrl('4'), backslash));
        assert!(!is_prefix(&ctrl('5'), backslash));
        assert_eq!(
            classify(&ctrl('\\'), backslash, Focus::Terminal),
            Action::ArmPrefix
        );
        assert_eq!(
            classify(&ctrl('\\'), backslash, Focus::Prefix),
            Action::LiteralPrefix
        );

        let bracket = crate::cli::parse_prefix("ctrl-]").unwrap();
        assert_eq!(bracket.byte(), 0x1D);
        assert!(is_prefix(&ctrl(']'), bracket));
        assert!(is_prefix(&ctrl('5'), bracket));
        assert!(!is_prefix(&ctrl('4'), bracket));
        assert!(is_prefix(
            &key(KeyCode::Char('\u{1d}'), KeyModifiers::empty()),
            bracket
        ));
        assert_eq!(Prefix::default().byte(), 0x01);
    }

    fn after_prefix(code: KeyCode, modifiers: KeyModifiers) -> Action {
        classify(&key(code, modifiers), Prefix::default(), Focus::Prefix)
    }

    #[test]
    fn every_table_key_runs_its_command() {
        for spec in COMMANDS {
            let code = if spec.key == ESC_KEY {
                KeyCode::Esc
            } else {
                KeyCode::Char(spec.key)
            };
            assert_eq!(
                after_prefix(code, KeyModifiers::empty()),
                Action::Run(spec.command),
                "{}",
                spec.key_text()
            );
        }
    }

    #[test]
    fn the_table_has_unique_keys_and_commands_in_display_order() {
        let keys: Vec<String> = COMMANDS.iter().map(CommandSpec::key_text).collect();
        assert_eq!(
            keys.join(" "),
            "c d r h b l B L s f x m u e E n N p t W / ? q Esc"
        );
        for (index, spec) in COMMANDS.iter().enumerate() {
            assert!(
                COMMANDS[..index]
                    .iter()
                    .all(|other| other.key != spec.key && other.command != spec.command),
                "{}",
                spec.key_text()
            );
            assert!(!spec.label.is_empty() && !spec.help.is_empty());
            assert!(spec.label.is_ascii() && spec.help.is_ascii());
        }
    }

    #[test]
    fn shift_turns_a_reported_lowercase_letter_into_its_capital() {
        let shift = KeyModifiers::SHIFT;
        assert_eq!(
            after_prefix(KeyCode::Char('l'), shift),
            Action::Run(Command::LogStop)
        );
        assert_eq!(
            after_prefix(KeyCode::Char('b'), shift),
            Action::Run(Command::LogBinary)
        );
        assert_eq!(
            after_prefix(KeyCode::Char('W'), shift),
            Action::Run(Command::SaveSettings)
        );
        assert_eq!(
            after_prefix(KeyCode::Char('l'), KeyModifiers::empty()),
            Action::Run(Command::LogStart)
        );
        assert_eq!(
            after_prefix(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Action::Ignore
        );
    }

    #[test]
    fn the_command_help_has_one_line_per_command() {
        let help = command_help();
        assert_eq!(help.lines().count(), COMMANDS.len());
        assert!(help.contains("  Esc  cancel"), "{help}");
        assert!(help.contains("  B    start a binary log"), "{help}");
    }
}
