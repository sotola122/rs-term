//! Mouse wheel scrolling and selection by mouse.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use rs_term_core::viewport_to_line;

use crate::copy::copy_text;

use super::App;
use super::WHEEL_LINES;

impl App {
    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        if self.modal.is_some() || self.help {
            return;
        }
        let term_rows = self.size.1.saturating_sub(1);
        if mouse.row >= term_rows {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.session.scroll_lines(WHEEL_LINES),
            MouseEventKind::ScrollDown => self.session.scroll_lines(-WHEEL_LINES),
            MouseEventKind::Down(MouseButton::Left) => {
                let (line, column) = self.cell_at(mouse.column, mouse.row);
                self.session.select_start(line, column);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let (line, column) = self.cell_at(mouse.column, mouse.row);
                self.session.select_update(line, column);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(text) = self.session.selected_text() {
                    if !text.is_empty() {
                        let _ = copy_text(&text);
                    }
                }
            }
            _ => {}
        }
    }

    fn cell_at(&self, column: u16, row: u16) -> (i32, usize) {
        let snap = self.session.screen_content();
        let column = (column as usize).min(snap.columns.saturating_sub(1));
        let line = viewport_to_line(row as usize, snap.rows, snap.display_offset);
        (line, column)
    }
}
