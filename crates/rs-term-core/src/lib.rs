//! Serial sessions for rs-term.
//!
//! This crate does not depend on GPUI. The frontend (rs-term) owns the one session and all UI.

mod codec;
mod config;
mod error;
mod log;
mod macros;
mod screen;
mod serial;
mod session;
mod theme;
mod transfer;

#[cfg(feature = "fuzzing")]
pub mod fuzzing;
#[cfg(test)]
mod lean_json;
#[cfg(kani)]
mod proofs;
#[cfg(test)]
mod proptest_config;

pub use codec::{Newline, ReceiveNewline, SessionEncoding, TransmitNewline};
pub use config::{
    load_settings_file, load_settings_str, log_dir_from_env, parse_receive_newline,
    parse_transmit_newline, resolve_log_dir, save_settings_values, settings_path,
    settings_path_from_env, windows_log_dir, windows_settings_path, BackspaceKey, ControlSettings,
    DirEnv, LogSettings, OsKind, SavedValues, SendSettings, SerialSettings, Settings,
    TerminalSettings, TransferSettings,
};
pub use theme::{
    canonical_theme_name, contrast_ratio, default_palette, palette_by_name, theme_list,
    theme_names, TerminalPalette, UiColors, DEFAULT_THEME,
};

pub use error::{LogError, OpenError, PortError, SessionError};
pub use log::{
    expand_log_name, port_token, suggested_binary_log_path, suggested_log_path, validate_log_name,
    LogCommand, LogSession, LogTarget, Rotate, Timestamp,
};
pub use macros::{MacroAction, MacroEngine, MacroError};
pub use screen::{
    ambiguous_wide_auto, AmbiguousWidth, AnsiName, CellColor, CellFlags, ConsoleEnv, CursorKind,
    DeviceEvents, Highlight, MouseEncoding, MouseMode, Rgb, ScreenCell, ScreenCursor,
    ScreenSnapshot, SearchStatus, TermModes, Viewport,
};
pub use serial::{
    list_ports, parse_switch, port_in_use_by_other, DataBits, Flow, InUse, ModemLines, Parity,
    PortInfo, PortKind, SerialParams, StopBits, UsbIdentity, MAX_PENDING, READ_TIMEOUT,
    WRITE_TIMEOUT,
};
pub use session::{
    encode_key, encode_mouse, focus_report, line_to_viewport, viewport_to_line, Direction, EventRx,
    Input, IoEvent, KeyInput, KeypadKey, Link, Message, Modifiers, MouseButton, MouseKind,
    MouseReport, OpenedPort, PendingOpen, ReconnectPolicy, ScreenConfig, Session, SessionConfig,
    Severity, WaitReason,
};
pub use transfer::{start, Protocol, Transfer, TransferJob, TransferProgress, TransferStatus};
