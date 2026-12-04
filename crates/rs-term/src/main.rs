//! Full-screen serial terminal. One process, one port.

mod app;
mod cli;
mod control;
mod copy;
mod keys;
#[cfg(test)]
mod proptest_config;
mod redraw;
mod signal;
mod status;
mod term;
mod view;

use std::io::{self, stdout, Write};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, MouseEventKind};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::app::App;
use crate::redraw::{Pacer, RedrawGate};
use crate::term::TermGuard;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "ctl") {
        std::process::exit(control::client::run(&args[1..]));
    }
    let cli = match cli::parse_os(args) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if cli.help {
        print!("{}", cli::HELP.as_str());
        return;
    }
    if cli.version {
        println!("{}", cli::version_line());
        return;
    }
    if let Err(error) = run(cli) {
        // `eprintln!` panics when stderr is a terminal that has gone away.
        let _ = writeln!(io::stderr(), "Cannot exit cleanly (OS: {error})");
        std::process::exit(1);
    }
}

fn run(cli: cli::Cli) -> io::Result<()> {
    term::install_panic_hook();
    signal::install()?;
    let _guard = TermGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let _ = terminal.hide_cursor();
    let mut app = App::new(cli);
    if app.title_enabled() {
        let _ = term::push_host_title();
    }
    let result = event_loop(&mut terminal, &mut app);
    // Close the port before `terminal` and `_guard` are dropped, on every
    // way out, so a failed draw cannot leave the port held.
    app.shutdown();
    // ratatui shows the cursor in its `Drop` and `eprintln!`s a failure, which
    // panics when the terminal is already gone (SIGHUP). Do it here and skip
    // the drop.
    let _ = terminal.show_cursor();
    std::mem::forget(terminal);
    match result {
        // A terminal that hung up is a quit, not a failure.
        Err(error) if signal::terminal_gone(&error) => Ok(()),
        other => other,
    }
}

/// Terminal events handled in one pass before the screen is drawn.
const EVENT_BATCH: usize = 64;

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<()> {
    let size = terminal.size()?;
    app.on_resize(size.width, size.height);
    let mut gate = RedrawGate::default();
    let mut pacer = Pacer::default();
    let mut dirty = true;
    // The host cursor style last sent; it changes rarely, so it is sent only
    // then. `draw` returns it when the cursor is placed by the host.
    let mut cursor_style = None;
    while !app.should_quit() {
        let now = Instant::now();
        let data = app.drain_serial();
        if data {
            pacer.activity(now);
        }
        dirty |= data;
        dirty |= app.sync_device();
        dirty |= app.sync_search();
        if let Some(status) = gate.frame(dirty, now, || app.status_view()) {
            let mut wanted = None;
            terminal.draw(|frame| wanted = view::draw_with(frame, app, status))?;
            term::apply_cursor_style(terminal.backend_mut(), wanted, &mut cursor_style)?;
            dirty = false;
        }
        // Serial data cannot wake this wait, so it is short while the line is
        // busy (see `Pacer`). Input wakes it at once.
        if signal::wait_event(pacer.wait(Instant::now()))? {
            // Everything already queued is handled before the next draw, so a
            // paste or a mouse drag costs one frame, not one per event.
            for _ in 0..EVENT_BATCH {
                dirty |= handle_event(app, event::read()?);
                if app.should_quit() || !signal::wait_event(Duration::ZERO)? {
                    break;
                }
            }
            pacer.activity(Instant::now());
        }
    }
    Ok(())
}

/// Applies one terminal event. True when the screen may have changed.
fn handle_event(app: &mut App, event: Event) -> bool {
    match event {
        Event::Key(key) => app.on_key(key),
        // Moves with no button held matter only to a device that asked.
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved && !app.wants_mouse_moves() => {
            return false
        }
        Event::Mouse(mouse) => app.on_mouse(mouse),
        Event::FocusGained => app.on_focus(true),
        Event::FocusLost => app.on_focus(false),
        Event::Resize(width, height) => app.on_resize(width, height),
        Event::Paste(text) => app.on_paste(text),
    }
    true
}
