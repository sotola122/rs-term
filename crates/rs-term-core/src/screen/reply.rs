//! What the terminal reports back: replies to queries, notes about the ones
//! it drops, and the device events (title, bell, clipboard store).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::term::color::{Colors, COUNT};
use alacritty_terminal::vte::ansi::Rgb as VteRgb;

use super::color::default_rgb;
use super::ApplyOutcome;
use crate::theme::TerminalPalette;

/// What the remote did that the frontend may want to show or act on, since
/// the last time it was taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceEvents {
    /// A new window title: `None` is no change, `Some(None)` a reset to the
    /// default title.
    pub title: Option<Option<String>>,
    /// The bell rang.
    pub bell: bool,
    /// Text the remote asked to store in the clipboard (OSC 52). The
    /// frontend decides whether to honor it.
    pub clipboard: Option<String>,
}

impl DeviceEvents {
    /// True when nothing happened.
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && !self.bell && self.clipboard.is_none()
    }

    /// Move the device events of `outcome` here. A later title or clipboard
    /// text replaces an earlier one.
    pub(crate) fn absorb(&mut self, outcome: &mut ApplyOutcome) {
        if let Some(title) = outcome.title.take() {
            self.title = Some(title);
        }
        self.bell |= std::mem::take(&mut outcome.bell);
        if let Some(text) = outcome.clipboard.take() {
            self.clipboard = Some(text);
        }
    }
}

/// Formats a color as the escape sequence the query asked for.
type ColorFormat = Arc<dyn Fn(VteRgb) -> String + Send + Sync + 'static>;

/// Everything `Term` reports during one `advance`, until the screen drains it.
#[derive(Default)]
pub(super) struct Events {
    pub(super) replies: Vec<Vec<u8>>,
    pub(super) notes: Vec<String>,
    pub(super) title: Option<Option<String>>,
    pub(super) bell: bool,
    pub(super) clipboard: Option<String>,
    color_queries: Vec<(usize, ColorFormat)>,
}

impl Events {
    fn push_reply(&mut self, text: String) {
        if text.is_ascii() {
            self.replies.push(text.into_bytes());
        } else {
            self.notes
                .push("Dropped a non-ASCII terminal reply".to_string());
        }
    }

    /// Answer the color queries `Term` queued, with the color in effect now:
    /// the override when one was set, the theme color otherwise.
    pub(super) fn answer_color_queries(&mut self, colors: &Colors, palette: &TerminalPalette) {
        for (slot, format) in std::mem::take(&mut self.color_queries) {
            if slot >= COUNT {
                continue;
            }
            let rgb = colors[slot].unwrap_or_else(|| default_rgb(slot, palette).into());
            self.push_reply(format(rgb));
        }
    }
}

pub(super) struct ReplyListener {
    pub(super) events: Rc<RefCell<Events>>,
}

impl EventListener for ReplyListener {
    fn send_event(&self, event: Event) {
        let mut events = self.events.borrow_mut();
        match event {
            Event::PtyWrite(text) => events.push_reply(text),
            Event::ColorRequest(slot, format) => events.color_queries.push((slot, format)),
            Event::Title(title) => events.title = Some(Some(title)),
            Event::ResetTitle => events.title = Some(None),
            Event::Bell => events.bell = true,
            Event::ClipboardStore(_, text) => events.clipboard = Some(text),
            // Never answered: the remote must not read the local clipboard.
            Event::ClipboardLoad(_, _)
            | Event::TextAreaSizeRequest(_)
            | Event::Wakeup
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}
