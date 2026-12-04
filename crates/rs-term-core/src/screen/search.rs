//! Search over the scrollback and the screen.
//!
//! A search runs alacritty's regex iterator over the whole grid once and keeps
//! the matches, oldest first. Wrapped lines match as one line. Stepping only
//! moves an index, so it costs nothing. New output makes the stored matches
//! stale (`Screen::search_stale`); `Screen::search_refresh` runs the search
//! again and keeps the position counted from the oldest match, which new
//! output at the bottom does not disturb.

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point};
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};

use super::{Highlight, Screen, ScreenCell};

/// Most matches kept. A pattern such as `re:.` matches every cell; the rest
/// of the history is not searched then.
const MAX_MATCHES: usize = 50_000;

/// Where a search stands, for the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchStatus {
    /// The current match, counted from the oldest as 1; 0 when there is none.
    pub current: usize,
    pub total: usize,
}

pub(super) struct SearchState {
    regex: RegexSearch,
    matches: Vec<Match>,
    current: Option<usize>,
    /// `Screen::content_gen` the matches were found at.
    found_at: u64,
}

/// The pattern for `query`: `re:` starts a regular expression, anything else
/// is literal text. Both ignore case; a regular expression can turn that off
/// with `(?-i)`.
pub(super) fn pattern(query: &str) -> Result<String, String> {
    if let Some(expression) = query.strip_prefix("re:") {
        if expression.is_empty() {
            return Err("Regular expression is empty".into());
        }
        return Ok(format!("(?i){expression}"));
    }
    if query.is_empty() {
        return Err("Search text is empty".into());
    }
    Ok(format!("(?i){}", escape(query)))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

impl SearchState {
    fn status(&self) -> SearchStatus {
        SearchStatus {
            current: self.current.map_or(0, |index| index + 1),
            total: self.matches.len(),
        }
    }
}

impl Screen {
    /// Start a search (replacing any earlier one) and select the newest
    /// match, scrolling to it when it is not on screen. An invalid pattern is
    /// an error and leaves the earlier search alone.
    pub(crate) fn search_start(&mut self, query: &str) -> Result<SearchStatus, String> {
        let pattern = pattern(query)?;
        let mut regex =
            RegexSearch::new(&pattern).map_err(|_| String::from("Invalid regular expression"))?;
        let matches = self.find_matches(&mut regex);
        let current = matches.len().checked_sub(1);
        let state = SearchState {
            regex,
            matches,
            current,
            found_at: self.content_gen,
        };
        let status = state.status();
        self.search = Some(state);
        self.reveal_current();
        Ok(status)
    }

    /// Move to the next older (`older`) or newer match and scroll to it. The
    /// ends stay put. `None` without a search.
    pub(crate) fn search_step(&mut self, older: bool) -> Option<SearchStatus> {
        let state = self.search.as_mut()?;
        if let Some(index) = state.current {
            state.current = Some(if older {
                index.saturating_sub(1)
            } else {
                (index + 1).min(state.matches.len() - 1)
            });
        }
        let status = state.status();
        self.reveal_current();
        Some(status)
    }

    pub(crate) fn search_clear(&mut self) {
        self.search = None;
    }

    pub(crate) fn search_status(&self) -> Option<SearchStatus> {
        self.search.as_ref().map(SearchState::status)
    }

    /// The screen changed since the matches were found.
    pub(crate) fn search_stale(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|state| state.found_at != self.content_gen)
    }

    /// Search again over the changed grid. The viewport stays where it is.
    pub(crate) fn search_refresh(&mut self) {
        let Some(mut state) = self.search.take() else {
            return;
        };
        state.matches = self.find_matches(&mut state.regex);
        let last = state.matches.len().checked_sub(1);
        // With no current match to keep (the search found nothing before),
        // the newest new match becomes current, as `search_start` does.
        state.current = match state.current {
            Some(index) => last.map(|last| index.min(last)),
            None => last,
        };
        state.found_at = self.content_gen;
        self.search = Some(state);
    }

    fn find_matches(&self, regex: &mut RegexSearch) -> Vec<Match> {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        RegexIter::new(start, end, Direction::Right, &self.term, regex)
            .take(MAX_MATCHES)
            .collect()
    }

    /// Scroll so the current match is on screen: unchanged when it already
    /// is, else with its first line in the middle of the screen.
    fn reveal_current(&mut self) {
        let Some(found) = self
            .search
            .as_ref()
            .and_then(|state| state.matches.get(state.current?))
        else {
            return;
        };
        let (first, last) = (found.start().line.0, found.end().line.0);
        let rows = self.term.screen_lines() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let top = -offset;
        if first >= top && last < top + rows {
            return;
        }
        let history = self.term.history_size() as i32;
        let target = (rows / 2 - first).clamp(0, history);
        self.term.scroll_display(Scroll::Delta(target - offset));
    }

    /// Mark the cells of the matches in the viewport. `cells` is the
    /// viewport, row by row.
    pub(super) fn mark_matches(&self, cells: &mut [ScreenCell]) {
        let Some(state) = &self.search else {
            return;
        };
        let columns = self.columns;
        let offset = self.term.grid().display_offset() as i32;
        let top = Point::new(Line(-offset), Column(0));
        let bottom = Point::new(Line(self.rows as i32 - 1 - offset), Column(columns - 1));
        let slot = |point: Point| (point.line.0 + offset) as usize * columns + point.column.0;
        let first = state.matches.partition_point(|found| *found.end() < top);
        for (index, found) in state.matches.iter().enumerate().skip(first) {
            if *found.start() > bottom {
                break;
            }
            let from = slot((*found.start()).max(top));
            let to = slot((*found.end()).min(bottom));
            let highlight = if state.current == Some(index) {
                Highlight::Current
            } else {
                Highlight::Match
            };
            for cell in cells.iter_mut().take(to + 1).skip(from) {
                cell.highlight = highlight;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Newline, ReceiveNewline, SessionEncoding, TransmitNewline};
    use crate::screen::ScreenSnapshot;
    use crate::theme::default_palette;

    fn screen(columns: usize, rows: usize) -> Screen {
        Screen::new(
            columns,
            rows,
            1000,
            SessionEncoding::Utf8,
            Newline {
                receive: ReceiveNewline::Cr,
                transmit: TransmitNewline::Cr,
            },
            false,
            default_palette(),
        )
    }

    fn feed(screen: &mut Screen, lines: &[&str]) {
        for line in lines {
            screen.apply_bytes(format!("{line}\r\n").as_bytes());
        }
    }

    /// `(row, column, highlight)` of every marked cell in the viewport.
    fn marked(screen: &Screen) -> Vec<(usize, usize, Highlight)> {
        let snap = screen.snapshot();
        snap.cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.highlight != Highlight::None)
            .map(|(index, cell)| (index / snap.columns, index % snap.columns, cell.highlight))
            .collect()
    }

    fn numbered(count: usize) -> Vec<String> {
        (0..count)
            .map(|n| format!("line {n:03} {}", if n % 10 == 3 { "Needle" } else { "hay" }))
            .collect()
    }

    fn feed_numbered(screen: &mut Screen, count: usize) {
        let lines = numbered(count);
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        feed(screen, &refs);
    }

    #[test]
    fn plain_text_ignores_case_and_selects_the_newest_match() {
        let mut screen = screen(40, 6);
        feed_numbered(&mut screen, 50);
        for query in ["needle", "NEEDLE", "Needle"] {
            let status = screen.search_start(query).unwrap();
            assert_eq!(
                status,
                SearchStatus {
                    current: 5,
                    total: 5
                },
                "{query}"
            );
        }
        assert_eq!(
            screen.search_start("no such text").unwrap(),
            SearchStatus {
                current: 0,
                total: 0
            }
        );
    }

    #[test]
    fn plain_text_is_literal_and_a_regex_needs_the_prefix() {
        let mut screen = screen(40, 6);
        feed(&mut screen, &["a.c", "abc", "a+c", "aac"]);
        assert_eq!(screen.search_start("a.c").unwrap().total, 1);
        assert_eq!(screen.search_start("re:a.c").unwrap().total, 4);
        assert_eq!(screen.search_start("re:a[.+b]c").unwrap().total, 3);
        assert_eq!(screen.search_start("a+c").unwrap().total, 1);
        // A regex ignores case too, unless it says otherwise.
        feed(&mut screen, &["ABC"]);
        assert_eq!(screen.search_start("re:abc").unwrap().total, 2);
        assert_eq!(screen.search_start("re:(?-i)abc").unwrap().total, 1);
    }

    #[test]
    fn bad_input_is_an_error_and_keeps_the_earlier_search() {
        let mut screen = screen(40, 6);
        feed(&mut screen, &["one", "two"]);
        screen.search_start("one").unwrap();
        assert!(screen.search_start("").is_err());
        assert!(screen.search_start("re:").is_err());
        assert!(screen.search_start("re:(").is_err());
        assert_eq!(
            screen.search_status(),
            Some(SearchStatus {
                current: 1,
                total: 1
            })
        );
    }

    #[test]
    fn stepping_goes_older_and_newer_and_stops_at_the_ends() {
        let mut screen = screen(40, 6);
        feed_numbered(&mut screen, 50);
        assert_eq!(screen.search_start("needle").unwrap().current, 5);
        let older: Vec<usize> = (0..6)
            .map(|_| screen.search_step(true).unwrap().current)
            .collect();
        assert_eq!(older, [4, 3, 2, 1, 1, 1]);
        let newer: Vec<usize> = (0..6)
            .map(|_| screen.search_step(false).unwrap().current)
            .collect();
        assert_eq!(newer, [2, 3, 4, 5, 5, 5]);
        screen.search_clear();
        assert!(screen.search_step(true).is_none());
        assert!(screen.search_status().is_none());
    }

    #[test]
    fn a_match_across_a_wrapped_line_is_one_match() {
        let mut screen = screen(10, 6);
        screen.apply_bytes(b"abcdefghijklmnopqrst\r\nxyz\r\n");
        let status = screen.search_start("hijkl").unwrap();
        assert_eq!(
            status,
            SearchStatus {
                current: 1,
                total: 1
            }
        );
        let cells = marked(&screen);
        let want: Vec<(usize, usize, Highlight)> = vec![
            (0, 7, Highlight::Current),
            (0, 8, Highlight::Current),
            (0, 9, Highlight::Current),
            (1, 0, Highlight::Current),
            (1, 1, Highlight::Current),
        ];
        assert_eq!(cells, want);
        // Not across a real line end.
        assert_eq!(screen.search_start("tx").unwrap().total, 0);
    }

    #[test]
    fn matches_are_marked_and_the_current_one_is_distinct() {
        let mut screen = screen(20, 6);
        feed(&mut screen, &["xx foo xx", "foo", "bar"]);
        screen.search_start("foo").unwrap();
        let want = vec![
            (0, 3, Highlight::Match),
            (0, 4, Highlight::Match),
            (0, 5, Highlight::Match),
            (1, 0, Highlight::Current),
            (1, 1, Highlight::Current),
            (1, 2, Highlight::Current),
        ];
        assert_eq!(marked(&screen), want);
        screen.search_step(true);
        let current: Vec<usize> = marked(&screen)
            .iter()
            .filter(|(_, _, highlight)| *highlight == Highlight::Current)
            .map(|(row, ..)| *row)
            .collect();
        assert_eq!(current, [0, 0, 0]);
        screen.search_clear();
        assert!(marked(&screen).is_empty());
    }

    #[test]
    fn a_wide_match_marks_both_of_its_cells() {
        let mut screen = screen(20, 4);
        feed(&mut screen, &["ab\u{3042}cd"]);
        screen.search_start("\u{3042}").unwrap();
        let columns: Vec<usize> = marked(&screen).iter().map(|(_, col, _)| *col).collect();
        assert_eq!(columns, [2, 3]);
    }

    #[test]
    fn the_viewport_scrolls_to_a_match_only_when_it_is_off_screen() {
        let mut screen = screen(40, 6);
        feed_numbered(&mut screen, 100);
        // The newest match is line 93, in the history behind the 6 rows.
        screen.search_start("needle").unwrap();
        let offset = screen.viewport().display_offset;
        assert!(offset > 0);
        let rows = screen.snapshot();
        let current_rows: Vec<usize> = marked(&screen)
            .iter()
            .filter(|(.., h)| *h == Highlight::Current)
            .map(|(row, ..)| *row)
            .collect();
        assert!(!current_rows.is_empty() && current_rows.iter().all(|row| *row == current_rows[0]));
        let text: String = (0..40)
            .map(|col| rows.cells[current_rows[0] * 40 + col].text.clone())
            .collect();
        assert!(text.starts_with("line 093"), "{text:?}");
        // Stepping to a match that is on screen leaves the viewport alone.
        screen.scroll_bottom();
        feed(&mut screen, &["line 100 Needle"]);
        screen.search_refresh();
        screen.search_step(false);
        assert_eq!(screen.viewport().display_offset, 0);
        assert_eq!(
            marked(&screen)
                .iter()
                .filter(|(.., h)| *h == Highlight::Current)
                .count(),
            6
        );
    }

    #[test]
    fn a_refresh_after_new_output_keeps_the_position_from_the_oldest() {
        let mut screen = screen(40, 6);
        feed_numbered(&mut screen, 50);
        screen.search_start("needle").unwrap();
        screen.search_step(true);
        screen.search_step(true);
        assert_eq!(screen.search_status().unwrap().current, 3);
        assert!(!screen.search_stale());
        feed(&mut screen, &["one more Needle"]);
        assert!(screen.search_stale());
        screen.search_refresh();
        assert!(!screen.search_stale());
        assert_eq!(
            screen.search_status(),
            Some(SearchStatus {
                current: 3,
                total: 6
            })
        );
    }

    #[test]
    fn a_reused_snapshot_equals_a_fresh_one() {
        let mut screen = screen(30, 8);
        let mut reused = ScreenSnapshot::default();
        feed_numbered(&mut screen, 20);
        screen.snapshot_into(&mut reused);
        assert_eq!(reused, screen.snapshot());
        // Wide text, colors, a selection and a search change the contents.
        screen.apply_bytes("\x1b[31;1mred\x1b[0m \u{3042}\u{3044} e\u{301}\r\n".as_bytes());
        screen.select_start(2, 1);
        screen.select_update(3, 5);
        screen.search_start("hay").unwrap();
        screen.scroll_lines(4);
        screen.snapshot_into(&mut reused);
        assert_eq!(reused, screen.snapshot());
        // A bigger and a smaller grid, over the same buffer.
        for (columns, rows) in [(50, 12), (12, 3), (30, 8)] {
            screen.resize(columns, rows);
            screen.snapshot_into(&mut reused);
            assert_eq!(reused.cells.len(), columns * rows);
            assert_eq!(reused, screen.snapshot());
        }
    }

    #[test]
    fn the_viewport_reports_size_and_scroll_without_a_snapshot() {
        let mut screen = screen(30, 8);
        feed_numbered(&mut screen, 40);
        screen.scroll_lines(5);
        let viewport = screen.viewport();
        let snap = screen.snapshot();
        assert_eq!(
            (viewport.columns, viewport.rows, viewport.display_offset),
            (snap.columns, snap.rows, snap.display_offset)
        );
        assert_eq!(viewport.display_offset, 5);
    }
}
