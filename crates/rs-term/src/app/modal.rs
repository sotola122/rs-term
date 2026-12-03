//! The modal dialogs (port picker, text prompts, theme picker) and their keys.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rs_term_core::{list_ports, palette_by_name, theme_names, Message, PortInfo, TerminalPalette};

use crate::cli;

use super::ports::{chosen_path, port_label, port_matches};
use super::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modal {
    Picker,
    SendString,
    SendFile,
    LogPath,
    BinaryLogPath,
    MacroPath,
    Baud,
    Encoding,
    Theme,
    Search,
    TransferMenu,
    TransferPath,
}

pub struct ModalBody {
    pub title: &'static str,
    pub lines: Vec<(String, bool)>,
    /// How many leading lines stay on screen when the rest scrolls to keep
    /// the selected line visible (the picker's input and notes).
    pub pinned: usize,
}

/// Ctrl+W: drop the white space before the cursor, then the word before it.
fn delete_word(input: &mut String) {
    let kept = input
        .trim_end()
        .trim_end_matches(|ch: char| !ch.is_whitespace());
    input.truncate(kept.len());
}

impl App {
    pub(super) fn scroll_help(&mut self, up: bool, page: bool) {
        let area = ratatui::layout::Rect::new(0, 0, self.size.0, self.size.1);
        let step = if page {
            crate::view::help_geometry(area).1.max(1)
        } else {
            1
        };
        let max = crate::view::help_max_scroll(area);
        self.help_scroll = if up {
            self.help_scroll.saturating_sub(step)
        } else {
            (self.help_scroll + step).min(max)
        };
    }

    /// Open the theme list with the current theme selected.
    pub(super) fn open_theme_picker(&mut self) {
        self.theme_before = Some(self.palette.name);
        self.picker_index = theme_names()
            .position(|name| name == self.palette.name)
            .unwrap_or(0);
        self.open_text(Modal::Theme, String::new());
    }

    /// Move the theme selection and preview that palette.
    fn move_theme(&mut self, delta: isize) {
        let count = theme_names().count();
        let next = (self.picker_index as isize + delta).clamp(0, count as isize - 1) as usize;
        self.picker_index = next;
        if let Some(palette) = theme_names().nth(next).and_then(palette_by_name) {
            self.apply_palette(palette);
        }
    }

    /// Put back the theme that was active when the picker opened.
    fn restore_theme(&mut self) {
        if let Some(palette) = self.theme_before.take().and_then(palette_by_name) {
            self.apply_palette(palette);
        }
    }

    /// Draw with `palette` from now on, and let the session answer the
    /// device's color queries (OSC 10, 11) with it too. Keeping a previewed
    /// theme needs nothing more: the preview already did this.
    fn apply_palette(&mut self, palette: TerminalPalette) {
        self.session.set_palette(palette.clone());
        self.palette = palette;
    }

    pub fn modal_body(&self) -> Option<ModalBody> {
        let modal = self.modal?;
        let mut lines = Vec::new();
        if let Some(error) = &self.modal_error {
            lines.push((error.clone(), false));
        }
        let mut pinned = None;
        let title = match modal {
            Modal::Picker => {
                lines.push((format!("> {}", self.input), false));
                if let Some(note) = &self.port_note {
                    lines.push((note.clone(), false));
                }
                let ports = self.filtered_ports();
                if ports.is_empty() && self.input.is_empty() {
                    lines.push(("No ports found. Type a path and press Enter".into(), false));
                }
                pinned = Some(lines.len());
                for (index, port) in ports.iter().enumerate() {
                    lines.push((
                        port_label(port),
                        index == self.picker_index.min(ports.len().saturating_sub(1)),
                    ));
                }
                "Port"
            }
            Modal::SendString => {
                lines.push((
                    "Text to send. Enter adds the transmit newline".into(),
                    false,
                ));
                lines.push((format!("> {}█", self.input), false));
                "Send string"
            }
            Modal::SendFile => {
                lines.push(("Path of the file to send".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Send file"
            }
            Modal::LogPath => {
                lines.push(("Path of the log file".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Start log"
            }
            Modal::BinaryLogPath => {
                lines.push(("Path of the binary log file".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Start binary log"
            }
            Modal::MacroPath => {
                lines.push(("Path of the macro file".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Run macro"
            }
            Modal::Baud => {
                lines.push(("Baud rate (1 to 4000000)".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Baud rate"
            }
            Modal::Encoding => {
                lines.push(("sjis or utf8".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Encoding"
            }
            Modal::Theme => {
                lines.push(("Up/Down preview  Enter keep  Esc cancel".into(), false));
                pinned = Some(lines.len());
                for (index, name) in theme_names().enumerate() {
                    lines.push((name.to_string(), index == self.picker_index));
                }
                "Theme"
            }
            Modal::Search => {
                lines.push(("Text, or re:REGEX. Case is ignored".into(), false));
                lines.push((format!("> {}█", self.input), false));
                "Search"
            }
            Modal::TransferMenu => {
                lines.extend(self.transfer_menu_lines());
                "File transfer"
            }
            Modal::TransferPath => {
                lines.push((self.transfer_prompt().into(), false));
                lines.push((format!("> {}█", self.input), false));
                self.transfer_title()
            }
        };
        let pinned = pinned.unwrap_or(lines.len());
        Some(ModalBody {
            title,
            lines,
            pinned,
        })
    }

    pub(super) fn on_modal_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let picker = self.modal == Some(Modal::Picker);
        if self.modal == Some(Modal::TransferMenu) {
            self.transfer_menu_key(key);
            return;
        }
        if self.modal == Some(Modal::Theme) {
            match key.code {
                KeyCode::Esc => {
                    self.restore_theme();
                    self.close_modal();
                }
                KeyCode::Enter => self.confirm_modal(),
                KeyCode::Up => self.move_theme(-1),
                KeyCode::Down => self.move_theme(1),
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.modal = None;
                self.input.clear();
                self.modal_error = None;
            }
            KeyCode::Enter => self.confirm_modal(),
            KeyCode::Backspace if !ctrl => self.edit_input(|input| {
                input.pop();
            }),
            KeyCode::Char('u') if ctrl && !alt => self.edit_input(String::clear),
            KeyCode::Char('w') if ctrl && !alt => self.edit_input(delete_word),
            KeyCode::Up if picker => self.move_picker(-1),
            KeyCode::Down if picker => self.move_picker(1),
            KeyCode::Char(ch) if !ctrl && !alt => self.edit_input(|input| input.push(ch)),
            _ => {}
        }
    }

    /// Pasted text goes into the prompt as typed text does, without line
    /// breaks.
    pub(super) fn paste_into_input(&mut self, text: &str) {
        self.edit_input(|input| input.extend(text.chars().filter(|ch| !matches!(ch, '\n' | '\r'))));
    }

    /// Change the prompt text with `edit`. An offered default (the search
    /// prompt's last query) is replaced, not edited, by the first change.
    fn edit_input(&mut self, edit: impl FnOnce(&mut String)) {
        if std::mem::take(&mut self.search.prefilled) {
            self.input.clear();
        }
        edit(&mut self.input);
        self.filter_changed();
    }

    /// The input text changed. In the picker it is the filter, so the
    /// selection goes back to the top of the new list.
    pub(super) fn filter_changed(&mut self) {
        if self.modal == Some(Modal::Picker) {
            self.picker_index = 0;
        }
    }

    pub(super) fn open_picker(&mut self) {
        match list_ports() {
            Ok(ports) => {
                self.ports = ports;
                self.port_note = None;
            }
            Err(error) => {
                self.ports.clear();
                self.port_note = Some(error.to_string());
            }
        }
        self.picker_index = 0;
        self.open_text(Modal::Picker, String::new());
    }

    pub(super) fn open_text(&mut self, modal: Modal, initial: String) {
        self.modal = Some(modal);
        self.input = initial;
        self.search.prefilled = false;
        self.modal_error = None;
        self.prefix_armed = false;
        self.help = false;
    }

    fn confirm_modal(&mut self) {
        let Some(modal) = self.modal else {
            return;
        };
        let input = self.input.clone();
        match modal {
            Modal::Picker => self.confirm_picker(&input),
            Modal::SendString => {
                self.close_modal();
                if let Err(error) = self.send_text(&format!("{input}\n")) {
                    self.session.set_message(Message::error(error.to_string()));
                }
            }
            Modal::SendFile => {
                if input.is_empty() {
                    self.modal_error = Some("Path is empty".into());
                    return;
                }
                self.close_modal();
                self.send_file(&input);
            }
            Modal::LogPath => {
                if input.is_empty() {
                    self.modal_error = Some("Path is empty".into());
                    return;
                }
                self.close_modal();
                let message = self.start_log(PathBuf::from(input));
                self.session.set_message(message);
            }
            Modal::BinaryLogPath => {
                if input.is_empty() {
                    self.modal_error = Some("Path is empty".into());
                    return;
                }
                self.close_modal();
                let message = self.start_binary_log(PathBuf::from(input));
                self.session.set_message(message);
            }
            Modal::MacroPath => {
                if input.is_empty() {
                    self.modal_error = Some("Path is empty".into());
                    return;
                }
                self.close_modal();
                self.run_macro_file(PathBuf::from(input));
            }
            Modal::Baud => match cli::parse_baud(&input) {
                Ok(baud) => {
                    self.close_modal();
                    self.set_baud(baud);
                }
                Err(error) => self.modal_error = Some(error),
            },
            Modal::Theme => {
                self.theme_before = None;
                self.settings.terminal.palette = self.palette.name.to_string();
                self.close_modal();
                self.session
                    .set_message(Message::info(format!("Theme: {}", self.palette.name)));
            }
            Modal::TransferMenu => self.open_transfer_path(),
            Modal::TransferPath => self.confirm_transfer_path(&input),
            Modal::Search => self.confirm_search(&input),
            Modal::Encoding => match cli::parse_encoding(&input) {
                Ok(encoding) => {
                    self.close_modal();
                    self.session.set_encoding(encoding);
                    self.settings.encoding = encoding;
                    let label = self.session.encoding().label();
                    self.session
                        .set_message(Message::info(format!("Encoding set to {label}")));
                }
                Err(error) => self.modal_error = Some(error),
            },
        }
    }

    fn confirm_picker(&mut self, input: &str) {
        let shown = self.filtered_ports();
        let Some(path) = chosen_path(input, &shown, self.picker_index) else {
            // Nothing listed and nothing typed: nothing to do (§6).
            return;
        };
        self.close_modal();
        self.connect_path(path);
    }

    pub(super) fn close_modal(&mut self) {
        self.modal = None;
        self.input.clear();
        self.modal_error = None;
    }

    fn filtered_ports(&self) -> Vec<&PortInfo> {
        self.ports
            .iter()
            .filter(|port| port_matches(port, &self.input))
            .collect()
    }

    fn move_picker(&mut self, delta: isize) {
        let len = self.filtered_ports().len();
        if len == 0 {
            self.picker_index = 0;
            return;
        }
        let current = self.picker_index.min(len - 1) as isize;
        let next = (current + delta).clamp(0, len as isize - 1);
        self.picker_index = next as usize;
    }
}
