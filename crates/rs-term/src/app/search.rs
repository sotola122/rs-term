//! Searching the scrollback (prefix `/`). The prompt takes plain text or
//! `re:REGEX`; Enter selects the newest match, then `n` / Up go to older and
//! `N` / Down to newer matches until Esc leaves and returns to the bottom.
//! Keys meant for the device are not sent meanwhile.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rs_term_core::{Message, SearchStatus};

use crate::keys::{self, Action, Focus};

use super::{App, Modal};

/// New output makes the matches stale; they are searched again at most this
/// often, so a busy line does not search the whole history every frame.
const REFRESH_EVERY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Search {
    /// The query while search mode is on.
    query: Option<String>,
    /// The last query, offered again by the prompt.
    last: String,
    /// The prompt's text is the offered last query, still unedited: the
    /// first key typed replaces it, Enter alone reuses it.
    pub(super) prefilled: bool,
    refreshed: Option<Instant>,
}

/// What the status line shows for a search.
fn status_text(query: &str, status: SearchStatus) -> String {
    if status.total == 0 {
        format!("Search: {query} (not found)")
    } else {
        format!("Search: {query} ({}/{})", status.current, status.total)
    }
}

impl App {
    /// Prefix `/`.
    pub(super) fn search_command(&mut self) {
        self.open_text(Modal::Search, self.search.last.clone());
        self.search.prefilled = !self.input.is_empty();
    }

    /// Enter in the prompt. An invalid pattern keeps the prompt open.
    pub(super) fn confirm_search(&mut self, input: &str) {
        let status = match self.session.search_start(input) {
            Ok(status) => status,
            Err(error) => {
                self.modal_error = Some(error);
                return;
            }
        };
        self.close_modal();
        self.search.last = input.to_string();
        if status.total == 0 {
            self.session.search_clear();
            self.search.query = None;
            self.session
                .set_message(Message::warn(status_text(input, status)));
        } else {
            self.search.query = Some(input.to_string());
            self.search.refreshed = Some(Instant::now());
        }
    }

    /// The status line while search mode is on.
    pub(super) fn search_text(&self) -> Option<String> {
        let query = self.search.query.as_deref()?;
        let status = self.session.search_status()?;
        Some(status_text(query, status))
    }

    /// Keys in search mode. True when `key` was used here or must not reach
    /// the device; prefix commands and scrolling still work.
    pub(super) fn search_key(&mut self, key: &KeyEvent) -> bool {
        if self.search.query.is_none() {
            return false;
        }
        if !self.prefix_armed {
            let plain = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc => {
                    self.leave_search();
                    return true;
                }
                KeyCode::Char('n') | KeyCode::Up if plain => {
                    self.session.search_step(true);
                    return true;
                }
                KeyCode::Char('N') | KeyCode::Down if plain => {
                    self.session.search_step(false);
                    return true;
                }
                _ => {}
            }
        }
        let focus = if self.prefix_armed {
            Focus::Prefix
        } else {
            Focus::Terminal
        };
        let alt_screen = self.session.modes().alt_screen;
        let to_device = matches!(
            keys::classify(key, self.prefix, focus, alt_screen),
            Action::Input(_) | Action::LiteralPrefix
        );
        if to_device {
            self.prefix_armed = false;
        }
        to_device
    }

    fn leave_search(&mut self) {
        self.search.query = None;
        self.session.search_clear();
        self.session.scroll_bottom();
    }

    /// Search again when output made the matches stale. True when the
    /// screen should be redrawn.
    pub fn sync_search(&mut self) -> bool {
        if self.search.query.is_none() || !self.session.search_stale() {
            return false;
        }
        let now = Instant::now();
        if self
            .search
            .refreshed
            .is_some_and(|at| now.duration_since(at) < REFRESH_EVERY)
        {
            return false;
        }
        self.session.search_refresh();
        self.search.refreshed = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEventKind;
    use rs_term_core::{IoEvent, Settings};

    use super::*;
    use crate::cli::Cli;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn app() -> App {
        let mut app = App::with_settings(Cli::default(), Settings::default(), None);
        // Without a port the app opens the port picker.
        app.close_modal();
        app.on_resize(80, 24);
        app
    }

    fn receive(app: &mut App, text: &str) {
        app.session
            .apply_event(IoEvent::Data(text.as_bytes().to_vec()));
    }

    fn with_history(app: &mut App) {
        for n in 0..100 {
            let word = if n % 10 == 3 { "Needle" } else { "hay" };
            receive(app, &format!("line {n:03} {word}\r\n"));
        }
        // Pushes line 093, the newest "Needle", off the 23 screen rows while
        // line 099 stays on them.
        for _ in 0..18 {
            receive(app, "pad\r\n");
        }
    }

    fn search_for(app: &mut App, query: &str) {
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(key(KeyCode::Char('/')));
        assert_eq!(app.modal, Some(Modal::Search));
        for ch in query.chars() {
            app.on_key(key(KeyCode::Char(ch)));
        }
        app.on_key(key(KeyCode::Enter));
    }

    fn message(app: &App) -> String {
        app.status_view().message.map(|(_, text)| text).unwrap()
    }

    fn offset(app: &App) -> usize {
        app.session.viewport().display_offset
    }

    #[test]
    fn enter_selects_the_newest_match_and_n_and_up_go_older() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        assert!(app.modal.is_none());
        assert_eq!(message(&app), "Search: needle (10/10)");
        assert!(offset(&app) > 0, "the newest match is in the history");
        app.on_key(key(KeyCode::Char('n')));
        assert_eq!(message(&app), "Search: needle (9/10)");
        app.on_key(key(KeyCode::Up));
        assert_eq!(message(&app), "Search: needle (8/10)");
        app.on_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert_eq!(message(&app), "Search: needle (9/10)");
        app.on_key(key(KeyCode::Down));
        assert_eq!(message(&app), "Search: needle (10/10)");
        app.on_key(key(KeyCode::Down));
        assert_eq!(message(&app), "Search: needle (10/10)");
    }

    #[test]
    fn esc_leaves_the_search_and_returns_to_the_bottom() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        app.on_key(key(KeyCode::Esc));
        assert_eq!(offset(&app), 0);
        assert!(app.search_text().is_none());
        assert!(app.with_snapshot(|snap| snap
            .cells
            .iter()
            .all(|c| c.highlight == rs_term_core::Highlight::None)));
        // `n` is an ordinary key again: it is not consumed here.
        assert!(!app.search_key(&key(KeyCode::Char('n'))));
    }

    #[test]
    fn nothing_found_says_so_and_does_not_enter_search_mode() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "absent");
        assert!(app.modal.is_none());
        assert_eq!(message(&app), "Search: absent (not found)");
        assert!(app.search_text().is_none());
        assert_eq!(offset(&app), 0);
    }

    #[test]
    fn an_invalid_regex_keeps_the_prompt_open_with_the_reason() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "re:(");
        assert_eq!(app.modal, Some(Modal::Search));
        assert!(app.modal_error.is_some());
        assert!(app.search_text().is_none());
    }

    #[test]
    fn a_regex_query_is_marked_in_the_viewport() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "re:line 09[0-9] hay");
        assert_eq!(message(&app), "Search: re:line 09[0-9] hay (9/9)");
        let current = app.with_snapshot(|snap| {
            snap.cells
                .iter()
                .filter(|cell| cell.highlight == rs_term_core::Highlight::Current)
                .count()
        });
        assert_eq!("line 099 hay".len(), current);
    }

    #[test]
    fn search_mode_keeps_typing_away_from_the_device_but_prefix_keys_work() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        assert!(app.search_key(&key(KeyCode::Char('x'))));
        assert!(app.search_key(&key(KeyCode::Enter)));
        // The prefix still arms, and its commands still run.
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(app.prefix_armed);
        app.on_key(key(KeyCode::Char('?')));
        assert!(app.help);
        // A release is no key press at all.
        let mut release = key(KeyCode::Esc);
        release.kind = KeyEventKind::Release;
        app.help = false;
        app.on_key(release);
        assert!(app.search_text().is_some());
    }

    #[test]
    fn the_prompt_offers_the_last_query_again() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        app.search_command();
        assert_eq!(app.input, "needle");
    }

    fn ctrl(app: &mut App, ch: char) {
        app.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.on_key(key(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn typing_replaces_the_offered_query_but_only_the_first_key_does() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        app.search_command();
        assert_eq!(app.input, "needle");
        type_text(&mut app, "ha");
        assert_eq!(app.input, "ha");
        type_text(&mut app, "y");
        assert_eq!(app.input, "hay");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(message(&app), "Search: hay (90/90)");
    }

    #[test]
    fn enter_alone_reuses_the_offered_query() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        app.on_key(key(KeyCode::Esc));
        assert!(app.search_text().is_none());
        app.search_command();
        app.on_key(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.search_text().unwrap(), "Search: needle (10/10)");
    }

    #[test]
    fn editing_keys_and_paste_also_replace_the_offered_query() {
        let edits: [fn(&mut App); 3] = [
            |app| app.on_key(key(KeyCode::Backspace)),
            |app| ctrl(app, 'u'),
            |app| ctrl(app, 'w'),
        ];
        for edit in edits {
            let mut app = app();
            with_history(&mut app);
            search_for(&mut app, "needle");
            app.search_command();
            edit(&mut app);
            assert_eq!(app.input, "");
            type_text(&mut app, "ab");
            assert_eq!(app.input, "ab");
        }
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        app.search_command();
        app.on_paste("hay\r\n".into());
        assert_eq!(app.input, "hay");
    }

    #[test]
    fn ctrl_u_clears_and_ctrl_w_deletes_the_word_before_the_end() {
        let mut app = app();
        app.open_text(Modal::LogPath, String::new());
        type_text(&mut app, "/tmp/my log.txt  ");
        ctrl(&mut app, 'w');
        assert_eq!(app.input, "/tmp/my ");
        ctrl(&mut app, 'w');
        assert_eq!(app.input, "");
        ctrl(&mut app, 'w');
        assert_eq!(app.input, "");
        type_text(&mut app, "abc def");
        ctrl(&mut app, 'u');
        assert_eq!(app.input, "");
        assert_eq!(app.modal, Some(Modal::LogPath));
        // Other Ctrl letters are not typed into the text.
        ctrl(&mut app, 'x');
        assert_eq!(app.input, "");
    }

    #[test]
    fn ctrl_u_resets_the_port_picker_selection() {
        let mut app = app();
        app.open_text(Modal::Picker, "ttyS".into());
        app.picker_index = 3;
        ctrl(&mut app, 'u');
        assert_eq!(app.input, "");
        assert_eq!(app.picker_index, 0);
    }

    #[test]
    fn new_output_refreshes_the_count_after_the_throttle() {
        let mut app = app();
        with_history(&mut app);
        search_for(&mut app, "needle");
        receive(&mut app, "one more Needle\r\n");
        assert!(!app.sync_search(), "throttled right after the search");
        app.search.refreshed = Some(Instant::now() - REFRESH_EVERY);
        assert!(app.sync_search());
        assert_eq!(message(&app), "Search: needle (10/11)");
        assert!(!app.sync_search(), "nothing changed since");
    }
}
