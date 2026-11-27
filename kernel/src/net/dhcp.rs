//! DHCPv4 client. The caller supplies time and delivers complete datagrams.

use super::config::{Config, prefix_from_mask};
use super::wire::{Mac, unicast};
use alloc::vec::Vec;
use core::net::Ipv4Addr;

const SECOND: u64 = 1000;
const COOKIE: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;
const BROADCAST: Ipv4Addr = Ipv4Addr::BROADCAST;

struct Reply {
    xid: u32,
    mac: Mac,
    address: Ipv4Addr,
    kind: u8,
    server: Ipv4Addr,
    mask: Option<Ipv4Addr>,
    gateway: Option<Ipv4Addr>,
    dns: [Option<Ipv4Addr>; 2],
    seconds: u32,
    renewal: Option<u32>,
    rebinding: Option<u32>,
}

fn ip(bytes: &[u8]) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?))
}

fn seconds(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

impl Reply {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 241 || bytes[..3] != [2, 1, 6] || bytes[236..240] != COOKIE {
            return None;
        }
        let mut reply = Self {
            xid: seconds(&bytes[4..8])?,
            mac: bytes[28..34].try_into().ok()?,
            address: ip(&bytes[16..20])?,
            kind: 0,
            server: ANY,
            mask: None,
            gateway: None,
            dns: [None; 2],
            seconds: 0,
            renewal: None,
            rebinding: None,
        };
        let mut options = &bytes[240..];
        let mut seen = [false; 256];
        while let Some((&code, rest)) = options.split_first() {
            options = rest;
            if code == 0 {
                continue;
            }
            if code == 255 {
                return (reply.kind != 0 && unicast(reply.server)).then_some(reply);
            }
            let (&len, rest) = options.split_first()?;
            let (value, rest) = rest.split_at_checked(usize::from(len))?;
            options = rest;
            if matches!(code, 1 | 3 | 6 | 51 | 53 | 54 | 58 | 59)
                && core::mem::replace(&mut seen[usize::from(code)], true)
            {
                return None;
            }
            match code {
                1 => reply.mask = Some(ip(value)?),
                3 | 6 => {
                    if value.is_empty() || value.len() % 4 != 0 {
                        return None;
                    }
                    let mut addresses = value
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(Ipv4Addr::from)
                        .filter(|a| unicast(*a));
                    if code == 3 {
                        reply.gateway = addresses.next();
                    } else {
                        reply.dns = [addresses.next(), addresses.next()];
                    }
                }
                51 => reply.seconds = seconds(value)?,
                53 => reply.kind = *value.first().filter(|_| value.len() == 1)?,
                54 => reply.server = ip(value)?,
                58 => reply.renewal = Some(seconds(value)?),
                59 => reply.rebinding = Some(seconds(value)?),
                _ => {}
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
struct Lease {
    config: Config,
    server: Ipv4Addr,
    renew_at: u64,
    rebind_at: u64,
    expires_at: u64,
}

#[derive(Clone, Copy)]
enum Phase {
    Selecting,
    Requesting { address: Ipv4Addr, server: Ipv4Addr },
    Bound(Lease),
    Renewing(Lease),
}

pub struct Client {
    phase: Phase,
    xid: u32,
    started: u64,
    next: u64,
    retry: u64,
}

pub struct Message {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub payload: Vec<u8>,
}

impl Client {
    pub fn new(xid: u32, now: u64) -> Self {
        Self {
            phase: Phase::Selecting,
            xid,
            started: now,
            next: now,
            retry: SECOND,
        }
    }

    fn restart(&mut self, now: u64) {
        *self = Self::new(self.xid.wrapping_add(1), now);
    }

    pub fn config(&self, now: u64) -> Option<Config> {
        match self.phase {
            Phase::Bound(lease) | Phase::Renewing(lease) if now < lease.expires_at => {
                Some(lease.config)
            }
            _ => None,
        }
    }

    pub fn poll(&mut self, now: u64, mac: Mac) -> Option<Message> {
        match self.phase {
            Phase::Bound(lease) | Phase::Renewing(lease) if now >= lease.expires_at => {
                self.restart(now);
            }
            Phase::Bound(lease) if now >= lease.renew_at => {
                self.phase = Phase::Renewing(lease);
                self.xid = self.xid.wrapping_add(1);
                self.started = now;
                self.next = now;
                self.retry = SECOND;
            }
            Phase::Bound(_) => return None,
            Phase::Requesting { .. } if now.saturating_sub(self.started) >= 16 * SECOND => {
                self.restart(now);
            }
            _ => {}
        }
        if now < self.next {
            return None;
        }
        self.next = now.saturating_add(self.retry);
        self.retry = (self.retry * 2).min(8 * SECOND);
        let (kind, src, dst, choice) = match self.phase {
            Phase::Selecting => (DISCOVER, ANY, BROADCAST, None),
            Phase::Requesting { address, server } => {
                (REQUEST, ANY, BROADCAST, Some((address, server)))
            }
            Phase::Renewing(lease) => {
                let dest = if now < lease.rebind_at {
                    self.next = self.next.min(lease.rebind_at);
                    lease.server
                } else {
                    BROADCAST
                };
                (REQUEST, lease.config.ip, dest, None)
            }
            Phase::Bound(_) => return None,
        };

        let mut data = alloc::vec![0; 240];
        data[..3].copy_from_slice(&[1, 1, 6]);
        data[4..8].copy_from_slice(&self.xid.to_be_bytes());
        let elapsed = (now.saturating_sub(self.started) / SECOND).min(u64::from(u16::MAX)) as u16;
        data[8..10].copy_from_slice(&elapsed.to_be_bytes());
        if src == ANY {
            data[10] = 0x80;
        }
        data[12..16].copy_from_slice(&src.octets());
        data[28..34].copy_from_slice(&mac);
        data[236..].copy_from_slice(&COOKIE);
        data.extend_from_slice(&[53, 1, kind, 61, 7, 1]);
        data.extend_from_slice(&mac);
        if let Some((address, server)) = choice {
            data.extend_from_slice(&[50, 4]);
            data.extend_from_slice(&address.octets());
            data.extend_from_slice(&[54, 4]);
            data.extend_from_slice(&server.octets());
        }
        data.extend_from_slice(&[55, 6, 1, 3, 6, 51, 58, 59, 255]);
        data.resize(data.len().max(300), 0);
        Some(Message {
            src,
            dst,
            payload: data,
        })
    }

    pub fn receive(&mut self, now: u64, mac: Mac, destination: Ipv4Addr, bytes: &[u8]) -> bool {
        let Some(reply) = Reply::parse(bytes) else {
            return false;
        };
        if reply.xid != self.xid
            || reply.mac != mac
            || (destination != BROADCAST
                && destination != reply.address
                && self
                    .config(now)
                    .is_none_or(|config| config.ip != destination))
        {
            return false;
        }
        let previous = match self.phase {
            Phase::Selecting if reply.kind == OFFER && unicast(reply.address) => {
                self.phase = Phase::Requesting {
                    address: reply.address,
                    server: reply.server,
                };
                self.next = now;
                self.started = now;
                self.retry = SECOND;
                return true;
            }
            Phase::Requesting { address, server }
                if reply.server == server && (reply.kind == NAK || reply.address == address) =>
            {
                None
            }
            Phase::Renewing(lease)
                if now < lease.expires_at
                    && (reply.server == lease.server || now >= lease.rebind_at) =>
            {
                Some(lease)
            }
            _ => return false,
        };
        if reply.kind == NAK {
            self.restart(now.saturating_add(SECOND));
            return true;
        }
        if reply.kind != ACK || reply.seconds == 0 || !unicast(reply.address) {
            return false;
        }
        let prefix = match reply.mask {
            Some(mask) => prefix_from_mask(mask),
            None => previous.map(|lease| lease.config.prefix),
        };
        let Some(prefix) = prefix else { return false };
        let mut config = Config {
            ip: reply.address,
            prefix,
            gateway: reply.gateway,
            dns: reply.dns,
        };
        if config.directed_broadcast(config.ip) {
            return false;
        }
        config.gateway = config.gateway.filter(|ip| {
            *ip != config.ip && config.on_link(*ip) && !config.directed_broadcast(*ip)
        });
        let duration = u64::from(reply.seconds) * SECOND;
        let renew = reply
            .renewal
            .map_or(duration / 2, |value| u64::from(value) * SECOND);
        let rebind = reply
            .rebinding
            .map_or(duration * 7 / 8, |value| u64::from(value) * SECOND);
        let (renew, rebind) = if renew < rebind && rebind < duration {
            (renew, rebind)
        } else {
            (duration / 2, duration * 7 / 8)
        };
        self.phase = Phase::Bound(Lease {
            config,
            server: reply.server,
            renew_at: now.saturating_add(renew),
            rebind_at: now.saturating_add(rebind),
            expires_at: now.saturating_add(duration),
        });
        true
    }
}
