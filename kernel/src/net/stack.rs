use super::config::{Config, Mode, Settings};
use super::dhcp::Client;
use super::socket::{Kind, Socket, Sockets};
use super::wire::{
    self, Arp, BROADCAST_MAC, Datagram, ETH_ARP, ETH_IPV4, ICMP, IpPacket, Mac, UDP,
};
use super::{tcp::Tcp, tcp_wire};
use crate::fs::errno::{Errno, FsResult};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::net::{Ipv4Addr, SocketAddrV4};

const MAX_OUTPUT: usize = 32;
const MAX_NEIGHBORS: usize = 16;
const ARP_RETRY_MS: u64 = 250;
const ARP_PROBES: u8 = 3;
const ARP_LIFETIME_MS: u64 = 60_000;
const PENDING_LIFETIME_MS: u64 = 1_000;

struct Neighbor {
    ip: Ipv4Addr,
    mac: Option<Mac>,
    deadline: u64,
    probes: u8,
}

struct Pending {
    next_hop: Ipv4Addr,
    expires: u64,
    packet: Vec<u8>,
}

pub struct Stack {
    mac: Mac,
    settings: Settings,
    config: Option<Config>,
    dhcp: Option<Client>,
    neighbors: Vec<Neighbor>,
    pending: VecDeque<Pending>,
    outgoing: VecDeque<Vec<u8>>,
    pub sockets: Sockets,
    pub tcp: Tcp,
    pub link_up: bool,
    pub rx: u64,
    pub tx: u64,
    pub dropped: u64,
}

impl Stack {
    pub fn new(mac: Mac, settings: Settings, xid: u32, now: u64) -> Self {
        Self {
            mac,
            settings,
            config: match settings.mode {
                Mode::Static(config) => Some(config),
                _ => None,
            },
            dhcp: (settings.mode == Mode::Dhcp).then(|| Client::new(xid, now)),
            neighbors: Vec::new(),
            pending: VecDeque::new(),
            outgoing: VecDeque::new(),
            sockets: Sockets::new(),
            tcp: Tcp::default(),
            link_up: false,
            rx: 0,
            tx: 0,
            dropped: 0,
        }
    }

    pub fn config(&self) -> Option<Config> {
        self.config
    }

    pub fn front(&self) -> Option<&[u8]> {
        self.outgoing.front().map(Vec::as_slice)
    }

    pub fn sent(&mut self) {
        self.outgoing.pop_front();
        self.tx += 1;
    }

    fn push(&mut self, frame: Vec<u8>) -> FsResult<()> {
        if self.outgoing.len() == MAX_OUTPUT {
            return Err(Errno::EAGAIN);
        }
        self.outgoing.push_back(frame);
        Ok(())
    }

    pub fn poll(&mut self, now: u64) {
        if let Some(client) = self.dhcp.as_mut() {
            let request = client.poll(now, self.mac);
            self.update_lease(now);
            if let Some(request) = request {
                let datagram = Datagram {
                    src: 68,
                    dst: 67,
                    payload: &request.payload,
                };
                let payload = datagram.encode(request.src, request.dst);
                let packet = IpPacket {
                    src: request.src,
                    dst: request.dst,
                    protocol: UDP,
                    payload: &payload,
                };
                let result = if request.dst.is_broadcast() {
                    self.push(wire::frame(
                        self.mac,
                        BROADCAST_MAC,
                        ETH_IPV4,
                        &packet.encode(),
                    ))
                } else {
                    self.send_ip(packet, now)
                };
                if result.is_err() {
                    self.dropped += 1;
                }
            }
        }

        let mut tcp = core::mem::take(&mut self.tcp);
        tcp.poll(now, |endpoints, segment| {
            self.emit_tcp(endpoints, segment, now)
        });
        self.tcp = tcp;

        let previous_pending = self.pending.len();
        self.pending.retain(|packet| packet.expires > now);
        self.dropped += (previous_pending - self.pending.len()) as u64;
        self.neighbors.retain(|entry| {
            if entry.deadline > now {
                return true;
            }
            entry.mac.is_none()
                && self
                    .pending
                    .iter()
                    .any(|packet| packet.next_hop == entry.ip)
        });

        if let Some(config) = self.config {
            for entry in self.neighbors.iter_mut().filter(|entry| {
                entry.mac.is_none() && entry.deadline <= now && entry.probes < ARP_PROBES
            }) {
                if self.outgoing.len() == MAX_OUTPUT {
                    break;
                }
                let arp = Arp {
                    op: 1,
                    mac: self.mac,
                    ip: config.ip,
                    target_mac: [0; 6],
                    target_ip: entry.ip,
                };
                self.outgoing.push_back(wire::frame(
                    self.mac,
                    BROADCAST_MAC,
                    ETH_ARP,
                    &arp.encode(),
                ));
                entry.probes += 1;
                entry.deadline = now.saturating_add(ARP_RETRY_MS);
            }
        }
        for _ in 0..self.pending.len() {
            if self.outgoing.len() == MAX_OUTPUT {
                break;
            }
            let Some(packet) = self.pending.pop_front() else {
                break;
            };
            if let Some(mac) = self.neighbor(packet.next_hop, now) {
                self.outgoing
                    .push_back(wire::frame(self.mac, mac, ETH_IPV4, &packet.packet));
            } else {
                self.pending.push_back(packet);
            }
        }
    }

    fn emit_tcp(
        &mut self,
        endpoints: tcp_wire::Endpoints,
        segment: &tcp_wire::Segment<'_>,
        now: u64,
    ) -> bool {
        let payload = segment.encode(endpoints);
        self.send_ip(
            IpPacket {
                src: *endpoints.local.ip(),
                dst: *endpoints.remote.ip(),
                protocol: tcp_wire::PROTOCOL,
                payload: &payload,
            },
            now,
        )
        .is_ok()
    }

    fn update_lease(&mut self, now: u64) {
        let config = self
            .dhcp
            .as_ref()
            .and_then(|client| client.config(now))
            .map(|mut config| {
                config.dns = self.settings.effective_dns(config.dns);
                config
            });
        let routing = |value: Config| (value.ip, value.prefix, value.gateway);
        if self.config.map(routing) != config.map(routing) {
            self.neighbors.clear();
            self.dropped += (self.pending.len() + self.outgoing.len()) as u64;
            self.pending.clear();
            self.outgoing.clear();
        }
        if self.config.map(|cfg| cfg.ip) != config.map(|cfg| cfg.ip) {
            self.tcp.address_changed();
        }
        self.config = config;
    }

    fn neighbor(&self, address: Ipv4Addr, now: u64) -> Option<Mac> {
        self.neighbors
            .iter()
            .find(|entry| entry.ip == address && entry.deadline > now)?
            .mac
    }

    fn send_ip(&mut self, packet: IpPacket<'_>, now: u64) -> FsResult<()> {
        let config = self.config.ok_or(Errno::EADDRNOTAVAIL)?;
        if !wire::unicast(packet.dst) || config.directed_broadcast(packet.dst) {
            return Err(Errno::EADDRNOTAVAIL);
        }
        let next_hop = config.next_hop(packet.dst).ok_or(Errno::ENETUNREACH)?;
        if let Some(mac) = self.neighbor(next_hop, now) {
            return self.push(wire::frame(self.mac, mac, ETH_IPV4, &packet.encode()));
        }
        if self.pending.len() == MAX_OUTPUT {
            return Err(Errno::EAGAIN);
        }
        let has_room = self.neighbors.len() < MAX_NEIGHBORS;
        match self.neighbors.iter_mut().find(|entry| entry.ip == next_hop) {
            Some(entry) if entry.mac.is_some() => {
                *entry = Neighbor {
                    ip: next_hop,
                    mac: None,
                    deadline: now,
                    probes: 0,
                };
            }
            Some(_) => {}
            None if has_room => {
                self.neighbors.push(Neighbor {
                    ip: next_hop,
                    mac: None,
                    deadline: now,
                    probes: 0,
                });
            }
            None => return Err(Errno::EAGAIN),
        }
        self.pending.push_back(Pending {
            next_hop,
            expires: now.saturating_add(PENDING_LIFETIME_MS),
            packet: packet.encode(),
        });
        Ok(())
    }

    pub fn bind(&mut self, socket: &Arc<Socket>, address: SocketAddrV4) -> FsResult<()> {
        if !address.ip().is_unspecified()
            && self.config.is_none_or(|config| config.ip != *address.ip())
        {
            return Err(Errno::EADDRNOTAVAIL);
        }
        self.sockets.bind(socket, address)
    }

    pub fn send(
        &mut self,
        socket: &Arc<Socket>,
        destination: SocketAddrV4,
        data: &[u8],
        now: u64,
    ) -> FsResult<()> {
        let config = self.config.ok_or(Errno::EADDRNOTAVAIL)?;
        let src = config.ip;
        let dst = *destination.ip();
        let (protocol, payload) = match socket.kind {
            Kind::Udp => {
                if data.len() > wire::MAX_DATAGRAM {
                    return Err(Errno::EMSGSIZE);
                }
                if destination.port() == 0 {
                    return Err(Errno::EINVAL);
                }
                let port = self.sockets.local(socket, src)?;
                (
                    UDP,
                    Datagram {
                        src: port,
                        dst: destination.port(),
                        payload: data,
                    }
                    .encode(src, dst),
                )
            }
            Kind::Echo => {
                if data.len() > wire::MTU - 20 {
                    return Err(Errno::EMSGSIZE);
                }
                if data.len() < 8 || data[..2] != [8, 0] || destination.port() != 0 {
                    return Err(Errno::EINVAL);
                }
                let identifier = self.sockets.local(socket, src)?;
                let mut echo = data.to_vec();
                echo[4..6].copy_from_slice(&identifier.to_be_bytes());
                wire::echo_checksum(&mut echo);
                (ICMP, echo)
            }
        };
        self.send_ip(
            IpPacket {
                src,
                dst,
                protocol,
                payload: &payload,
            },
            now,
        )
    }

    pub fn receive(&mut self, bytes: &[u8], now: u64) {
        self.rx += 1;
        if !self.handle_frame(bytes, now) {
            self.dropped += 1;
        }
    }

    fn handle_frame(&mut self, bytes: &[u8], now: u64) -> bool {
        let Some((dest, source, kind, payload)) = wire::ethernet(bytes) else {
            return false;
        };
        if (dest != self.mac && dest != BROADCAST_MAC) || source == [0; 6] || source[0] & 1 != 0 {
            return false;
        }
        if kind == ETH_ARP {
            return self.arp(source, payload, now);
        }
        if kind != ETH_IPV4 {
            return false;
        }
        let Some(ip) = IpPacket::parse(payload) else {
            return false;
        };
        if !wire::unicast(ip.src) {
            return false;
        }
        if ip.protocol == UDP {
            let Some(datagram) = Datagram::parse(&ip) else {
                return false;
            };
            if datagram.src == 67 && datagram.dst == 68 {
                let accepted = self
                    .dhcp
                    .as_mut()
                    .is_some_and(|client| client.receive(now, self.mac, ip.dst, datagram.payload));
                if accepted {
                    self.update_lease(now);
                }
                return accepted;
            }
            if dest != self.mac || self.config.is_none_or(|cfg| cfg.ip != ip.dst) {
                return false;
            }
            return self
                .sockets
                .destination(Kind::Udp, ip.dst, datagram.dst)
                .is_some_and(|socket| {
                    socket.enqueue(SocketAddrV4::new(ip.src, datagram.src), datagram.payload)
                });
        }
        if ip.protocol == tcp_wire::PROTOCOL {
            let Some(config) = self.config else {
                return false;
            };
            if dest != self.mac || config.ip != ip.dst || config.directed_broadcast(ip.src) {
                return false;
            }
            let Some((endpoints, segment)) = tcp_wire::parse(&ip) else {
                return false;
            };
            let mut tcp = core::mem::take(&mut self.tcp);
            tcp.input(
                endpoints,
                &segment,
                now,
                tcp_entropy,
                |endpoints, segment| self.emit_tcp(endpoints, segment, now),
            );
            self.tcp = tcp;
            return true;
        }
        if dest != self.mac
            || self.config.is_none_or(|cfg| cfg.ip != ip.dst)
            || ip.protocol != ICMP
            || ip.payload.len() < 8
            || wire::checksum(ip.payload) != 0
        {
            return false;
        }
        match ip.payload[..2] {
            [8, 0] => {
                let mut reply = ip.payload.to_vec();
                reply[0] = 0;
                wire::echo_checksum(&mut reply);
                self.send_ip(
                    IpPacket {
                        src: ip.dst,
                        dst: ip.src,
                        protocol: ICMP,
                        payload: &reply,
                    },
                    now,
                )
                .is_ok()
            }
            [0, 0] => self
                .sockets
                .destination(Kind::Echo, ip.dst, wire::word(&ip.payload[4..]))
                .is_some_and(|socket| socket.enqueue(SocketAddrV4::new(ip.src, 0), ip.payload)),
            _ => false,
        }
    }

    fn arp(&mut self, source: Mac, bytes: &[u8], now: u64) -> bool {
        let Some(config) = self.config else {
            return false;
        };
        let Some(arp) = Arp::parse(bytes) else {
            return false;
        };
        if arp.mac != source || arp.target_ip != config.ip || arp.ip == config.ip {
            return false;
        }
        if arp.op == 2
            && (arp.target_mac != self.mac
                || !self
                    .neighbors
                    .iter()
                    .any(|entry| entry.ip == arp.ip && entry.mac.is_none() && entry.probes != 0))
        {
            return false;
        }
        if wire::unicast(arp.ip) && config.on_link(arp.ip) && !config.directed_broadcast(arp.ip) {
            let learned = Neighbor {
                ip: arp.ip,
                mac: Some(arp.mac),
                deadline: now.saturating_add(ARP_LIFETIME_MS),
                probes: 0,
            };
            if let Some(entry) = self.neighbors.iter_mut().find(|entry| entry.ip == arp.ip) {
                *entry = learned;
            } else if self.neighbors.len() < MAX_NEIGHBORS {
                self.neighbors.push(learned);
            }
        }
        if arp.op == 1 {
            let reply = Arp {
                op: 2,
                mac: self.mac,
                ip: config.ip,
                target_mac: arp.mac,
                target_ip: arp.ip,
            };
            return self
                .push(wire::frame(self.mac, arp.mac, ETH_ARP, &reply.encode()))
                .is_ok();
        }
        true
    }

    pub fn status(&self) -> String {
        let mut text = String::new();
        let mode = if self.dhcp.is_some() {
            "dhcp"
        } else {
            "static"
        };
        let link = if self.link_up { "up" } else { "down" };
        let _ = writeln!(text, "interface eth0\nmode {mode}\nlink {link}");
        let [a, b, c, d, e, f] = self.mac;
        let _ = writeln!(
            text,
            "mac {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}\nmtu {}",
            wire::MTU
        );
        if let Some(config) = self.config {
            let _ = writeln!(text, "address {}/{}", config.ip, config.prefix);
            if let Some(gateway) = config.gateway {
                let _ = writeln!(text, "gateway {gateway}");
            }
        }
        let dns = self
            .settings
            .effective_dns(self.config.map_or([None; 2], |cfg| cfg.dns));
        for server in dns.into_iter().flatten() {
            let _ = writeln!(text, "nameserver {server}");
        }
        let _ = writeln!(
            text,
            "rx {}\ntx {}\ndropped {}",
            self.rx, self.tx, self.dropped
        );
        text
    }
}

fn tcp_entropy() -> Option<u64> {
    #[cfg(not(host_model))]
    {
        crate::arch::x86_64::cpu::rdrand64()
    }
    #[cfg(host_model)]
    {
        Some(0x0766_8421_3574_b328)
    }
}
