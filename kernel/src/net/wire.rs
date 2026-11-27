//! IPv4 wire formats, shared with the host tests.

use alloc::vec::Vec;
use core::net::Ipv4Addr;

pub type Mac = [u8; 6];
pub const BROADCAST_MAC: Mac = [255; 6];
pub const ETH_ARP: u16 = 0x0806;
pub const ETH_IPV4: u16 = 0x0800;
pub const ICMP: u8 = 1;
pub const UDP: u8 = 17;
pub const MTU: usize = 1500;
pub const MAX_FRAME: usize = MTU + 14;
pub const MAX_DATAGRAM: usize = MTU - 20 - 8;

pub fn word(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn address(bytes: &[u8]) -> Ipv4Addr {
    Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
}

pub fn ethernet(bytes: &[u8]) -> Option<(Mac, Mac, u16, &[u8])> {
    if !(14..=MAX_FRAME).contains(&bytes.len()) {
        return None;
    }
    Some((
        bytes[..6].try_into().ok()?,
        bytes[6..12].try_into().ok()?,
        word(&bytes[12..]),
        &bytes[14..],
    ))
}

pub fn frame(src: Mac, dst: Mac, kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(14 + payload.len());
    result.extend_from_slice(&dst);
    result.extend_from_slice(&src);
    result.extend_from_slice(&kind.to_be_bytes());
    result.extend_from_slice(payload);
    result
}

pub fn unicast(ip: Ipv4Addr) -> bool {
    ip.octets()[0] != 0 && !ip.is_loopback() && ip.octets()[0] < 224
}

#[derive(Clone, Copy)]
pub struct Arp {
    pub op: u16,
    pub mac: Mac,
    pub ip: Ipv4Addr,
    pub target_mac: Mac,
    pub target_ip: Ipv4Addr,
}

impl Arp {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 28 || data[..6] != [0, 1, 8, 0, 6, 4] {
            return None;
        }
        let op = word(&data[6..]);
        if op != 1 && op != 2 {
            return None;
        }
        Some(Self {
            op,
            mac: data[8..14].try_into().ok()?,
            ip: address(&data[14..]),
            target_mac: data[18..24].try_into().ok()?,
            target_ip: address(&data[24..]),
        })
    }

    pub fn encode(self) -> [u8; 28] {
        let mut data = [0; 28];
        data[..6].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
        data[6..8].copy_from_slice(&self.op.to_be_bytes());
        data[8..14].copy_from_slice(&self.mac);
        data[14..18].copy_from_slice(&self.ip.octets());
        data[18..24].copy_from_slice(&self.target_mac);
        data[24..28].copy_from_slice(&self.target_ip.octets());
        data
    }
}

fn sum_words(bytes: &[u8]) -> u32 {
    let (words, remainder) = bytes.as_chunks::<2>();
    let sum = words
        .iter()
        .map(|word| u32::from(u16::from_be_bytes(*word)))
        .sum::<u32>();
    sum + remainder.first().map_or(0, |byte| u32::from(*byte) << 8)
}

fn fold(mut sum: u32) -> u16 {
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn checksum(bytes: &[u8]) -> u16 {
    fold(sum_words(bytes))
}

pub struct IpPacket<'a> {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub protocol: u8,
    pub payload: &'a [u8],
}

impl<'a> IpPacket<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 20 || data[0] >> 4 != 4 {
            return None;
        }
        let header = usize::from(data[0] & 15) * 4;
        let length = usize::from(word(&data[2..]));
        if header < 20
            || length < header
            || length > data.len()
            || length > MTU
            || word(&data[6..]) & 0xbfff != 0
            || data[8] == 0
            || checksum(&data[..header]) != 0
        {
            return None;
        }
        Some(Self {
            src: address(&data[12..]),
            dst: address(&data[16..]),
            protocol: data[9],
            payload: &data[header..length],
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let length = 20 + self.payload.len();
        let mut data = Vec::with_capacity(length);
        data.resize(20, 0);
        data[0] = 0x45;
        data[2..4].copy_from_slice(&(length as u16).to_be_bytes());
        data[6] = 0x40;
        data[8] = 64;
        data[9] = self.protocol;
        data[12..16].copy_from_slice(&self.src.octets());
        data[16..20].copy_from_slice(&self.dst.octets());
        let check = checksum(&data);
        data[10..12].copy_from_slice(&check.to_be_bytes());
        data.extend_from_slice(self.payload);
        data
    }
}

fn udp_checksum(src: Ipv4Addr, dst: Ipv4Addr, udp: &[u8]) -> u16 {
    fold(
        sum_words(&src.octets())
            + sum_words(&dst.octets())
            + u32::from(UDP)
            + udp.len() as u32
            + sum_words(udp),
    )
}

pub struct Datagram<'a> {
    pub src: u16,
    pub dst: u16,
    pub payload: &'a [u8],
}

impl<'a> Datagram<'a> {
    pub fn parse(ip: &IpPacket<'a>) -> Option<Self> {
        let bytes = ip.payload;
        if bytes.len() < 8 || usize::from(word(&bytes[4..])) != bytes.len() {
            return None;
        }
        if word(&bytes[6..]) != 0 && udp_checksum(ip.src, ip.dst, bytes) != 0 {
            return None;
        }
        Some(Self {
            src: word(bytes),
            dst: word(&bytes[2..]),
            payload: &bytes[8..],
        })
    }

    pub fn encode(&self, src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
        let length = self.payload.len() + 8;
        let mut data = Vec::with_capacity(length);
        data.extend_from_slice(&self.src.to_be_bytes());
        data.extend_from_slice(&self.dst.to_be_bytes());
        data.extend_from_slice(&(length as u16).to_be_bytes());
        data.extend_from_slice(&[0; 2]);
        data.extend_from_slice(self.payload);
        let mut check = udp_checksum(src, dst, &data);
        if check == 0 {
            check = u16::MAX;
        }
        data[6..8].copy_from_slice(&check.to_be_bytes());
        data
    }
}

pub fn echo_checksum(data: &mut [u8]) {
    data[2..4].fill(0);
    let check = checksum(data);
    data[2..4].copy_from_slice(&check.to_be_bytes());
}
