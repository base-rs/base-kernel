//! Ethernet II frames.

pub const HEADER_LENGTH: usize = 14;
pub const TYPE_IPV4: u16 = 0x0800;
pub const TYPE_ARP: u16 = 0x0806;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacAddress(pub [u8; 6]);

impl MacAddress {
    pub const BROADCAST: Self = Self([0xFF; 6]);
}

impl core::fmt::Display for MacAddress {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d, e, f] = self.0;
        write!(formatter, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
    }
}

/// A frame's header fields; the payload follows `HEADER_LENGTH` bytes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub destination: MacAddress,
    pub source: MacAddress,
    pub kind: u16,
}

impl Header {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let header: &[u8; HEADER_LENGTH] = frame.get(..HEADER_LENGTH)?.try_into().ok()?;
        Some(Self {
            destination: MacAddress(header[0..6].try_into().ok()?),
            source: MacAddress(header[6..12].try_into().ok()?),
            kind: u16::from_be_bytes([header[12], header[13]]),
        })
    }

    /// Write the header at the start of `frame`, which must hold `HEADER_LENGTH` bytes.
    pub fn write(&self, frame: &mut [u8]) {
        frame[0..6].copy_from_slice(&self.destination.0);
        frame[6..12].copy_from_slice(&self.source.0);
        frame[12..14].copy_from_slice(&self.kind.to_be_bytes());
    }
}
