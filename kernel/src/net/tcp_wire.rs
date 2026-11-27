use super::wire::{IpPacket, MTU, checksum, word};
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};

pub const PROTOCOL: u8 = 6;
pub const FIN: u8 = 1;
pub const SYN: u8 = 2;
pub const RST: u8 = 4;
pub const ACK: u8 = 16;
pub const MSS: usize = MTU - 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
}

pub struct Segment<'a> {
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    pub mss: Option<u16>,
    pub data: &'a [u8],
}

impl Segment<'_> {
    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    pub fn len(&self) -> u32 {
        self.data.len() as u32 + u32::from(self.has(SYN)) + u32::from(self.has(FIN))
    }

    pub fn encode(&self, endpoints: Endpoints) -> Vec<u8> {
        let header = if self.mss.is_some() { 24 } else { 20 };
        let mut bytes = vec![0; header + self.data.len()];
        bytes[..2].copy_from_slice(&endpoints.local.port().to_be_bytes());
        bytes[2..4].copy_from_slice(&endpoints.remote.port().to_be_bytes());
        bytes[4..8].copy_from_slice(&self.seq.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.ack.to_be_bytes());
        bytes[12] = (header as u8 / 4) << 4;
        bytes[13] = self.flags;
        bytes[14..16].copy_from_slice(&self.window.to_be_bytes());
        if let Some(mss) = self.mss {
            bytes[20..22].copy_from_slice(&[2, 4]);
            bytes[22..24].copy_from_slice(&mss.to_be_bytes());
        }
        bytes[header..].copy_from_slice(self.data);
        let sum = check(*endpoints.local.ip(), *endpoints.remote.ip(), &bytes);
        bytes[16..18].copy_from_slice(&sum.to_be_bytes());
        bytes
    }
}

pub fn parse<'a>(ip: &IpPacket<'a>) -> Option<(Endpoints, Segment<'a>)> {
    let bytes = ip.payload;
    if !(20..=MTU - 20).contains(&bytes.len()) || check(ip.src, ip.dst, bytes) != 0 {
        return None;
    }
    let header = usize::from(bytes[12] >> 4) * 4;
    if !(20..=bytes.len()).contains(&header) {
        return None;
    }
    let endpoints = Endpoints {
        local: SocketAddrV4::new(ip.dst, word(&bytes[2..])),
        remote: SocketAddrV4::new(ip.src, word(bytes)),
    };
    if endpoints.local.port() == 0 || endpoints.remote.port() == 0 {
        return None;
    }
    let mut options = &bytes[20..header];
    let mut mss = None;
    while let Some((&kind, rest)) = options.split_first() {
        match kind {
            0 => break,
            1 => options = rest,
            _ => {
                let len = usize::from(*rest.first()?);
                if len < 2 || len > options.len() {
                    return None;
                }
                if kind == 2 {
                    if len != 4 || mss.is_some() || word(&options[2..]) == 0 {
                        return None;
                    }
                    mss = Some(word(&options[2..]));
                }
                options = &options[len..];
            }
        }
    }
    let flags = bytes[13];
    if flags & SYN != 0 && (flags & (FIN | RST) != 0 || header != bytes.len()) {
        return None;
    }
    Some((
        endpoints,
        Segment {
            seq: u32::from_be_bytes(bytes[4..8].try_into().ok()?),
            ack: u32::from_be_bytes(bytes[8..12].try_into().ok()?),
            flags,
            window: word(&bytes[14..]),
            mss,
            data: &bytes[header..],
        },
    ))
}

fn check(src: Ipv4Addr, dst: Ipv4Addr, bytes: &[u8]) -> u16 {
    let mut pseudo = [0; MTU + 12];
    pseudo[..4].copy_from_slice(&src.octets());
    pseudo[4..8].copy_from_slice(&dst.octets());
    pseudo[9] = PROTOCOL;
    pseudo[10..12].copy_from_slice(&(bytes.len() as u16).to_be_bytes());
    pseudo[12..12 + bytes.len()].copy_from_slice(bytes);
    checksum(&pseudo[..12 + bytes.len()])
}
