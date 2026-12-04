//! Crossterm keys to session input, and the prefix-key state machine.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use rs_term_core::{encode_key, Direction, Input, KeyInput, KeypadKey, Modifiers};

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

/// What a key does. `alt_screen` is whether the device is on the alternate
/// screen: there, plain PgUp / PgDn belong to the device (Shift+PgUp /
/// PgDn still scroll the scrollback).
pub fn classify(key: &KeyEvent, prefix: Prefix, focus: Focus, alt_screen: bool) -> Action {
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
            if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                && scrolls_scrollback(key.modifiers, alt_screen)
            {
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

/// Shift+PgUp / PgDn scroll the scrollback. Plain ones do too, except on
/// the alternate screen. With Ctrl or Alt they go to the device.
fn scrolls_scrollback(modifiers: KeyModifiers, alt_screen: bool) -> bool {
    if modifiers.contains(KeyModifiers::SHIFT) {
        return true;
    }
    !alt_screen && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// The keypad key a character or Enter stands for.
fn keypad_key(code: KeyCode) -> Option<KeypadKey> {
    Some(match code {
        KeyCode::Char(digit @ '0'..='9') => KeypadKey::Digit(digit as u8 - b'0'),
        KeyCode::Char('.') => KeypadKey::Decimal,
        KeyCode::Char('+') => KeypadKey::Plus,
        KeyCode::Char('-') => KeypadKey::Minus,
        KeyCode::Char('*') => KeypadKey::Multiply,
        KeyCode::Char('/') => KeypadKey::Divide,
        KeyCode::Enter => KeypadKey::Enter,
        _ => return None,
    })
}

/// A key as session input. Navigation and function keys carry every
/// modifier; Alt on any other key is an `ESC` prefix; Ctrl on a character
/// is its control code; Shift on a character is already in the character.
pub fn key_to_input(key: &KeyEvent) -> Option<Input> {
    let mods = Modifiers {
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
        alt: key.modifiers.contains(KeyModifiers::ALT),
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
    };
    let alt_only = Modifiers {
        shift: false,
        ctrl: false,
        ..mods
    };
    // Only the kitty keyboard protocol reports the keypad apart.
    if key.state.contains(KeyEventState::KEYPAD) && !mods.ctrl && !mods.alt {
        if let Some(keypad) = keypad_key(key.code) {
            return Some(Input::Key(KeyInput::Keypad(keypad)));
        }
    }
    let input = match key.code {
        KeyCode::Enter => KeyInput::Enter.with_mods(alt_only),
        KeyCode::Backspace => KeyInput::Backspace.with_mods(alt_only),
        KeyCode::Esc => KeyInput::Escape.with_mods(alt_only),
        KeyCode::Tab if mods.ctrl => return None,
        KeyCode::Tab if mods.shift => KeyInput::BackTab.with_mods(alt_only),
        KeyCode::Tab => KeyInput::Tab.with_mods(alt_only),
        KeyCode::BackTab => KeyInput::BackTab.with_mods(alt_only),
        KeyCode::Delete => KeyInput::Delete.with_mods(mods),
        KeyCode::Insert => KeyInput::Insert.with_mods(mods),
        KeyCode::Home => KeyInput::Home.with_mods(mods),
        KeyCode::End => KeyInput::End.with_mods(mods),
        KeyCode::PageUp => KeyInput::PageUp.with_mods(mods),
        KeyCode::PageDown => KeyInput::PageDown.with_mods(mods),
        KeyCode::Up => KeyInput::Arrow(Direction::Up).with_mods(mods),
        KeyCode::Down => KeyInput::Arrow(Direction::Down).with_mods(mods),
        KeyCode::Left => KeyInput::Arrow(Direction::Left).with_mods(mods),
        KeyCode::Right => KeyInput::Arrow(Direction::Right).with_mods(mods),
        KeyCode::F(n) if (1..=20).contains(&n) => KeyInput::Function(n).with_mods(mods),
        KeyCode::Char(ch) if mods.ctrl => KeyInput::Ctrl(ch).with_mods(alt_only),
        KeyCode::Char(ch) if mods.alt => KeyInput::Alt(ch),
        KeyCode::Char(ch) => KeyInput::Char(ch),
        _ => return None,
    };
    Some(Input::Key(input))
}

/// The key after the prefix: a command. A Ctrl or Alt key that is not the
/// prefix goes to the port as it is; any other key that is no command is
/// dropped.
fn prefix_action(key: &KeyEvent, prefix: Prefix) -> Action {
    if is_prefix(key, prefix) {
        return Action::LiteralPrefix;
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return key_to_input(key).map_or(Action::Ignore, Action::Input);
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
mod proptests;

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
            false,
        );
        let Action::Input(input) = up else {
            panic!("up: {up:?}");
        };
        assert_eq!(bytes(&input), b"\x1b[A");

        let f1 = classify(
            &key(KeyCode::F(1), KeyModifiers::empty()),
            prefix,
            Focus::Terminal,
            false,
        );
        let Action::Input(input) = f1 else {
            panic!("f1: {f1:?}");
        };
        assert_eq!(bytes(&input), b"\x1bOP");

        let ctrl_c = classify(
            &key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            prefix,
            Focus::Terminal,
            false,
        );
        let Action::Input(input) = ctrl_c else {
            panic!("ctrl-c: {ctrl_c:?}");
        };
        assert_eq!(bytes(&input), vec![0x03]);

        let kana = classify(
            &key(KeyCode::Char('あ'), KeyModifiers::empty()),
            prefix,
            Focus::Terminal,
            false,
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
            classify(&ctrl_a, prefix, Focus::Terminal, false),
            Action::ArmPrefix
        );
        assert_eq!(
            classify(&ctrl_a, prefix, Focus::Prefix, false),
            Action::LiteralPrefix
        );
        assert_eq!(encode_key(&KeyInput::Ctrl('a'), false).unwrap(), vec![0x01]);

        assert_eq!(
            classify(
                &key(KeyCode::Char('c'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix,
                false
            ),
            Action::Run(Command::Connect)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('q'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix,
                false
            ),
            Action::Run(Command::Quit)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('L'), KeyModifiers::SHIFT),
                prefix,
                Focus::Prefix,
                false
            ),
            Action::Run(Command::LogStop)
        );
        assert_eq!(
            classify(
                &key(KeyCode::Char('z'), KeyModifiers::empty()),
                prefix,
                Focus::Prefix,
                false
            ),
            Action::Ignore
        );
        assert_eq!(
            classify(
                &key(KeyCode::PageUp, KeyModifiers::empty()),
                prefix,
                Focus::Terminal,
                false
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
                Focus::Terminal,
                false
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
                Focus::Terminal,
                false
            ),
            Action::Scroll {
                up: true,
                page: true
            }
        );

        let mut release = ctrl_a;
        release.kind = KeyEventKind::Release;
        assert_eq!(
            classify(&release, prefix, Focus::Terminal, false),
            Action::Ignore
        );
    }

    #[test]
    fn help_scrolls_with_up_down_and_pages() {
        let prefix = Prefix::default();
        let scroll = |code| {
            classify(
                &key(code, KeyModifiers::empty()),
                prefix,
                Focus::Help,
                false,
            )
        };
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
            classify(&ctrl('\\'), backslash, Focus::Terminal, false),
            Action::ArmPrefix
        );
        assert_eq!(
            classify(&ctrl('\\'), backslash, Focus::Prefix, false),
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
        classify(
            &key(code, modifiers),
            Prefix::default(),
            Focus::Prefix,
            false,
        )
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
            after_prefix(KeyCode::Char('z'), KeyModifiers::empty()),
            Action::Ignore
        );
    }

    #[test]
    fn a_ctrl_or_alt_key_after_the_prefix_goes_to_the_port() {
        assert_eq!(
            after_prefix(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Action::Input(Input::Key(KeyInput::Ctrl('c')))
        );
        assert_eq!(
            after_prefix(KeyCode::Char('x'), KeyModifiers::ALT),
            Action::Input(Input::Key(KeyInput::Alt('x')))
        );
        assert_eq!(
            after_prefix(KeyCode::Left, KeyModifiers::CONTROL),
            Action::Input(Input::Key(
                KeyInput::Arrow(Direction::Left).with_mods(mods(false, false, true))
            ))
        );
        // The prefix itself is still the literal prefix, and a Ctrl key
        // without a mapping is dropped.
        assert_eq!(
            after_prefix(KeyCode::Char('a'), KeyModifiers::CONTROL),
            Action::LiteralPrefix
        );
        assert_eq!(
            after_prefix(KeyCode::Tab, KeyModifiers::CONTROL),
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

    fn input(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyInput> {
        input_of(&key(code, modifiers))
    }

    fn input_of(event: &KeyEvent) -> Option<KeyInput> {
        match key_to_input(event) {
            Some(Input::Key(key)) => Some(key),
            Some(other) => panic!("not a key: {other:?}"),
            None => None,
        }
    }

    fn mods(shift: bool, alt: bool, ctrl: bool) -> Modifiers {
        Modifiers { shift, alt, ctrl }
    }

    #[test]
    fn back_tab_insert_and_high_function_keys_are_mapped() {
        let none = KeyModifiers::empty();
        assert_eq!(
            input(KeyCode::BackTab, KeyModifiers::SHIFT),
            Some(KeyInput::BackTab)
        );
        assert_eq!(
            input(KeyCode::Tab, KeyModifiers::SHIFT),
            Some(KeyInput::BackTab)
        );
        assert_eq!(input(KeyCode::Tab, none), Some(KeyInput::Tab));
        assert_eq!(input(KeyCode::Insert, none), Some(KeyInput::Insert));
        assert_eq!(input(KeyCode::F(13), none), Some(KeyInput::Function(13)));
        assert_eq!(input(KeyCode::F(20), none), Some(KeyInput::Function(20)));
        assert_eq!(input(KeyCode::F(21), none), None);
        let f13 = input(KeyCode::F(13), none).unwrap();
        assert_eq!(encode_key(&f13, false).unwrap(), b"\x1b[25~");
    }

    #[test]
    fn modifiers_ride_on_navigation_and_function_keys() {
        let wire = |code, modifiers| encode_key(&input(code, modifiers).unwrap(), false).unwrap();
        let ctrl_right = input(KeyCode::Right, KeyModifiers::CONTROL).unwrap();
        assert_eq!(
            ctrl_right,
            KeyInput::Arrow(Direction::Right).with_mods(mods(false, false, true))
        );
        assert_eq!(wire(KeyCode::Right, KeyModifiers::CONTROL), b"\x1b[1;5C");
        assert_eq!(wire(KeyCode::Left, KeyModifiers::ALT), b"\x1b[1;3D");
        assert_eq!(wire(KeyCode::Delete, KeyModifiers::SHIFT), b"\x1b[3;2~");
        assert_eq!(wire(KeyCode::Home, KeyModifiers::SHIFT), b"\x1b[1;2H");
        assert_eq!(
            wire(KeyCode::F(5), KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            b"\x1b[15;6~"
        );
    }

    #[test]
    fn alt_prefixes_any_key_with_escape() {
        let alt = KeyModifiers::ALT;
        assert_eq!(input(KeyCode::Char('x'), alt), Some(KeyInput::Alt('x')));
        assert_eq!(
            input(KeyCode::Char('X'), alt | KeyModifiers::SHIFT),
            Some(KeyInput::Alt('X'))
        );
        let backspace = input(KeyCode::Backspace, alt).unwrap();
        assert_eq!(encode_key(&backspace, false).unwrap(), vec![0x1b, 0x08]);
        assert_eq!(
            input(KeyCode::Enter, alt),
            Some(KeyInput::Enter.with_mods(mods(false, true, false)))
        );
        // Ctrl+Alt keeps the control code under the escape.
        let ctrl_alt = input(KeyCode::Char('c'), alt | KeyModifiers::CONTROL).unwrap();
        assert_eq!(encode_key(&ctrl_alt, false).unwrap(), vec![0x1b, 0x03]);
        // Plain Ctrl on a character and Shift on Enter stay as before.
        assert_eq!(
            input(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(KeyInput::Ctrl('c'))
        );
        assert_eq!(
            input(KeyCode::Enter, KeyModifiers::SHIFT),
            Some(KeyInput::Enter)
        );
    }

    #[test]
    fn the_keypad_needs_the_keypad_state() {
        let mut event = key(KeyCode::Char('5'), KeyModifiers::empty());
        assert_eq!(input_of(&event), Some(KeyInput::Char('5')));
        event.state = KeyEventState::KEYPAD;
        assert_eq!(
            input_of(&event),
            Some(KeyInput::Keypad(KeypadKey::Digit(5)))
        );
        for (code, want) in [
            (KeyCode::Char('.'), KeypadKey::Decimal),
            (KeyCode::Char('+'), KeypadKey::Plus),
            (KeyCode::Char('-'), KeypadKey::Minus),
            (KeyCode::Char('*'), KeypadKey::Multiply),
            (KeyCode::Char('/'), KeypadKey::Divide),
            (KeyCode::Enter, KeypadKey::Enter),
        ] {
            event.code = code;
            assert_eq!(input_of(&event), Some(KeyInput::Keypad(want)), "{code:?}");
        }
        // A keypad key that the terminal reports as navigation is navigation.
        event.code = KeyCode::Home;
        assert_eq!(input_of(&event), Some(KeyInput::Home));
    }

    fn page(modifiers: KeyModifiers, alt_screen: bool) -> Action {
        classify(
            &key(KeyCode::PageUp, modifiers),
            Prefix::default(),
            Focus::Terminal,
            alt_screen,
        )
    }

    #[test]
    fn page_keys_scroll_unless_the_device_is_on_the_alternate_screen() {
        let scroll_up = Action::Scroll {
            up: true,
            page: true,
        };
        let none = KeyModifiers::empty();
        assert_eq!(page(none, false), scroll_up);
        assert_eq!(page(KeyModifiers::SHIFT, false), scroll_up);
        assert_eq!(page(KeyModifiers::SHIFT, true), scroll_up);
        assert_eq!(
            page(none, true),
            Action::Input(Input::Key(KeyInput::PageUp))
        );
        let down = classify(
            &key(KeyCode::PageDown, none),
            Prefix::default(),
            Focus::Terminal,
            true,
        );
        assert_eq!(down, Action::Input(Input::Key(KeyInput::PageDown)));
        // Ctrl+PgUp is for the device on both screens.
        let ctrl = page(KeyModifiers::CONTROL, false);
        let Action::Input(Input::Key(key)) = ctrl else {
            panic!("ctrl+pgup: {ctrl:?}");
        };
        assert_eq!(encode_key(&key, false).unwrap(), b"\x1b[5;5~");
    }
}
