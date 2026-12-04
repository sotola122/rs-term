//! `settings.toml` text of any shape: it loads or it is rejected with a message.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rs_term_core::load_settings_str;

fuzz_target!(|text: &str| {
    if let Err(message) = load_settings_str(text) {
        assert!(!message.is_empty());
    }
});
