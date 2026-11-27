//! Echo request data and reply matching for the ping program.

use core::net::{Ipv4Addr, SocketAddrV4};

pub const PROBE_LEN: usize = 64;

pub fn request(sequence: u16, token: u64) -> [u8; PROBE_LEN] {
    let mut packet = [0; PROBE_LEN];
    packet[0] = 8;
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..16].copy_from_slice(&token.to_be_bytes());
    packet
}

pub fn matches(peer: Ipv4Addr, source: SocketAddrV4, request: &[u8], reply: &[u8]) -> bool {
    *source.ip() == peer
        && reply.len() == request.len()
        && reply.len() >= 8
        && reply[..2] == [0, 0]
        && reply[6..] == request[6..]
}

pub fn remaining(now: u64, deadline: u64, interval: u64) -> u64 {
    deadline.saturating_sub(now).min(interval)
}
