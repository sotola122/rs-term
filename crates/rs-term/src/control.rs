//! The control endpoint: other processes drive a running rs-term through a
//! Unix domain socket or a Windows named pipe. `Host` is the server inside
//! the terminal, `client` is `rs-term ctl`.

pub mod client;
mod endpoint;
mod protocol;
mod server;

pub use endpoint::Endpoint;
pub use protocol::{Action, Reply};
pub use server::Host;
