//! One OS thread per open port.
//!
//! The thread owns `Box<dyn PortIo>`. There is no Tokio and no `try_clone`.
//! A read of `TimedOut` or `Interrupted` leaves the link open. Any other read
//! error is `PortLost`. A full data channel blocks this thread (and therefore
//! the next read) instead of dropping bytes. Shutdown is still taken from the
//! command channel while that send is waiting.

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::error::PortError;

mod errors;
mod params;
#[cfg(test)]
mod tests;
mod worker;

use errors::{map_open_error, map_serial_error, named};
pub use params::{
    list_ports, parse_switch, DataBits, Flow, Parity, PortInfo, PortKind, SerialParams, StopBits,
    UsbIdentity,
};
pub(crate) use worker::{spawn, Channels, Command, WorkerHandle};

pub const READ_TIMEOUT: Duration = Duration::from_millis(20);
/// Upper bound of bytes waiting for the port. One `Input` larger than this
/// is refused as a whole.
pub const MAX_PENDING: usize = 16 * 1024 * 1024;

pub(crate) trait PortIo: Send {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn write(&mut self, buf: &[u8]) -> io::Result<usize>;
    #[allow(dead_code)]
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < buf.len() {
            match self.write(&buf[written..])? {
                0 => return Err(io::Error::new(io::ErrorKind::WriteZero, "write returned 0")),
                count => written += count,
            }
        }
        Ok(())
    }
    fn apply(&mut self, params: &SerialParams) -> Result<(), PortError>;
    fn set_break(&mut self, on: bool) -> Result<(), PortError>;
    /// Drive the DTR line. Ports without modem lines may ignore it.
    fn set_dtr(&mut self, _on: bool) -> Result<(), PortError> {
        Ok(())
    }
    /// Drive the RTS line.
    fn set_rts(&mut self, _on: bool) -> Result<(), PortError> {
        Ok(())
    }
}

/// Put DTR and RTS at the configured levels. Windows opens with both low and
/// Linux raises both, so this makes every OS start the same way. RTS is left
/// alone with hardware flow control. A port without modem lines (a pty, a
/// virtual port) refuses the request; that is not an error for the link.
pub(crate) fn apply_lines(port: &mut dyn PortIo, params: &SerialParams) {
    let _ = port.set_dtr(params.dtr);
    if params.flow != Flow::RtsCts {
        let _ = port.set_rts(params.rts);
    }
}

pub(crate) fn open_port(params: &SerialParams) -> Result<Box<dyn PortIo>, PortError> {
    if !(1..=4_000_000).contains(&params.baud_rate) {
        return Err(PortError::Io {
            message: "Baud rate is out of range (1 to 4000000)".into(),
        });
    }
    let builder = serialport::new(&params.path, params.baud_rate)
        .data_bits(map_data_bits(params.data_bits))
        .parity(map_parity(params.parity))
        .stop_bits(map_stop(params.stop_bits))
        .flow_control(map_flow(params.flow))
        .timeout(params.read_timeout);
    let port = builder
        .open()
        .map_err(|error| map_open_error(&params.path, error))?;
    let mut io = SerialIo { port };
    apply_lines(&mut io, params);
    Ok(Box::new(io))
}

struct SerialIo {
    port: Box<dyn serialport::SerialPort>,
}

impl PortIo for SerialIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.port.read(buf)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.port.write(buf)
    }

    fn apply(&mut self, params: &SerialParams) -> Result<(), PortError> {
        self.port
            .set_baud_rate(params.baud_rate)
            .map_err(|error| named("the baud rate", error))?;
        self.port
            .set_data_bits(map_data_bits(params.data_bits))
            .map_err(|error| named("the data bits", error))?;
        self.port
            .set_parity(map_parity(params.parity))
            .map_err(|error| named("the parity", error))?;
        self.port
            .set_stop_bits(map_stop(params.stop_bits))
            .map_err(|error| named("the stop bits", error))?;
        self.port
            .set_flow_control(map_flow(params.flow))
            .map_err(|error| named("the flow control", error))?;
        // A change of the frame must not move the modem lines.
        apply_lines(self, params);
        Ok(())
    }

    fn set_break(&mut self, on: bool) -> Result<(), PortError> {
        if on {
            self.port.set_break().map_err(map_serial_error)
        } else {
            self.port.clear_break().map_err(map_serial_error)
        }
    }

    fn set_dtr(&mut self, on: bool) -> Result<(), PortError> {
        self.port
            .write_data_terminal_ready(on)
            .map_err(|error| named("DTR", error))
    }

    fn set_rts(&mut self, on: bool) -> Result<(), PortError> {
        self.port
            .write_request_to_send(on)
            .map_err(|error| named("RTS", error))
    }
}

fn map_data_bits(value: DataBits) -> serialport::DataBits {
    match value {
        DataBits::Five => serialport::DataBits::Five,
        DataBits::Six => serialport::DataBits::Six,
        DataBits::Seven => serialport::DataBits::Seven,
        DataBits::Eight => serialport::DataBits::Eight,
    }
}

fn map_parity(value: Parity) -> serialport::Parity {
    match value {
        Parity::None => serialport::Parity::None,
        Parity::Odd => serialport::Parity::Odd,
        Parity::Even => serialport::Parity::Even,
    }
}

fn map_stop(value: StopBits) -> serialport::StopBits {
    match value {
        StopBits::One => serialport::StopBits::One,
        StopBits::Two => serialport::StopBits::Two,
    }
}

fn map_flow(value: Flow) -> serialport::FlowControl {
    match value {
        Flow::None => serialport::FlowControl::None,
        Flow::XonXoff => serialport::FlowControl::Software,
        Flow::RtsCts => serialport::FlowControl::Hardware,
    }
}
