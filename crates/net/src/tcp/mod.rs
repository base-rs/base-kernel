// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! TCP (RFC 9293): segments, and the connections and sockets that exchange them.

pub mod connection;
mod cubic;
pub mod header;
mod hystart;
pub mod receive_queue;
pub mod send_queue;
mod sequence;
pub(crate) mod sockets;

pub use connection::{Connection, State, Statistics};
pub use header::{Flags, Header, Options, SackBlocks, Timestamp};
pub use sequence::Sequence;
pub use sockets::{Emit, Output, Owner, Settings, Shutdown, SocketId, TcpSockets};
