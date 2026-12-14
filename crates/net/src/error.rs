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
