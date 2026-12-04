//! Writing the runtime values back into `settings.toml`.
//!
//! The file is edited, not regenerated: comments, ordering, formatting and
//! every key outside [`SavedValues`] stay as they were. The write goes to a
//! temporary file in the same directory and is renamed over the target, so a
//! crash never leaves a half-written settings file.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use crate::codec::{Newline, ReceiveNewline, SessionEncoding, TransmitNewline};
use crate::serial::{DataBits, Flow, Parity, StopBits};

/// The settings that `W` writes: those that can change while running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedValues {
    /// A theme name (`terminal.palette`).
    pub palette: String,
    pub baud_rate: u32,
    pub data_bits: DataBits,
    pub parity: Parity,
    pub stop_bits: StopBits,
    pub flow: Flow,
    pub dtr: bool,
    pub rts: bool,
    pub encoding: SessionEncoding,
    pub newline: Newline,
    pub local_echo: bool,
}

/// Writes `values` into the settings file at `path`, creating the file (with
/// `schema = 1`) and its directory when missing. A file that is not valid
/// TOML, or has another schema, is left untouched and reported.
pub fn save_settings_values(path: &Path, values: &SavedValues) -> Result<(), String> {
    let target = resolve_link(path);
    let text = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("Cannot read {} (OS: {error})", target.display())),
    };
    let updated = apply_values(&text, values)?;
    write_atomic(&target, &updated)
        .map_err(|error| format!("Cannot write {} (OS: {error})", target.display()))
}

/// A settings file that is a symbolic link is edited where it points, so the
/// rename does not replace the link itself.
fn resolve_link(path: &Path) -> PathBuf {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// `text` with `values` set; the text of a new file is empty.
fn apply_values(text: &str, values: &SavedValues) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|error| format!("The settings file is not valid TOML: {error}"))?;
    match doc.get("schema") {
        None => {
            if doc.as_table().is_empty() {
                doc["schema"] = toml_edit::value(1);
            }
        }
        Some(item) if item.as_integer() == Some(1) => {}
        Some(_) => return Err("The settings file has a schema other than 1".into()),
    }
    let serial = [
        ("baud_rate", Value::from(i64::from(values.baud_rate))),
        ("data_bits", Value::from(data_bits_token(values.data_bits))),
        ("parity", Value::from(parity_token(values.parity))),
        ("stop_bits", Value::from(stop_bits_token(values.stop_bits))),
        ("flow", Value::from(flow_token(values.flow))),
        ("dtr", Value::from(switch_token(values.dtr))),
        ("rts", Value::from(switch_token(values.rts))),
    ];
    set_all(&mut doc, "serial", serial)?;
    set_all(
        &mut doc,
        "encoding",
        [("session", Value::from(encoding_token(values.encoding)))],
    )?;
    set_all(
        &mut doc,
        "newline",
        [
            (
                "receive",
                Value::from(receive_token(values.newline.receive)),
            ),
            (
                "transmit",
                Value::from(transmit_token(values.newline.transmit)),
            ),
        ],
    )?;
    set_all(
        &mut doc,
        "terminal",
        [
            ("palette", Value::from(values.palette.as_str())),
            ("local_echo", Value::from(values.local_echo)),
        ],
    )?;
    Ok(doc.to_string())
}

/// Sets `entries` in the table `name`, adding the table when missing.
fn set_all<const N: usize>(
    doc: &mut DocumentMut,
    name: &str,
    entries: [(&str, Value); N],
) -> Result<(), String> {
    if doc.get(name).is_none() {
        let mut table = Table::new();
        table.decor_mut().set_prefix("\n");
        doc.insert(name, Item::Table(table));
    }
    let table = doc
        .get_mut(name)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("`{name}` in the settings file is not a table"))?;
    for (key, value) in entries {
        set_value(table, key, value);
    }
    Ok(())
}

/// Replaces the value of `key` in place, keeping the key's own spacing and
/// comments above it and the value's trailing comment.
fn set_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    match table.get_mut(key) {
        Some(item) => {
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(value);
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

fn data_bits_token(bits: DataBits) -> &'static str {
    match bits {
        DataBits::Five => "five",
        DataBits::Six => "six",
        DataBits::Seven => "seven",
        DataBits::Eight => "eight",
    }
}

fn parity_token(parity: Parity) -> &'static str {
    match parity {
        Parity::None => "none",
        Parity::Odd => "odd",
        Parity::Even => "even",
    }
}

fn stop_bits_token(bits: StopBits) -> &'static str {
    match bits {
        StopBits::One => "one",
        StopBits::Two => "two",
    }
}

fn flow_token(flow: Flow) -> &'static str {
    match flow {
        Flow::None => "none",
        Flow::XonXoff => "xonxoff",
        Flow::RtsCts => "rtscts",
    }
}

/// The spelling `settings.toml` documents (the dialog's short name is
/// `SessionEncoding::token`).
fn encoding_token(encoding: SessionEncoding) -> &'static str {
    match encoding {
        SessionEncoding::ShiftJis => "shift_jis",
        SessionEncoding::Utf8 => "utf-8",
    }
}

fn switch_token(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

fn receive_token(newline: ReceiveNewline) -> &'static str {
    match newline {
        ReceiveNewline::Cr => "cr",
        ReceiveNewline::CrLf => "crlf",
        ReceiveNewline::Lf => "lf",
        ReceiveNewline::Auto => "auto",
    }
}

fn transmit_token(newline: TransmitNewline) -> &'static str {
    match newline {
        TransmitNewline::Cr => "cr",
        TransmitNewline::CrLf => "crlf",
        TransmitNewline::Lf => "lf",
    }
}

/// Writes `text` to a temporary file next to `target`, then renames it over
/// `target`. The file mode of an existing target is kept.
fn write_atomic(target: &Path, text: &str) -> io::Result<()> {
    let dir = target
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.toml".into());
    let temp = dir.join(format!(".{name}.tmp{}", std::process::id()));
    let result = write_temp(&temp, text, target).and_then(|()| fs::rename(&temp, target));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_temp(temp: &Path, text: &str, target: &Path) -> io::Result<()> {
    let mut file = fs::File::create(temp)?;
    if let Ok(meta) = fs::metadata(target) {
        fs::set_permissions(temp, meta.permissions())?;
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{load_settings_file, load_settings_str};

    fn values() -> SavedValues {
        SavedValues {
            palette: "solarized-dark".into(),
            baud_rate: 9600,
            data_bits: DataBits::Seven,
            parity: Parity::Even,
            stop_bits: StopBits::Two,
            flow: Flow::RtsCts,
            dtr: true,
            rts: true,
            encoding: SessionEncoding::ShiftJis,
            newline: Newline {
                receive: ReceiveNewline::CrLf,
                transmit: TransmitNewline::Lf,
            },
            local_echo: true,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rs-term-save-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn assert_loads_values(text: &str) {
        let settings = load_settings_str(text).unwrap();
        let v = values();
        assert_eq!(settings.terminal.palette, v.palette);
        assert_eq!(settings.serial.baud_rate, v.baud_rate);
        assert_eq!(settings.serial.data_bits, v.data_bits);
        assert_eq!(settings.serial.parity, v.parity);
        assert_eq!(settings.serial.stop_bits, v.stop_bits);
        assert_eq!(settings.serial.flow, v.flow);
        assert!(settings.serial.dtr && settings.serial.rts);
        assert_eq!(settings.encoding, v.encoding);
        assert_eq!(settings.newline, v.newline);
        assert!(settings.terminal.local_echo);
    }

    #[test]
    fn the_encoding_is_written_with_the_documented_spellings() {
        let dir = temp_dir("encoding");
        let path = dir.join("settings.toml");
        for (encoding, spelling) in [
            (SessionEncoding::ShiftJis, "shift_jis"),
            (SessionEncoding::Utf8, "utf-8"),
        ] {
            let saved = SavedValues {
                encoding,
                ..values()
            };
            save_settings_values(&path, &saved).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                text.contains(&format!("session = \"{spelling}\"")),
                "{text}"
            );
            assert_eq!(load_settings_file(&path).unwrap().encoding, encoding);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_and_directory_are_created_with_the_schema() {
        let dir = temp_dir("new");
        let path = dir.join("nested/rs-term/settings.toml");
        save_settings_values(&path, &values()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("schema = 1\n"), "{text}");
        assert_loads_values(&text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_keeps_comments_order_and_other_keys() {
        let dir = temp_dir("keep");
        let path = dir.join("settings.toml");
        let original = "\
# my settings
schema = 1

[serial]
baud_rate = 115200 # the usual
read_timeout_ms = 20
reconnect = true

[log]
directory = \"/var/log/rs\"

[terminal]
# the look
columns = 100
palette = \"dark\"
";
        fs::write(&path, original).unwrap();
        save_settings_values(&path, &values()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("# my settings\nschema = 1\n\n[serial]\n"),
            "{text}"
        );
        assert!(text.contains("baud_rate = 9600 # the usual\n"), "{text}");
        assert!(
            text.contains("read_timeout_ms = 20\nreconnect = true\n"),
            "{text}"
        );
        assert!(
            text.contains("[log]\ndirectory = \"/var/log/rs\"\n"),
            "{text}"
        );
        assert!(
            text.contains("# the look\ncolumns = 100\npalette = \"solarized-dark\"\n"),
            "{text}"
        );
        assert_loads_values(&text);
        let settings = load_settings_file(&path).unwrap();
        assert_eq!(settings.terminal.columns, 100);
        assert_eq!(settings.log.directory, "/var/log/rs");
        assert_eq!(settings.serial.read_timeout_ms, 20);
        // Saving twice changes nothing.
        save_settings_values(&path, &values()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_a_trailing_newline_still_parses_after_saving() {
        let text = apply_values("[serial]\nbaud_rate = 1200", &values()).unwrap();
        assert_loads_values(&text);
        let text = apply_values("# only a comment", &values()).unwrap();
        assert!(text.contains("# only a comment"), "{text}");
        assert_loads_values(&text);
    }

    #[test]
    fn inline_and_dotted_tables_are_edited_in_place() {
        let text =
            apply_values("serial = { baud_rate = 1, flow = \"none\" }\n", &values()).unwrap();
        assert_loads_values(&text);
        assert!(text.contains("baud_rate = 9600"), "{text}");
        let text = apply_values("serial.baud_rate = 1\n", &values()).unwrap();
        assert_loads_values(&text);
    }

    #[test]
    fn a_broken_or_foreign_file_is_reported_and_untouched() {
        let dir = temp_dir("broken");
        let path = dir.join("settings.toml");
        for original in ["[serial\nbaud_rate = ", "schema = 2\n", "serial = 5\n"] {
            fs::write(&path, original).unwrap();
            assert!(
                save_settings_values(&path, &values()).is_err(),
                "{original}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_write_replaces_the_file_and_leaves_no_temporary_one() {
        let dir = temp_dir("atomic");
        let path = dir.join("settings.toml");
        fs::write(&path, "schema = 1\n").unwrap();
        save_settings_values(&path, &values()).unwrap();
        assert_loads_values(&fs::read_to_string(&path).unwrap());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["settings.toml"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let dir = temp_dir("failed");
        // A directory cannot be replaced by a file.
        let path = dir.join("settings.toml");
        fs::create_dir(&path).unwrap();
        assert!(write_atomic(&path, "schema = 1\n").is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_keeps_pointing_at_the_edited_file() {
        let dir = temp_dir("link");
        let real = dir.join("real.toml");
        let link = dir.join("settings.toml");
        fs::write(&real, "schema = 1\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save_settings_values(&link, &values()).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_loads_values(&fs::read_to_string(&real).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
