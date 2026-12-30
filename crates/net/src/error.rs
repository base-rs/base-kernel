// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

/// Why a socket operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Another socket is bound to the address and port.
    AddressInUse,
    /// The address is not one of this host's.
    AddressNotAvailable,
    /// No route reaches the destination: no interface, no gateway for it, or `dont_route` for a destination off the link.
    Unreachable,
    /// The payload does not fit in one unfragmented datagram on the path.
    MessageTooLong,
    /// The socket was closed, or never existed.
    InvalidSocket,
    /// Every ephemeral port is in use.
    PortsExhausted,
    /// The destination's port is zero, which no socket can be bound to.
    InvalidDestination,
    /// The device's transmit queue is full; nothing was sent, and a retry once it drains may succeed.
    QueueFull,
    /// The operation cannot complete yet: no data to read, no room to write, no connection to accept, or a connection still being made.
    WouldBlock,
    /// The peer answered the connection request with a reset: nothing listens on the port.
    ConnectionRefused,
    /// The peer reset the connection.
    ConnectionReset,
    /// The peer stopped answering: a connection request or retransmissions went unacknowledged.
    TimedOut,
    /// The socket has no connection, or is listening.
    NotConnected,
    /// The socket is connected, connecting, or listening already.
    AlreadyConnected,
    /// The socket's sending side was shut down.
    BrokenPipe,
    /// The socket's receiving side was shut down, and nothing queued before is left to receive.
    ReadShutDown,
    /// A send gave no destination, and the socket is not connected.
    DestinationRequired,
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::AddressInUse => "the address is in use",
            Self::AddressNotAvailable => "the address is not available on this host",
            Self::Unreachable => "no route to the destination",
            Self::MessageTooLong => "the message is too long for one datagram",
            Self::InvalidSocket => "the socket is closed",
            Self::PortsExhausted => "every ephemeral port is in use",
            Self::InvalidDestination => "the destination port is zero",
            Self::QueueFull => "the transmit queue is full",
            Self::WouldBlock => "the operation would block",
            Self::ConnectionRefused => "the connection was refused",
            Self::ConnectionReset => "the connection was reset by the peer",
            Self::TimedOut => "the connection timed out",
            Self::NotConnected => "the socket is not connected",
            Self::AlreadyConnected => "the socket is already connected",
            Self::BrokenPipe => "the socket's sending side is shut down",
            Self::ReadShutDown => "the socket's receiving side is shut down",
            Self::DestinationRequired => {
                "a destination address is required for a socket that is not connected"
            }
        })
    }
}

impl core::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::ToString;

    #[test]
    fn describes_every_error() {
        let errors = [
            Error::AddressInUse,
            Error::AddressNotAvailable,
            Error::Unreachable,
            Error::MessageTooLong,
            Error::InvalidSocket,
            Error::PortsExhausted,
            Error::InvalidDestination,
            Error::QueueFull,
            Error::WouldBlock,
            Error::ConnectionRefused,
            Error::ConnectionReset,
            Error::TimedOut,
            Error::NotConnected,
            Error::AlreadyConnected,
            Error::BrokenPipe,
            Error::ReadShutDown,
            Error::DestinationRequired,
        ];
        let descriptions: std::vec::Vec<_> = errors.iter().map(ToString::to_string).collect();
        assert!(
            descriptions
                .iter()
                .all(|description| !description.is_empty())
        );
        let mut unique = descriptions.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), errors.len());
    }
}
