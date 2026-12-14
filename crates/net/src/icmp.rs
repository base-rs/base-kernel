//! ICMP for IPv4 (RFC 792): answering echo requests.

use crate::checksum;

pub const ECHO_REPLY: u8 = 0;
pub const ECHO_REQUEST: u8 = 8;
pub const HEADER_LENGTH: usize = 8;

/// Write the echo reply to the echo request `message` into `reply`, which must be at least as long, and return the reply's length. Returns `None` if `message` is not a valid echo request.
pub fn echo_reply(message: &[u8], reply: &mut [u8]) -> Option<usize> {
    if message.len() < HEADER_LENGTH
        || message[0] != ECHO_REQUEST
        || message[1] != 0
        || checksum::checksum(message) != 0
    {
        return None;
    }
    let reply = reply.get_mut(..message.len())?;
    reply.copy_from_slice(message);
    reply[0] = ECHO_REPLY;
    reply[2..4].copy_from_slice(&[0, 0]);
    let sum = checksum::checksum(reply);
    reply[2..4].copy_from_slice(&sum.to_be_bytes());
    Some(message.len())
}
