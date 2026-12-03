//! The port picker's list: one line per port, the filter, and what Enter opens.

use rs_term_core::{PortInfo, PortKind};

/// `/dev/ttyUSB0  USB 10c4:ea60 CP2102N (Silicon Labs) SN 0001`: the path, the
/// kind, and for a USB port its VID:PID with whatever the device reports.
pub(super) fn port_label(port: &PortInfo) -> String {
    let mut label = port.path.clone();
    let kind = match port.kind {
        PortKind::Usb => "USB",
        PortKind::Pci => "PCI",
        PortKind::Bluetooth => "Bluetooth",
        PortKind::Unknown => "",
    };
    let mut details = vec![kind.to_string()];
    if let Some(usb) = &port.usb {
        details.push(format!("{:04x}:{:04x}", usb.vid, usb.pid));
        fn known(text: &Option<String>) -> Option<&str> {
            text.as_deref().map(str::trim).filter(|t| !t.is_empty())
        }
        if let Some(product) = known(&usb.product) {
            details.push(product.to_string());
        }
        if let Some(maker) = known(&usb.manufacturer) {
            details.push(format!("({maker})"));
        }
        if let Some(serial) = known(&usb.serial_number) {
            details.push(format!("SN {serial}"));
        }
    }
    details.retain(|part| !part.is_empty());
    if !details.is_empty() {
        label.push_str("  ");
        label.push_str(&details.join(" "));
    }
    label
}

/// Every word of `query` (case-insensitive) occurs in the port's label, so
/// the path, the kind, the VID:PID, the product, the manufacturer and the
/// serial number all filter.
pub(super) fn port_matches(port: &PortInfo, query: &str) -> bool {
    let label = port_label(port).to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| label.contains(word))
}

/// Typed text that names a port rather than filtering the list: a listed path
/// (case-insensitive on Windows), anything with a path separator, `COM<digits>`
/// (any case), or a `tty*` / `cu.*` device name.
fn looks_like_port_name(input: &str, shown: &[&PortInfo]) -> bool {
    let listed = |port: &&PortInfo| {
        if cfg!(windows) {
            port.path.eq_ignore_ascii_case(input)
        } else {
            port.path == input
        }
    };
    let com = input
        .get(..3)
        .filter(|prefix| prefix.eq_ignore_ascii_case("com"))
        .map(|_| &input[3..])
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    shown.iter().any(listed)
        || input.contains(['/', '\\'])
        || com
        || input.starts_with("tty")
        || input.starts_with("cu.")
}

/// The path Enter opens. Typed text that looks like a port name is opened as
/// typed, listed or not. Empty text or a filter opens the highlighted port, or
/// the text itself when no port matches.
pub(super) fn chosen_path(input: &str, shown: &[&PortInfo], index: usize) -> Option<String> {
    if looks_like_port_name(input, shown) {
        return Some(input.to_string());
    }
    let highlighted = shown
        .get(index.min(shown.len().saturating_sub(1)))
        .map(|port| port.path.clone());
    if input.is_empty() {
        return highlighted;
    }
    highlighted.or_else(|| Some(input.to_string()))
}

#[cfg(test)]
mod tests {
    use rs_term_core::UsbIdentity;

    use super::*;

    fn usb_port() -> PortInfo {
        PortInfo {
            path: "/dev/ttyUSB0".into(),
            kind: PortKind::Usb,
            usb: Some(UsbIdentity {
                vid: 0x10c4,
                pid: 0xea60,
                serial_number: Some("0001".into()),
                manufacturer: Some("Silicon Labs".into()),
                product: Some("CP2102N".into()),
            }),
        }
    }

    fn plain(path: &str, kind: PortKind) -> PortInfo {
        PortInfo {
            path: path.into(),
            kind,
            usb: None,
        }
    }

    #[test]
    fn a_usb_port_shows_its_ids_and_names() {
        assert_eq!(
            port_label(&usb_port()),
            "/dev/ttyUSB0  USB 10c4:ea60 CP2102N (Silicon Labs) SN 0001"
        );
    }

    #[test]
    fn unknown_usb_details_are_left_out() {
        let mut port = usb_port();
        let usb = port.usb.as_mut().unwrap();
        usb.vid = 0x1;
        usb.pid = 0x2;
        usb.product = None;
        usb.manufacturer = Some("  ".into());
        usb.serial_number = None;
        assert_eq!(port_label(&port), "/dev/ttyUSB0  USB 0001:0002");
        port.usb = None;
        assert_eq!(port_label(&port), "/dev/ttyUSB0  USB");
    }

    #[test]
    fn other_kinds_show_their_name_and_unknown_shows_the_path_alone() {
        assert_eq!(port_label(&plain("COM1", PortKind::Pci)), "COM1  PCI");
        assert_eq!(
            port_label(&plain("COM5", PortKind::Bluetooth)),
            "COM5  Bluetooth"
        );
        assert_eq!(
            port_label(&plain("/dev/ttyS0", PortKind::Unknown)),
            "/dev/ttyS0"
        );
    }

    #[test]
    fn the_filter_matches_path_ids_and_names_in_any_case() {
        let port = usb_port();
        for query in [
            "",
            "ttyusb",
            "10C4:EA60",
            "ea60",
            "cp2102",
            "silicon",
            "SN 0001",
            "usb 0001",
            "cp2102n silicon",
        ] {
            assert!(port_matches(&port, query), "{query}");
        }
        for query in ["ttyS", "pci", "ffff", "cp2103", "0002"] {
            assert!(!port_matches(&port, query), "{query}");
        }
        assert!(!port_matches(
            &plain("/dev/ttyS0", PortKind::Unknown),
            "usb"
        ));
    }

    #[test]
    fn enter_opens_the_highlighted_port_for_a_detail_filter() {
        let (a, b) = (usb_port(), plain("/dev/ttyS0", PortKind::Unknown));
        let shown = [&a, &b];
        assert_eq!(chosen_path("", &shown, 1).as_deref(), Some("/dev/ttyS0"));
        assert_eq!(
            chosen_path("cp2102", &shown[..1], 0).as_deref(),
            Some("/dev/ttyUSB0")
        );
        // An index past a shrunken list stands for the last port.
        assert_eq!(chosen_path("", &shown, 9).as_deref(), Some("/dev/ttyS0"));
        assert_eq!(chosen_path("", &[], 0), None);
    }

    #[test]
    fn a_typed_path_opens_even_when_it_is_not_listed() {
        let a = usb_port();
        let shown = [&a];
        assert_eq!(
            chosen_path("/dev/pts/3", &shown, 0).as_deref(),
            Some("/dev/pts/3")
        );
        assert_eq!(
            chosen_path("/dev/ttyUSB", &shown, 0).as_deref(),
            Some("/dev/ttyUSB")
        );
        assert_eq!(
            chosen_path(r"\\.\COM12", &[], 0).as_deref(),
            Some(r"\\.\COM12")
        );
        assert_eq!(chosen_path("COM9", &[], 0).as_deref(), Some("COM9"));
    }

    #[test]
    fn a_typed_port_name_wins_over_a_longer_listed_match() {
        let (a, b) = (plain("COM91", PortKind::Pci), usb_port());
        assert_eq!(chosen_path("COM9", &[&a], 0).as_deref(), Some("COM9"));
        assert_eq!(chosen_path("com9", &[&a], 0).as_deref(), Some("com9"));
        assert_eq!(
            chosen_path("/dev/ttyACM0", &[&b], 0).as_deref(),
            Some("/dev/ttyACM0")
        );
        assert_eq!(chosen_path("ttyACM0", &[&b], 0).as_deref(), Some("ttyACM0"));
        assert_eq!(
            chosen_path("cu.usbmodem1", &[], 0).as_deref(),
            Some("cu.usbmodem1")
        );
        // Plain filter words open the highlighted entry.
        assert_eq!(
            chosen_path("cp2102", &[&b], 0).as_deref(),
            Some("/dev/ttyUSB0")
        );
        assert_eq!(chosen_path("pci", &[&a], 0).as_deref(), Some("COM91"));
        // `COM` without only digits after it is a filter.
        assert_eq!(chosen_path("COMx", &[&a], 0).as_deref(), Some("COM91"));
    }
}
