//! The terminal's replies to queries, and the notes about the ones it drops.

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::event::{Event, EventListener};

pub(super) struct ReplyListener {
    pub(super) replies: Rc<RefCell<Vec<Vec<u8>>>>,
    pub(super) notes: Rc<RefCell<Vec<String>>>,
}

impl EventListener for ReplyListener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                if text.is_ascii() {
                    self.replies.borrow_mut().push(text.into_bytes());
                } else {
                    self.notes
                        .borrow_mut()
                        .push("Dropped a non-ASCII terminal reply".to_string());
                }
            }
            Event::ClipboardStore(_, _)
            | Event::ClipboardLoad(_, _)
            | Event::ColorRequest(_, _)
            | Event::TextAreaSizeRequest(_)
            | Event::Bell
            | Event::Title(_)
            | Event::ResetTitle
            | Event::Wakeup
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}
