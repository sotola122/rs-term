//! OSC 52, plus the OS clipboard when it can be opened.

use std::io::Write;

/// Sets the OS clipboard. A plain function so tests can swap it.
pub type SetClipboard = fn(&str) -> Result<(), String>;

pub fn set_os_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    clipboard
        .set_text(text.to_string())
        .map_err(|error| error.to_string())
}

/// Copies `text` through OSC 52 written to `out` and through `set_clipboard`.
/// Either one working counts as copied; the error says why both failed.
pub fn copy_with(
    out: &mut dyn Write,
    text: &str,
    set_clipboard: SetClipboard,
) -> Result<(), String> {
    let osc = write!(out, "{}", osc52(text)).and_then(|()| out.flush());
    let clipboard = set_clipboard(text);
    match (osc, clipboard) {
        (Err(osc), Err(clipboard)) => Err(format!(
            "OSC 52 write failed (OS: {osc}); clipboard: {clipboard}"
        )),
        _ => Ok(()),
    }
}

pub fn clipboard_text() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    clipboard.get_text().ok()
}

pub fn osc52(text: &str) -> String {
    format!("\u{1b}]52;c;{}\u{7}", base64_encode(text.as_bytes()))
}

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        let n =
            ((data[index] as u32) << 16) | ((data[index + 1] as u32) << 8) | data[index + 2] as u32;
        push_group(&mut out, n, 4);
        index += 3;
    }
    match data.len() - index {
        1 => {
            let n = (data[index] as u32) << 16;
            push_group(&mut out, n, 2);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[index] as u32) << 16) | ((data[index + 1] as u32) << 8);
            push_group(&mut out, n, 3);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn push_group(out: &mut String, n: u32, chars: usize) {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let shifts = [18, 12, 6, 0];
    for shift in shifts.into_iter().take(chars) {
        out.push(TABLE[((n >> shift) & 63) as usize] as char);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_carries_standard_base64() {
        let seq = osc52("hi");
        assert_eq!(seq, "\u{1b}]52;c;aGk=\u{7}");
    }

    struct BrokenOut;

    impl Write for BrokenOut {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("closed"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn clipboard_ok(_: &str) -> Result<(), String> {
        Ok(())
    }

    fn clipboard_err(_: &str) -> Result<(), String> {
        Err("no display".into())
    }

    #[test]
    fn osc52_alone_counts_as_copied() {
        let mut out = Vec::new();
        assert_eq!(copy_with(&mut out, "hi", clipboard_err), Ok(()));
        assert_eq!(out, osc52("hi").into_bytes());
    }

    #[test]
    fn the_os_clipboard_alone_counts_as_copied() {
        assert_eq!(copy_with(&mut BrokenOut, "hi", clipboard_ok), Ok(()));
    }

    #[test]
    fn copying_fails_only_when_both_ways_fail() {
        let error = copy_with(&mut BrokenOut, "hi", clipboard_err).unwrap_err();
        assert!(
            error.contains("closed") && error.contains("no display"),
            "{error}"
        );
    }
}
