// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! TCP (RFC 9293): segments, and the connections and sockets that exchange them.

pub mod connection;
mod cubic;
mod flow;
pub mod header;
mod hystart;
pub mod send_queue;
mod sequence;
pub(crate) mod sockets;

pub use connection::{Connection, State, Statistics};
pub use flow::FlowKey;
pub use header::{Flags, Header, Options, SackBlocks, Timestamp};
pub use sequence::Sequence;
pub use sockets::{Emit, Output, Owner, Registration, Settings, Shutdown, SocketId, TcpSockets};
