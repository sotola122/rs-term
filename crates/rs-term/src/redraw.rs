//! Decides when the screen needs a draw and how long the loop may sleep, so an
//! idle session costs almost no CPU.

use std::time::{Duration, Instant};

use crate::status::StatusView;

/// Even with nothing visible changing, draw this often (covers anything the
/// other triggers cannot see, such as a terminal that lost its contents).
const MAX_IDLE: Duration = Duration::from_secs(1);

/// With no event and no data, the status view (it is built from strings) is
/// looked at this often. It catches changes that need no event: a message
/// that expires, the link, the log.
const LOOK_EVERY: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct RedrawGate {
    last_view: Option<StatusView>,
    last_draw: Option<Instant>,
    last_look: Option<Instant>,
}

impl RedrawGate {
    /// The status line to draw now, or `None` when nothing needs a draw.
    ///
    /// `dirty` is true when an input event, a resize, or received data was
    /// handled since the last draw. `view` builds the status view; it runs
    /// only when this call needs it, not on every loop pass.
    pub fn frame(
        &mut self,
        dirty: bool,
        now: Instant,
        view: impl FnOnce() -> StatusView,
    ) -> Option<&StatusView> {
        let stale = self
            .last_draw
            .is_none_or(|at| now.duration_since(at) >= MAX_IDLE);
        let look = self
            .last_look
            .is_none_or(|at| now.duration_since(at) >= LOOK_EVERY);
        if !(dirty || stale || look) {
            return None;
        }
        let view = view();
        self.last_look = Some(now);
        let changed = self.last_view.as_ref() != Some(&view);
        if !(dirty || stale || changed) {
            return None;
        }
        self.last_draw = Some(now);
        self.last_view = Some(view);
        self.last_view.as_ref()
    }
}

/// How long the loop waits for terminal input with nothing to do. Short while
/// the line is busy, so serial data (which has no way to wake the loop) is
/// shown within [`BUSY_WAIT`]; long when it is quiet.
pub const BUSY_WAIT: Duration = Duration::from_millis(10);
pub const QUIET_WAIT: Duration = Duration::from_millis(50);
/// How long after the last data or input the line counts as busy.
const BUSY_FOR: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Pacer {
    last_activity: Option<Instant>,
}

impl Pacer {
    /// Data arrived or the user did something.
    pub fn activity(&mut self, now: Instant) {
        self.last_activity = Some(now);
    }

    /// The wait for the next pass of the loop.
    pub fn wait(&self, now: Instant) -> Duration {
        match self.last_activity {
            Some(at) if now.duration_since(at) < BUSY_FOR => BUSY_WAIT,
            _ => QUIET_WAIT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::LinkState;

    fn view() -> StatusView {
        StatusView {
            colors: rs_term_core::default_palette().ui,
            prefix: false,
            port: "COM3".into(),
            frame: "115200 8N1".into(),
            encoding: "UTF-8".into(),
            link: LinkState::Open,
            log: "LOG off".into(),
            rx: 0,
            tx: 0,
            message: None,
            modem: None,
        }
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn a_theme_change_alone_draws() {
        let mut gate = RedrawGate::default();
        let start = Instant::now();
        assert!(gate.frame(false, start, view).is_some());
        let mut themed = view();
        themed.colors = rs_term_core::palette_by_name("light").unwrap().ui;
        let drawn = gate.frame(false, start + ms(100), || themed.clone());
        assert_eq!(drawn.map(|status| status == &themed), Some(true));
    }

    #[test]
    fn idle_does_not_draw_until_something_changes() {
        let mut gate = RedrawGate::default();
        let start = Instant::now();
        assert!(gate.frame(false, start, view).is_some(), "first frame");
        let soon = start + ms(100);
        assert!(gate.frame(false, soon, view).is_none());
        assert!(
            gate.frame(true, soon, view).is_some(),
            "an event was handled"
        );
        assert!(gate.frame(false, soon, view).is_none());
        let mut changed = view();
        changed.prefix = true;
        let later = soon + ms(100);
        assert!(
            gate.frame(false, later, || changed.clone()).is_some(),
            "status changed"
        );
        assert!(gate.frame(false, later, || changed.clone()).is_none());
    }

    #[test]
    fn an_idle_second_forces_a_draw() {
        let mut gate = RedrawGate::default();
        let start = Instant::now();
        assert!(gate.frame(false, start, view).is_some());
        assert!(gate.frame(false, start + ms(999), view).is_none());
        assert!(gate.frame(false, start + ms(1000), view).is_some());
    }

    #[test]
    fn the_status_view_is_built_only_when_it_is_needed() {
        let mut gate = RedrawGate::default();
        let start = Instant::now();
        let built = std::cell::Cell::new(0);
        let pass = |gate: &mut RedrawGate, dirty: bool, at: Duration| {
            gate.frame(dirty, start + at, || {
                built.set(built.get() + 1);
                view()
            })
            .is_some()
        };
        assert!(pass(&mut gate, false, ms(0)));
        // Ten quiet passes in the next 90 ms build nothing.
        for step in 1..=9 {
            assert!(!pass(&mut gate, false, ms(step * 10)));
        }
        assert_eq!(built.get(), 1);
        // The look at 100 ms builds once and finds no change.
        assert!(!pass(&mut gate, false, ms(100)));
        assert!(!pass(&mut gate, false, ms(110)));
        assert_eq!(built.get(), 2);
        // A handled event draws, and builds the view once for the frame.
        assert!(pass(&mut gate, true, ms(120)));
        assert_eq!(built.get(), 3);
    }

    #[test]
    fn the_loop_waits_briefly_while_busy_and_longer_when_quiet() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        assert_eq!(pacer.wait(start), QUIET_WAIT, "nothing has happened yet");
        pacer.activity(start);
        assert_eq!(pacer.wait(start), BUSY_WAIT);
        assert_eq!(pacer.wait(start + ms(999)), BUSY_WAIT);
        assert_eq!(pacer.wait(start + ms(1000)), QUIET_WAIT);
        pacer.activity(start + ms(1000));
        assert_eq!(pacer.wait(start + ms(1500)), BUSY_WAIT);
        // Data keeps the line busy however long it runs.
        for step in 1..=50 {
            pacer.activity(start + ms(1000 + step * 100));
        }
        assert_eq!(pacer.wait(start + ms(6000)), BUSY_WAIT);
    }
}
