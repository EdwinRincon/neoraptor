//! Frames that a kernel would not send by itself.

use std::net::Ipv4Addr;

pub const ACK: u8 = 0x10;
pub const SYN: u8 = 0x02;
pub const MORE_FRAGMENTS: u16 = 0x2000;

/// A TCP frame with a valid header, 24 bytes of TCP, and correct checksums. Each end is a
/// MAC, an address, and a port.
#[derive(Clone, Copy)]
pub struct TcpFrame {
    pub from: (&'static str, &'static str, u16),
    pub to: (&'static str, &'static str, u16),
    pub flags: u8,
    /// The IPv4 flags and fragment offset.
    pub fragment: u16,
}

impl TcpFrame {
    pub fn bytes(self) -> Vec<u8> {
        let (from_ip, to_ip) = (ip_bytes(self.from.1), ip_bytes(self.to.1));
        let mut tcp = Vec::new();
        tcp.extend(self.from.2.to_be_bytes());
        tcp.extend(self.to.2.to_be_bytes());
        // Sequence and acknowledgement numbers.
        tcp.extend([0, 0, 0, 1, 0, 0, 0, 1]);
        // Header length, flags, window, checksum, urgent pointer.
        tcp.extend([0x50, self.flags, 0xff, 0xff, 0, 0, 0, 0]);
        tcp.extend(*b"data");
        let mut pseudo = [from_ip, to_ip].concat();
        pseudo.extend([0, 6, 0, 24]);
        pseudo.extend(&tcp);
        tcp[16..18].copy_from_slice(&checksum(&pseudo));

        // Version and header length, total length 44, identification.
        let mut ip = vec![0x45, 0, 0, 44, 0, 1];
        ip.extend(self.fragment.to_be_bytes());
        // Time to live, TCP, checksum.
        ip.extend([64, 6, 0, 0]);
        ip.extend([from_ip, to_ip].concat());
        let sum = checksum(&ip);
        ip[10..12].copy_from_slice(&sum);
        ip.extend(tcp);
        ethernet(self.to.0, self.from.0, 0x0800, &ip)
    }
}

pub fn ethernet(to: &str, from: &str, kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = [mac_bytes(to), mac_bytes(from)].concat();
    frame.extend(kind.to_be_bytes());
    frame.extend(payload);
    frame
}

pub fn mac_bytes(mac: &str) -> Vec<u8> {
    mac.split(':')
        .map(|byte| u8::from_str_radix(byte, 16).expect("a MAC address"))
        .collect()
}

pub fn ip_bytes(ip: &str) -> [u8; 4] {
    ip.parse::<Ipv4Addr>().expect("an IPv4 address").octets()
}

/// The Internet checksum (RFC 1071) of an even number of bytes.
pub fn checksum(bytes: &[u8]) -> [u8; 2] {
    let mut sum: u32 = bytes
        .chunks_exact(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], pair[1]])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let [_, _, high, low] = (!sum).to_be_bytes();
    [high, low]
}
