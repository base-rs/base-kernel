// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_room_for_the_reply() {
        let mut request = [ECHO_REQUEST, 0, 0, 0, 0, 1, 0, 1, b'x'];
        let sum = checksum::checksum(&request);
        request[2..4].copy_from_slice(&sum.to_be_bytes());
        let mut reply = [0u8; 9];
        assert_eq!(echo_reply(&request, &mut reply), Some(9));
        assert_eq!(echo_reply(&request, &mut reply[..8]), None);
        let mut reply_to_reply = [0u8; 9];
        assert_eq!(
            echo_reply(&reply, &mut reply_to_reply),
            None,
            "only requests are answered"
        );
    }
}
