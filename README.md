# rs-term

[![test](https://github.com/sotola122/rs-term/actions/workflows/test.yml/badge.svg)](https://github.com/sotola122/rs-term/actions/workflows/test.yml)
[![build](https://github.com/sotola122/rs-term/actions/workflows/build.yml/badge.svg)](https://github.com/sotola122/rs-term/actions/workflows/build.yml)

A full-screen serial terminal for Linux and Windows, a Tera Term-style replacement that runs inside your terminal. Built with [ratatui](https://ratatui.rs) and crossterm.

One process is one serial session. There are no built-in panes or tabs: run several instances side by side in tmux, herdr, or Windows Terminal panes and tabs.

## Features

- Port picker with the kind, USB IDs, product and serial number of each port. You can also type any path (`/dev/ttyUSB0`, `COM3`), even if it is not listed.
- Shift_JIS (default) and UTF-8 session encodings.
- Own scrollback (10000 lines by default), scrolled with the mouse wheel or PgUp / PgDn. The host terminal's scrollback is not used.
- Mouse selection copies through OSC 52 and, when available, the OS clipboard.
- Bracketed paste.
- Color themes (dark, light, Gruvbox, Tokyo Night, Catppuccin, Dracula, Nord, Solarized and more), picked from a list at run time.
- Text logging with size-based rotation.
- Send a string or a file.
- Send a break.
- Change baud rate and encoding on the fly.
- Reconnects by itself when the link is lost, and can release the port to another program and take it back.
- Local echo and newline conversion that can be changed on the fly; Backspace sends `0x08` or `0x7F`.
- XMODEM / YMODEM / ZMODEM file transfer, macro files, scrollback search and a control endpoint for scripts.
- Saves the settings in effect with one key.
- No dropped bytes under bursts: the port reader hands data over a bounded channel and blocks (backpressure) instead of discarding chunks.
- The terminal is restored on exit and on panic.

## Installation

### Windows installer (MSI)

Each release has a signed per-user MSI, `rs-term-<tag>-x86_64-pc-windows-msvc.msi`. It needs no administrator rights and installs:

- `rs-term.exe`, `LICENSE`, `NOTICE`, `README.md` and `rs-term-codesign.cer` (the public signing certificate) in `%LOCALAPPDATA%\Programs\rs-term`.
- That folder on your **user** `PATH`, so `rs-term` works in new terminals. Uninstalling removes it again.
- A Start menu shortcut named `rs-term`. rs-term is a console app, so Windows 11 opens it in your default terminal application (normally Windows Terminal; change it under Settings > System > For developers > Terminal).

Installing a newer MSI replaces the older one (upgrade). The entry under "Installed apps" shows the publisher `sotola122` and the project URL. The `build` workflow also uploads an **unsigned** MSI as a workflow artifact on every push; it is for testing.

#### Trusting the publisher (optional)

The MSI and `rs-term.exe` are signed with a self-issued certificate, not one from a public authority. Windows therefore shows an unknown publisher (UAC or SmartScreen) until you trust it. The installer works either way. To trust it, download `rs-term-codesign.cer` and `rs-term-codesign.cer.txt` from the release. The text file lists the subject, issuer, validity and the SHA-256 and SHA-1 thumbprints; compare them with `certutil -hashfile rs-term-codesign.cer SHA256` (and `SHA1`). Then run in PowerShell:

```powershell
Import-Certificate -FilePath rs-term-codesign.cer -CertStoreLocation Cert:\CurrentUser\TrustedPublisher
Import-Certificate -FilePath rs-term-codesign.cer -CertStoreLocation Cert:\CurrentUser\Root
```

- `TrustedPublisher` marks software signed by this certificate as coming from a publisher you accept.
- `Root` makes the certificate a trusted root for your account, so the signature validates as a whole. Windows asks you to confirm this one. Only do it if you trust the certificate, because it applies to anything that chains to it.

Both steps are per user and can be undone by deleting the certificate from those stores.

To check a signature:

```powershell
Get-AuthenticodeSignature .\rs-term-<tag>-x86_64-pc-windows-msvc.msi | Format-List Status, StatusMessage, SignerCertificate
```

Without the certificate in the stores above, `Status` is `UnknownError` (the chain does not end at a trusted root); the signer thumbprint must match the SHA-1 value in `rs-term-codesign.cer.txt`.

### Prebuilt binaries

Pushing a tag that matches `v*` runs the `release` workflow. It runs fmt, clippy and the tests, builds release binaries for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`, signs `rs-term.exe`, builds and signs the MSI, and creates a **draft** GitHub release (the workflow does not publish it). The release assets are:

- `rs-term-<tag>-x86_64-pc-windows-msvc.msi` (signed)
- `rs-term-<tag>-x86_64-pc-windows-msvc.exe` (signed)
- `rs-term-codesign.cer` and `rs-term-codesign.cer.txt` (its fingerprints)
- `rs-term-<tag>-x86_64-unknown-linux-gnu`
- `LICENSE` and `NOTICE`

Whether a release has been published is up to the maintainer. The `build` workflow also uploads the same binaries (and the unsigned MSI) as workflow artifacts on every push.

### Build from source

The toolchain (Rust 1.95.0, with rustfmt and clippy) is pinned in `rust-toolchain.toml`; rustup selects it automatically. The workspace `rust-version` is 1.95.

```sh
cargo build --locked --release -p rs-term
```

The binary is `target/release/rs-term` (`rs-term.exe` on Windows).

On Linux, building needs `pkg-config` and `libudev-dev`:

```sh
sudo apt install pkg-config libudev-dev
```

## Usage

```text
rs-term [PORT] [options]
```

If `PORT` is omitted, rs-term starts with a port picker. Each line shows the path and the kind of the port; a USB port also shows `VID:PID`, the product, the manufacturer and the serial number when the device reports them, for example `/dev/ttyUSB0  USB 10c4:ea60 CP2102N (Silicon Labs) SN 0001`. Typed text filters the list by any of these (several words must all match). Enter opens the highlighted port when the typed text is empty or only a filter. Text that looks like a port name is opened as typed, even if it is not in the list: a listed path, text with a path separator (`/dev/ttyUSB7`, `\\.\COM12`), `COM` followed by digits (`COM9`, so it does not open `COM91`), or a name starting with `tty` or `cu.`. Filter text that matches no port is opened as typed too.

```sh
rs-term /dev/ttyUSB0 -b 9600
rs-term COM3 -e utf8 --log session.log
rs-term                      # port picker
```

### Options

Defaults come from the built-in values or from `settings.toml` (see [Configuration](#configuration)); options given on the command line win.

| Option | Values | Default | Description |
| --- | --- | --- | --- |
| `-b`, `--baud <N>` | 1 to 4000000 | 115200 | Baud rate |
| `--data <N>` | `5`, `6`, `7`, `8` | `8` | Data bits |
| `--parity <P>` | `none`, `odd`, `even` (also `n`, `o`, `e`) | `none` | Parity |
| `--stop <N>` | `1`, `2` | `1` | Stop bits |
| `--flow <F>` | `none`, `xonxoff`, `rtscts` | `none` | Flow control |
| `--dtr <on\|off>` | `on`, `off` | `off` | DTR level after the port is opened |
| `--rts <on\|off>` | `on`, `off` | `off` | RTS level after the port is opened. Ignored with `--flow rtscts`, where the driver owns RTS |
| `--reconnect <on\|off>` | `on`, `off` | `on` | Reopen the port by itself after the link is lost |
| `-e`, `--encoding <E>` | `sjis`, `utf8` | `sjis` (Shift_JIS) | Session encoding |
| `--local-echo <on\|off>` | `on`, `off` | `off` | Show typed characters locally |
| `--newline-rx <N>` | `auto`, `cr`, `crlf`, `lf` | `auto` | How line endings from the device are read (see [Newlines](#newlines)) |
| `--newline-tx <N>` | `cr`, `crlf`, `lf` | `cr` | What Enter transmits |
| `--backspace <K>` | `bs`, `del` | `bs` | Byte sent by Backspace: `0x08` or `0x7F` |
| `--scrollback <N>` | 0 to 100000 | 10000 | Lines of scrollback |
| `--title <TEXT>` | template; empty leaves the title alone | `rs-term {port}` | Pane title template (variables `{port}`, `{baud}`, `{frame}`, `{encoding}`, `{state}`, `{device_title}`) |
| `--config <PATH>` | file path | the default settings path | Load this settings file instead of the default one |
| `--log <PATH>` | file path | none | Start a text log to this file at startup |
| `--log-binary <PATH>` | file path | none | Start a binary log to this file at startup; cannot be combined with `--log` |
| `--log-timestamp <on\|off>` | `on`, `off` | `off` | Put the time at the start of every logged line |
| `--log-append <on\|off>` | `on`, `off` | `off` | Add to an existing log file instead of replacing it |
| `--control <NAME>` | name | none | Open a control endpoint with this name |
| `--macro <PATH>` | file path | none | Run this macro file once the connect has started |
| `--prefix <KEY>` | `ctrl-<letter>`, `ctrl-\`, `ctrl-]` | `ctrl-a` | Prefix key (see below) |
| `--ambiguous-width <W>` | `1`, `2`, `auto` | `auto` | Cells taken by ambiguous-width characters (see [Platform notes](#platform-notes)) |
| `--theme <NAME>` | see [Themes](#themes) | `dark` | Color theme |
| `-V`, `--version` | | | Print the version and exit |
| `-h`, `--help` | | | Print help and exit |

Values may be given as `--baud 9600`, `--baud=9600` or `-b9600`. `ctrl+a`, `c-a` and `^a` are also accepted spellings of a prefix. Only Ctrl plus a letter, Ctrl+`\` and Ctrl+`]` can be a prefix; other Ctrl combinations cannot be told apart by terminals (for example Ctrl+[ is Esc).

Only one port can be given. Bad arguments are reported on stderr and rs-term exits with code 2.

## Key bindings

The default prefix is Ctrl+A (change it with `--prefix`). Press the prefix, then one of:

| Key | Action |
| --- | --- |
| `c` | Connect |
| `d` | Disconnect |
| `r` | Reconnect |
| `h` | Release: hand the port to another program; reopen it when it is free |
| `b` | Break: send a break (250 ms) |
| `l` | Log: start a text log (prompts for a path) |
| `B` | Binary log: start a binary log (prompts for a path) |
| `L` | Stop log |
| `s` | Send: send a string |
| `f` | File: send a file |
| `x` | Transfer: send or receive a file with XMODEM, YMODEM or ZMODEM |
| `m` | Macro: run a macro file |
| `u` | Baud: change the baud rate |
| `e` | Encoding: change the encoding (`sjis` or `utf8`) |
| `E` | Local echo: turn it on or off |
| `n` | RX newline: cycle `auto`, `cr`, `crlf`, `lf` |
| `N` | TX newline: cycle `cr`, `crlf`, `lf` |
| `p` | Paste: paste the OS clipboard (Shift+Insert does the same without the prefix) |
| `t` | Theme: open the theme list (Up/Down preview a theme, Enter keeps it, Esc cancels) |
| `W` | Save: write the settings in effect to `settings.toml` |
| `/` | Search: search the scrollback |
| `?` | Help: show the help overlay |
| `q` | Quit |
| `Esc` | Cancel: leave the prefix state |
| the prefix again | Send the prefix's control byte (`0x01` for Ctrl+A) to the port |

Notes:

- Ctrl+C does not quit. It is sent to the port as `0x03`. Quit with the prefix, then `q`.
- Scrolling: mouse wheel (3 lines per step, over the status row too), or PgUp / PgDn (a page). This moves rs-term's own scrollback. Shift+PgUp / Shift+PgDn always scroll it. Plain PgUp / PgDn scroll it too, except while the device is on the alternate screen (a full-screen program such as vim or less): then they go to the device. Ctrl+PgUp and Alt+PgUp always go to the device. While a program on the device has the mouse (see `terminal.mouse_reporting`), the wheel goes to that program; Shift+wheel still scrolls here.
  Pressing Enter while scrolled back jumps to the latest output (and sends the newline as usual); other keys and new output do not move the view.
- Keys sent to the port: Shift+Tab, Insert, F1 to F20, and Shift, Alt and Ctrl together with the arrows, Home, End, Insert, Delete, PgUp, PgDn and the F keys are sent as xterm sequences (for example Ctrl+Right is `ESC [ 1 ; 5 C`). Alt with any other key sends `ESC` before it. The numeric keypad is told apart from the main keys only when the host terminal supports the kitty keyboard protocol; the keypad then sends the application keypad sequences while the device has turned that mode on.
- After the prefix, a Ctrl or Alt key that is not a command is sent to the port and ends the prefix state. Any other key that is not a command is dropped.
- Selection: drag with the mouse (Shift+drag while a program on the device has the mouse). The selection is copied with OSC 52, and also to the OS clipboard when it can be opened. If both fail, the status line shows `Copy failed: ...`.
- Paste: a bracketed paste from the host terminal is sent to the port as text; prefix then `p`, or Shift+Insert, pastes the OS clipboard. Ctrl+V is not a paste key: it is sent to the port as `0x16`. After any paste the status line shows `Pasted N bytes`, the number of bytes queued for the port in the session encoding (including the newline conversion and, when the device enabled bracketed paste, its markers).
- A log cannot be started while one is running; stop it first with `L`.
- Local echo and newlines: prefix then `E` turns local echo on or off. Prefix then `n` steps the receive newline through `auto`, `cr`, `crlf`, `lf`; prefix then `N` steps the transmit newline through `cr`, `crlf`, `lf`. The status line shows the new value. These changes are not saved unless you press prefix then `W`.
- Release: prefix then `h` closes the port so another program can use it, and reopens it once it is free again (after `serial.release_settle_ms`). See [Connection](#connection).
- Transfer: prefix then `x` sends or receives a file with XMODEM, YMODEM or ZMODEM. Received files go to `transfer.directory`.
- Macro: prefix then `m` asks for a macro file and runs it; `--macro PATH` runs one at startup.
- Search: prefix then `/` searches the scrollback.
- Save: prefix then `W` writes the serial parameters, encoding, newlines, local echo and theme in effect to the settings file. See [Configuration](#configuration).

## Status line

The bottom row shows, from left to right:

| Item | Meaning |
| --- | --- |
| link symbol | One character, colored by the link state: `*` connected (green), `~` connecting, or waiting to reopen after a loss or a release (yellow), `!` connection lost (red), `-` disconnected (gray) |
| `PREFIX` | Shown right after the link symbol, only while the prefix key is armed and waiting for the next key |
| port | The port path, or `no port` (no port selected) |
| frame | Baud rate and framing, e.g. `115200 8N1`; `XON/XOFF` or `RTS/CTS` is appended when flow control is on |
| encoding | `Shift_JIS` or `UTF-8` |
| log state | Right-aligned: `LOG off`, `LOG on` (text log running), `LOG failed`, `LOG bin` (binary log running) |
| `RX n` / `TX n` | Right-aligned: bytes received / sent |
| message | Just left of the log state and the counters. Info is plain text and disappears after about 3 seconds; warnings are prefixed `WARN ` (yellow) and errors `ERR ` (red) and stay until replaced. Text that does not fit is cut with `...`, or dropped if there is no room |

The link symbol, port, frame and encoding are never cut. If they and the log state and counters do not fit together, the log state and counters are dropped. While the prefix is armed, the right side lists the commands (`c connect  d disconnect  ... Esc cancel`) instead, or only their keys (`c d r h b l B L s f x m u e E n N p t W / ? q Esc`) when the full list does not fit. If even the keys do not fit beside the left items, the left side shrinks to the link symbol and `PREFIX` and the list gets the rest of the row.

## Connection

### Reconnecting

Auto-reconnect is on by default. When the port is lost (an unplugged USB adapter, a device reset), rs-term closes it and waits. The status line shows `~` and `Waiting for <port>` (the error stays on screen first). It tries to open the port again every `serial.reconnect_interval_ms` (1000 ms by default), as soon as the device exists and no other process holds it. The screen and the scrollback are kept. Turn it off with `serial.reconnect = false` or `--reconnect off`; the link then stays `!` (lost) until you reconnect by hand.

While rs-term waits, prefix then `c` or `r` opens the port at once. Prefix then `d` stops waiting and leaves the port disconnected (`-`). A disconnect you ask for never reconnects by itself.

A port that cannot be opened (at startup, or by prefix then `c` or `r`: busy because a flashing tool holds it, or the USB adapter is not plugged in yet) waits the same way when auto-reconnect is on: the error stays on screen, the status line shows `~` and `Waiting for <port>`, and rs-term opens the port once it is there and free. With auto-reconnect off the link stays `-` and prefix then `c` tries again. Prefix then `d` stops waiting.

### Handing the port to another program

Flashing and debug tools need the port for themselves. In another pane, press the prefix then `h`: rs-term closes the port and shows `~` and `Released`. Run the tool. Once the device is there, no other process has it open, and it has stayed that way for `serial.release_settle_ms` (2000 ms by default), rs-term opens the port again by itself. The settle time covers the pause of a tool that closes and reopens the port, and a device that resets and appears again. Prefix then `c` or `r` reopens at once; prefix then `d` gives up.

| OS | How rs-term tells that another program holds the port |
| --- | --- |
| Linux | It looks through `/proc` for a process with the device open. Processes of other users cannot be looked at and are skipped. |
| Windows | It checks that the COM port is listed. A busy port is found when the open is refused ("in use"), and rs-term goes on waiting. |

If the check cannot be made, rs-term tries to open the port anyway; the open fails if the port is held, and rs-term goes on waiting.

### Sending a file

Prefix then `f` asks for a path and sends the file as it is. A file is a regular file of at most 16 MiB. The status line shows `Sending <file> (<n> bytes)`.

With `send.char_delay_ms` or `send.line_delay_ms` above 0 the file is sent slowly, for devices that cannot take it at full speed: the first delay follows every byte, the second follows every line end instead (the last byte of the transmit newline). With both at 0 the file is written in one piece. Keys you type meanwhile are sent in order with the file. A slow send ends when the port is disconnected, released or lost; the rest of the file is dropped.

A string (prefix then `s`) and a paste are sent the same way: encoded as usual (session encoding, transmit newline, bracketed-paste markers if the device asked for them) and then paced by the same two delays. Local echo shows the text as it does without a delay. A disconnect, a release or a lost port ends them too.

## Configuration

rs-term reads an optional `settings.toml` (schema 1):

| OS | Path |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/rs-term/settings.toml`, or `~/.config/rs-term/settings.toml` if `XDG_CONFIG_HOME` is unset or empty |
| Windows | `%APPDATA%\rs-term\settings.toml` |

Behavior:

- Command-line options override the file; the file overrides the built-in defaults. A missing file is not an error.
- If the file is broken, rs-term starts with the built-in defaults and shows the reason on the status line as an error. It is not rewritten: prefix then `W` refuses to save while the file that failed to load is in use, so your file is never replaced by the defaults. Fix or remove it and start again.
- Every table and key is optional. A key you omit takes its built-in default, so an empty file is valid and a file may contain only the keys you want to change.
- Otherwise the schema is strict. A `schema` other than `1`, an unknown key, a syntax error, or an out-of-range number rejects the whole file.
- An unknown `terminal.palette` rejects the file too; the error lists the valid theme names.
- Legacy keys from older versions are accepted and silently ignored (no message): `serial.reopen_on_start`, `terminal.font_family`, `terminal.font_size_px`, `terminal.font_fallbacks`, and the whole `[ui]` and `[layout]` tables (any contents).
- `--config PATH` loads that file instead of the default one; a missing or broken `--config` file is reported on the status line. Prefix then `W` saves to that file.

Saving with prefix then `W` writes these keys, using the values in effect now (the file, the command-line options and the changes made while running):

| Table | Keys |
| --- | --- |
| `[serial]` | `baud_rate`, `data_bits`, `parity`, `stop_bits`, `flow`, `dtr`, `rts` |
| `[encoding]` | `session` |
| `[newline]` | `receive`, `transmit` |
| `[terminal]` | `palette` (the current theme), `local_echo` |

Every other key, the comments and the order of the file stay as they are. A missing file (and its directory) is created with `schema = 1`. The file is written to a temporary file and renamed over the old one. The status line shows `Saved settings to <path>`, or the reason when the file cannot be written.

A complete `settings.toml` that lists every key (these values are the built-in defaults; you can delete any line):

```toml
schema = 1

[serial]
baud_rate = 115200          # 1..=4000000
data_bits = "eight"         # five, six, seven, eight
parity = "none"             # none, odd, even
stop_bits = "one"           # one, two
flow = "none"               # none, xonxoff, rtscts
dtr = "off"                 # on, off: DTR level after opening
rts = "off"                 # on, off: RTS level after opening (ignored with rtscts)
read_timeout_ms = 20        # 1..=100
reconnect = true            # reopen the port after the link is lost
reconnect_interval_ms = 1000  # 100..=60000
release_settle_ms = 2000    # 0..=60000: closed time after a release

[newline]
receive = "auto"            # cr, crlf, lf, auto (see Newlines)
transmit = "cr"             # cr, crlf, lf

[encoding]
session = "shift_jis"       # shift_jis, utf-8

[terminal]
columns = 80                # 1..=500
rows = 24                   # 1..=500
scrollback = 10000          # 0..=100000
local_echo = false
palette = "dark"            # a theme name, see Themes
ambiguous_width = "auto"    # 1, 2, auto (see Platform notes)
title = "rs-term {port}"    # {port} {baud} {frame} {encoding} {state} {device_title}; empty: leave the title
bell = true                 # pass the device's bell on
mouse_reporting = true      # tell the device about mouse events
device_clipboard = false    # let the device set the clipboard (OSC 52)
backspace = "bs"            # bs (0x08), del (0x7F)

[log]
directory = ""              # empty: platform default (see Logs)
name_template = "{port}_{date}_{time}.log"
rotate_bytes = 10485760     # 64 KiB..=1 GiB
rotate_keep = 5             # 1..=20
text_encoding = "utf-8"     # utf-8 only
timestamp = false           # time at the start of every logged line
append = false              # add to an existing log file

[send]
char_delay_ms = 0           # 0..=10000: pause after every character
line_delay_ms = 0           # 0..=60000: pause after every line

[control]
name = ""                   # empty: no control endpoint

[transfer]
directory = ""              # empty: the current directory
```

Notes on the keys added in later versions (every one is optional):

- `serial.reconnect`: reopen the port by itself after the link is lost (for example a USB adapter that was unplugged). `serial.reconnect_interval_ms` is the pause between attempts (100 to 60000). Prefix then `d` stops waiting. See [Connection](#connection).
- `serial.release_settle_ms`: how long a port released with prefix then `h` stays closed before rs-term reopens it (0 to 60000). `reopen_on_start` is still accepted and ignored.
- `terminal.title`: a template for the title of the pane or window. Variables: `{port}` (`no port` when none is selected), `{baud}`, `{frame}` (for example `115200 8N1`), `{encoding}`, `{state}` (`connected`, `waiting`, `lost` or `disconnected`) and `{device_title}` (the last title the device set with OSC 0 or 2; empty until it sets one). Unknown `{names}` stay as written. An empty string leaves the title alone. The title is written only when its text changes.
- `terminal.bell`: pass the device's bell (BEL) on to the host terminal, so tmux, herdr or Windows Terminal can flag the pane. Off: the bell is ignored.
- `terminal.mouse_reporting`: when a program on the device asks for mouse events (DECSET 9, 1000, 1002, 1003; encodings 1005 and 1006), send it clicks, drags, the wheel and, if it asked for any-event tracking, moves. Hold Shift to select text and scroll the history here instead, even while a program has the mouse. Off: the mouse always selects and scrolls here.
- `terminal.device_clipboard`: let the device set the host clipboard (OSC 52). Off by default: the device's clipboard stores are then ignored without a message.
- `terminal.backspace`: the byte the Backspace key sends, `bs` (`0x08`) or `del` (`0x7F`).
- `log.timestamp`, `log.append`: see [Logs](#logs).
- `send.char_delay_ms` and `send.line_delay_ms`: pause after every character and after every line when a string, a file or a paste is sent (0 to 10000 and 0 to 60000). `0` sends at full speed.
- `control.name`: the name of the control endpoint (`--control`). Empty means none.
- `transfer.directory`: where received files go and where file transfers start. Empty means the current directory.


## Newlines

`receive` under `[newline]` decides how line endings from the device are shown:

- `auto` (the default): recognizes CRLF and LF line endings. CRLF is shown as is, and a bare LF gets a CR added (LF-only devices). A lone CR only returns to the start of the line, so line editors, progress bars and spinners that redraw with CR work. For a device that ends lines with CR only, use `crlf`.
- `cr`: bytes are shown as received; CR is only a carriage return and LF only moves down one line.
- `crlf`: every CR is followed by an LF.
- `lf`: every LF is preceded by a CR.

`transmit` sets what Enter sends: `cr`, `crlf` or `lf`.

## Themes

A theme sets the default text and background colors, the 16 ANSI colors, the cursor, the selection, the status line and the boxes (help, dialogs). Colors that the device sends as 256-color or truecolor attributes are drawn as sent; only the default colors and the 16 named colors follow the theme.

Choose one with `--theme <NAME>` or `palette` under `[terminal]` in `settings.toml` (the option wins). Names are not case sensitive:

`dark, light, gruvbox-dark, gruvbox-light, tokyo-night, tokyo-night-storm, tokyo-night-light, catppuccin-mocha, catppuccin-latte, dracula, nord, solarized-dark, solarized-light, one-dark, one-light, kanagawa, kanagawa-lotus, rose-pine, rose-pine-dawn, vesper`

`classic-dark` is accepted as another spelling of `dark`. The Gruvbox, Catppuccin, Solarized and Tokyo Night themes also answer to `gruvbox`, `catppuccin`, `solarized`, `tokyo-night-day` and so on. Press the prefix, then `t` to open a list of the themes with the current one selected. Up and Down move the selection and show that theme at once; Enter keeps it (the status line shows `Theme: <name>` for a few seconds) and Esc goes back to the theme you had. The choice is not saved unless you press prefix then `W`; the next start uses the option or the file again. A program on the device that asks for the default colors (OSC 10 and 11) gets the colors of the theme in use, also after you change it. If the program sets those colors or the cursor color itself, rs-term draws them in place of the theme's.

Text attributes are drawn as the device sends them: bold, dim, italic, underline and strike-through. The cursor follows the shape the program asks for. An underline or a bar is your terminal's own cursor, so it is as thin as the terminal makes it and blinks when the program asks for a blinking cursor; rs-term puts the terminal's cursor back to its default shape and shows it again on exit. A steady block is drawn in the cell, in the theme's cursor color (or the one the program set). A blinking block is your terminal's blinking block cursor, unless the program set a cursor color, and then it is drawn in the cell without blinking. While the help or a dialog is open, the cursor is drawn in its cell (an underline for the underline and bar shapes) and does not blink. The cursor is hidden while you are scrolled back.

## Logs

Prefix then `l` asks for a path, pre-filled with the default directory and file name. `--log PATH` starts a text log at startup. Text logs are UTF-8.

Prefix then `B` starts a binary log: the bytes as they arrive, with no conversion. It asks for a path the same way, with the same default directory and name, but with the extension `.bin`. `--log-binary PATH` starts one at startup; it cannot be combined with `--log`. The status line shows `LOG on` for a text log and `LOG bin` for a binary log.

Only one log runs at a time. Prefix then `L` stops either kind.

| Setting | Option | Effect |
| --- | --- | --- |
| `log.timestamp` | `--log-timestamp on` | Puts the local time (`YYYY-MM-DD HH:MM:SS`) at the start of every logged text line. Binary logs have no timestamps. |
| `log.append` | `--log-append on` | Adds to an existing file instead of replacing it. Applies to both kinds. |

Default log directory (used when `log.directory` is empty):

| OS | Directory |
| --- | --- |
| Linux | `$XDG_STATE_HOME/rs-term/logs`, or `~/.local/state/rs-term/logs` |
| Windows | `%LOCALAPPDATA%\rs-term\logs` |

If the needed environment variables are not set, the fallback is `rs-term/logs` under the system temporary directory.

The default file name template is `{port}_{date}_{time}.log`:

- `{port}`: the last path component of the port (`ttyUSB0`, `COM3`), or `rs-term` when no port is selected.
- `{date}`: local date as `YYYYMMDD`.
- `{time}`: local time as `HHMMSS`.

Example: `ttyUSB0_20260101_093000.log`. While a log is open, a `<file>.lock` file next to it holds an OS file lock; a leftover lock file after a crash does not block reuse. Logs rotate at `rotate_bytes`, keeping `rotate_keep` files.

## Platform notes

- Use Windows Terminal or another VT-capable console host (modern conhost). The app relies on the alternate screen, mouse capture and bracketed paste.
- tmux: for the device's clipboard (OSC 52) set `set -g set-clipboard on`. For the pane title set `set -g set-titles on` (the window title then follows `terminal.title`; `pane-border-format` can show `#{pane_title}`). The device's bell flags the pane through tmux's usual bell handling. Focus reports to the device need `set -g focus-events on`. `set -g allow-passthrough` is not required: rs-term writes only standard sequences.
- Pane title: rs-term saves the host's title when it starts and restores it on exit, but only when `terminal.title` is not empty. A terminal without a title stack keeps the last title rs-term set.
- On Windows, a port held by another process is reported as in use (`Port is busy (opened by another process)`). Linux reports the same message for a busy or locked port.
- DTR and RTS: rs-term sets both lines to the configured levels (`--dtr`, `--rts`, `dtr` and `rts` under `[serial]`; both off by default) right after opening the port, on every OS, and applies the same levels again on reconnect and after a baud or frame change. With `--flow rtscts` RTS is left to the driver. On Linux the kernel raises DTR and RTS while it opens the tty, so a very short pulse can still occur before rs-term lowers them; a device that resets on DTR may notice it.
- Ambiguous-width characters (for example `①`, `°`, `×`, `α`, `★`) are drawn two cells wide by the Windows console host (conhost) when its output code page is a CJK one (932, 936, 949 or 950), and one cell wide elsewhere. `--ambiguous-width` (or `ambiguous_width` under `[terminal]` in `settings.toml`) tells rs-term which to assume: `1` or `2` forces it, and `auto` (the default) means two cells only on Windows, when the console has a visible window of its own (a real conhost window; Windows Terminal, VS Code and Cursor use a hidden pseudo-console window) and the output code page is one of those. Environment variables such as `WT_SESSION` are not consulted, because a conhost window started from another terminal inherits them. On Linux `auto` means one cell. Box drawing and block elements (U+2500 to U+259F) always stay one cell. Copying and logs keep the real characters.
- CI builds and tests Linux and Windows only.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

The `test` workflow runs these three commands on `windows-latest` and `ubuntu-latest` for every push and pull request. The `build` workflow builds release binaries for both targets and the unsigned MSI on every push, and checks the signing script with a throwaway certificate.

Workspace layout:

- `crates/rs-term-core`: serial I/O, session, terminal screen, codecs, logging and settings. No UI code.
- `crates/rs-term`: the ratatui/crossterm frontend (command line, keys, status line, view).

### Maintainer notes: code signing and the MSI

The `release` workflow fails unless two repository secrets exist. Create a code-signing certificate as a PFX (for example with `New-SelfSignedCertificate -Type CodeSigningCert` and `Export-PfxCertificate`), then:

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes('codesign.pfx')) | gh secret set WINDOWS_SIGN_PFX_BASE64
gh secret set WINDOWS_SIGN_PFX_PASSWORD
```

`.github/scripts/sign.ps1` decodes the PFX to a temporary file, signs with `signtool` (SHA-256, timestamp server `http://timestamp.digicert.com`, override with `SIGN_TIMESTAMP_URL`), exports the public certificate as `rs-term-codesign.cer`, and deletes the temporary PFX. The release tag must be `v` plus the version in `crates/rs-term/Cargo.toml`, or the workflow stops before building. Keep the same certificate across releases so the trust steps above are done once. The MSI source is `installer/rs-term.wxs` (WiX Toolset 5.0.2, installed with `dotnet tool install --global wix --version 5.0.2`); its `UpgradeCode` must never change. `.github/scripts/build-msi.ps1` builds it, taking the version from `crates/rs-term/Cargo.toml`.

## License

Apache-2.0. Copyright 2026 sotola122. See [LICENSE](LICENSE).

Third-party notices are in [NOTICE](NOTICE). Among them, serialport is licensed under MPL-2.0 and is used unmodified.
