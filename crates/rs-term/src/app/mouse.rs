//! Mouse events: reported to the device when it asked for them, otherwise
//! wheel scrolling and selection by mouse.

use crossterm::event::{KeyModifiers, MouseButton as TermButton, MouseEvent, MouseEventKind};
use rs_term_core::{viewport_to_line, Input, MouseButton, MouseKind, MouseMode, MouseReport};

use super::App;
use super::WHEEL_LINES;

/// Who handles a mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Encode it for the device.
    Device,
    /// Select text and scroll the history here.
    Local,
}

/// The device gets the mouse when reporting is on in the settings and the
/// device asked for it. Shift always keeps it local, so text can be selected
/// and the history scrolled while a program has the mouse.
fn route(enabled: bool, mode: MouseMode, shift: bool) -> Route {
    if enabled && mode != MouseMode::Off && !shift {
        Route::Device
    } else {
        Route::Local
    }
}

fn mouse_button(button: TermButton) -> MouseButton {
    match button {
        TermButton::Left => MouseButton::Left,
        TermButton::Middle => MouseButton::Middle,
        TermButton::Right => MouseButton::Right,
    }
}

fn mouse_kind(kind: MouseEventKind) -> Option<MouseKind> {
    Some(match kind {
        MouseEventKind::Down(button) => MouseKind::Press(mouse_button(button)),
        MouseEventKind::Up(button) => MouseKind::Release(mouse_button(button)),
        MouseEventKind::Drag(button) => MouseKind::Drag(mouse_button(button)),
        MouseEventKind::Moved => MouseKind::Move,
        MouseEventKind::ScrollUp => MouseKind::WheelUp,
        MouseEventKind::ScrollDown => MouseKind::WheelDown,
        MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => return None,
    })
}

/// A drag or a release that ends on the status row still belongs to the
/// terminal area: it lands on the last terminal row.
fn keeps_button_state(kind: MouseEventKind) -> bool {
    matches!(kind, MouseEventKind::Up(_) | MouseEventKind::Drag(_))
}

/// The report for `mouse` in a terminal area of `columns` x `rows` cells, or
/// `None` for an event that is not the device's: the status row (except the
/// end of a drag), or a horizontal wheel.
fn report_for(mouse: &MouseEvent, columns: u16, rows: u16) -> Option<MouseReport> {
    let kind = mouse_kind(mouse.kind)?;
    let last_row = rows.checked_sub(1)?;
    if mouse.row > last_row && !keeps_button_state(mouse.kind) {
        return None;
    }
    Some(MouseReport {
        kind,
        column: mouse.column.min(columns.saturating_sub(1)) as usize,
        row: mouse.row.min(last_row) as usize,
        shift: mouse.modifiers.contains(KeyModifiers::SHIFT),
        alt: mouse.modifiers.contains(KeyModifiers::ALT),
        ctrl: mouse.modifiers.contains(KeyModifiers::CONTROL),
    })
}

impl App {
    /// Whether mouse moves with no button held are wanted: only when the
    /// device asked for any-event tracking.
    pub fn wants_mouse_moves(&self) -> bool {
        self.settings.terminal.mouse_reporting && self.session.modes().mouse == MouseMode::AnyEvent
    }

    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        if self.modal.is_some() || self.help {
            return;
        }
        let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
        let mode = self.session.modes().mouse;
        match route(self.settings.terminal.mouse_reporting, mode, shift) {
            Route::Device => self.report_mouse(&mouse),
            Route::Local => self.local_mouse(&mouse),
        }
    }

    fn report_mouse(&mut self, mouse: &MouseEvent) {
        let rows = self.size.1.saturating_sub(1);
        if let Some(report) = report_for(mouse, self.size.0, rows) {
            self.send_input(Input::Mouse(report));
        }
    }

    fn local_mouse(&mut self, mouse: &MouseEvent) {
        let rows = self.size.1.saturating_sub(1);
        // The wheel scrolls anywhere, the status row included.
        match mouse.kind {
            MouseEventKind::ScrollUp => return self.session.scroll_lines(WHEEL_LINES),
            MouseEventKind::ScrollDown => return self.session.scroll_lines(-WHEEL_LINES),
            _ => {}
        }
        let Some(last_row) = rows.checked_sub(1) else {
            return;
        };
        if mouse.row > last_row && !keeps_button_state(mouse.kind) {
            return;
        }
        let row = mouse.row.min(last_row);
        match mouse.kind {
            MouseEventKind::Down(TermButton::Left) => {
                let (line, column) = self.cell_at(mouse.column, row);
                self.session.select_start(line, column);
            }
            MouseEventKind::Drag(TermButton::Left) => {
                let (line, column) = self.cell_at(mouse.column, row);
                self.session.select_update(line, column);
            }
            MouseEventKind::Up(TermButton::Left) => {
                if let Some(text) = self.session.selected_text() {
                    if !text.is_empty() {
                        self.copy_to_host(&text);
                    }
                }
            }
            _ => {}
        }
    }

    fn cell_at(&self, column: u16, row: u16) -> (i32, usize) {
        let view = self.session.viewport();
        let column = (column as usize).min(view.columns.saturating_sub(1));
        let line = viewport_to_line(row as usize, view.rows, view.display_offset);
        (line, column)
    }
}

#[cfg(test)]
mod tests {
    use rs_term_core::{IoEvent, Settings};

    use super::*;
    use crate::cli::Cli;

    fn event(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    /// An 80x24 app (23 terminal rows) with 100 lines of history, and the
    /// device asking for mouse reports when `device_mouse` is set.
    fn app_with_history(reporting: bool, device_mouse: bool) -> App {
        let mut settings = Settings::default();
        settings.terminal.mouse_reporting = reporting;
        let mut app = App::with_settings(Cli::default(), settings, None);
        // Without a port the app opens the port picker, which takes the mouse.
        app.close_modal();
        assert!(app.modal.is_none());
        app.on_resize(80, 24);
        let lines = "line\r\n".repeat(100);
        app.session.apply_event(IoEvent::Data(lines.into_bytes()));
        if device_mouse {
            app.session
                .apply_event(IoEvent::Data(b"\x1b[?1000h\x1b[?1006h".to_vec()));
        }
        app
    }

    fn offset(app: &App) -> usize {
        app.session.screen_content().display_offset
    }

    #[test]
    fn the_device_gets_the_mouse_only_when_enabled_asked_for_and_without_shift() {
        let modes = [
            MouseMode::X10,
            MouseMode::Normal,
            MouseMode::ButtonEvent,
            MouseMode::AnyEvent,
        ];
        for mode in modes {
            assert_eq!(route(true, mode, false), Route::Device);
            assert_eq!(route(true, mode, true), Route::Local);
            assert_eq!(route(false, mode, false), Route::Local);
        }
        assert_eq!(route(true, MouseMode::Off, false), Route::Local);
    }

    #[test]
    fn events_become_zero_based_reports_with_modifiers() {
        let mods = KeyModifiers::ALT | KeyModifiers::CONTROL;
        let report = report_for(
            &event(MouseEventKind::Down(TermButton::Right), 4, 2, mods),
            80,
            23,
        )
        .unwrap();
        assert_eq!(
            report,
            MouseReport {
                kind: MouseKind::Press(MouseButton::Right),
                column: 4,
                row: 2,
                shift: false,
                alt: true,
                ctrl: true,
            }
        );
        let kinds = [
            (
                MouseEventKind::Up(TermButton::Left),
                MouseKind::Release(MouseButton::Left),
            ),
            (
                MouseEventKind::Drag(TermButton::Middle),
                MouseKind::Drag(MouseButton::Middle),
            ),
            (MouseEventKind::Moved, MouseKind::Move),
            (MouseEventKind::ScrollUp, MouseKind::WheelUp),
            (MouseEventKind::ScrollDown, MouseKind::WheelDown),
        ];
        for (from, to) in kinds {
            let report = report_for(&event(from, 0, 0, KeyModifiers::NONE), 80, 23).unwrap();
            assert_eq!(report.kind, to);
        }
        assert!(report_for(
            &event(MouseEventKind::ScrollLeft, 0, 0, KeyModifiers::NONE),
            80,
            23
        )
        .is_none());
    }

    #[test]
    fn the_status_row_is_not_the_devices_but_a_drag_end_there_is_clamped() {
        let on_status = |kind| event(kind, 200, 23, KeyModifiers::NONE);
        assert!(report_for(&on_status(MouseEventKind::Down(TermButton::Left)), 80, 23).is_none());
        assert!(report_for(&on_status(MouseEventKind::ScrollUp), 80, 23).is_none());
        let release = report_for(&on_status(MouseEventKind::Up(TermButton::Left)), 80, 23).unwrap();
        assert_eq!((release.column, release.row), (79, 22));
    }

    #[test]
    fn the_wheel_scrolls_the_history_even_over_the_status_row() {
        let mut app = app_with_history(true, false);
        app.on_mouse(event(MouseEventKind::ScrollUp, 3, 23, KeyModifiers::NONE));
        assert_eq!(offset(&app), WHEEL_LINES as usize);
        app.on_mouse(event(MouseEventKind::ScrollDown, 3, 23, KeyModifiers::NONE));
        assert_eq!(offset(&app), 0);
    }

    #[test]
    fn a_device_with_the_mouse_gets_the_wheel_and_shift_keeps_it_local() {
        let mut app = app_with_history(true, true);
        assert_eq!(app.session.modes().mouse, MouseMode::Normal);
        app.on_mouse(event(MouseEventKind::ScrollUp, 3, 5, KeyModifiers::NONE));
        assert_eq!(offset(&app), 0);
        app.on_mouse(event(MouseEventKind::ScrollUp, 3, 5, KeyModifiers::SHIFT));
        assert_eq!(offset(&app), WHEEL_LINES as usize);
    }

    #[test]
    fn mouse_reporting_off_in_the_settings_keeps_the_wheel_local() {
        let mut app = app_with_history(false, true);
        app.on_mouse(event(MouseEventKind::ScrollUp, 3, 5, KeyModifiers::NONE));
        assert_eq!(offset(&app), WHEEL_LINES as usize);
    }

    #[test]
    fn moves_are_wanted_only_for_any_event_tracking() {
        let mut app = app_with_history(true, true);
        assert!(!app.wants_mouse_moves());
        app.session
            .apply_event(IoEvent::Data(b"\x1b[?1003h".to_vec()));
        assert!(app.wants_mouse_moves());
        app.settings.terminal.mouse_reporting = false;
        assert!(!app.wants_mouse_moves());
    }

    #[test]
    fn a_screen_row_maps_to_a_grid_line_and_the_column_is_clamped() {
        let mut app = app_with_history(false, false);
        assert_eq!(app.cell_at(10, 3), (3, 10));
        // Past the right edge the column is clamped.
        assert_eq!(app.cell_at(500, 3), (3, 79));
        // Scrolled back, the same screen row is that many lines higher.
        app.on_mouse(event(MouseEventKind::ScrollUp, 3, 5, KeyModifiers::NONE));
        let shown = offset(&app) as i32;
        assert_eq!(app.cell_at(10, 3), (3 - shown, 10));
    }
}
