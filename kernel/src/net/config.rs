use super::wire::unicast;
use crate::cmdline::Params;
use core::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: [Option<Ipv4Addr>; 2],
}

impl Config {
    pub fn on_link(self, ip: Ipv4Addr) -> bool {
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix))
            .unwrap_or(0);
        ip.to_bits() & mask == self.ip.to_bits() & mask
    }

    pub fn next_hop(self, ip: Ipv4Addr) -> Option<Ipv4Addr> {
        if self.on_link(ip) {
            Some(ip)
        } else {
            self.gateway
        }
    }

    pub fn directed_broadcast(self, ip: Ipv4Addr) -> bool {
        self.prefix < 31
            && self.on_link(ip)
            && ip.to_bits() | (u32::MAX << (32 - u32::from(self.prefix))) == u32::MAX
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Static(Config),
    Dhcp,
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub mode: Mode,
    pub dns: Option<[Option<Ipv4Addr>; 2]>,
}

impl Settings {
    pub const OFF: Self = Self {
        mode: Mode::Off,
        dns: None,
    };

    pub fn parse(params: &Params<'_>) -> Result<Self, &'static str> {
        let mode = params.get("net").unwrap_or("dhcp");
        if mode == "off" {
            return Ok(Self::OFF);
        }
        let dns = params
            .get("net.dns")
            .map(|text| {
                let mut parts = text.split(',');
                let first = parts
                    .next()
                    .and_then(parse_address)
                    .ok_or("invalid net.dns")?;
                let second = parts
                    .next()
                    .map(|part| parse_address(part).ok_or("invalid net.dns"))
                    .transpose()?;
                if parts.next().is_some() {
                    return Err("net.dns accepts at most two addresses");
                }
                Ok([Some(first), second])
            })
            .transpose()?;
        let mode = match mode {
            "static" => {
                let (address, prefix) = params
                    .get("net.addr")
                    .and_then(|value| value.split_once('/'))
                    .ok_or("net=static needs net.addr=IP/PREFIX")?;
                let ip = parse_address(address).ok_or("invalid net.addr")?;
                let prefix = prefix
                    .parse::<u8>()
                    .ok()
                    .filter(|value| (1..=32).contains(value))
                    .ok_or("invalid IPv4 prefix")?;
                let gateway = params
                    .get("net.gateway")
                    .map(|value| parse_address(value).ok_or("invalid net.gateway"))
                    .transpose()?;
                let config = Config {
                    ip,
                    prefix,
                    gateway,
                    dns: dns.unwrap_or_default(),
                };
                if config.directed_broadcast(ip)
                    || gateway.is_some_and(|address| {
                        address == ip
                            || !config.on_link(address)
                            || config.directed_broadcast(address)
                    })
                {
                    return Err("invalid static IPv4 address or gateway");
                }
                Mode::Static(config)
            }
            "dhcp" if params.get("net.addr").is_none() && params.get("net.gateway").is_none() => {
                Mode::Dhcp
            }
            "dhcp" => return Err("net.addr and net.gateway require net=static"),
            _ => return Err("net must be off, dhcp, or static"),
        };
        Ok(Self { mode, dns })
    }

    pub fn effective_dns(self, lease: [Option<Ipv4Addr>; 2]) -> [Option<Ipv4Addr>; 2] {
        self.dns.unwrap_or(lease)
    }
}

fn parse_address(text: &str) -> Option<Ipv4Addr> {
    text.parse().ok().filter(|ip| unicast(*ip))
}

pub fn prefix_from_mask(mask: Ipv4Addr) -> Option<u8> {
    let bits = mask.to_bits();
    let prefix = bits.leading_ones();
    (prefix != 0 && bits == u32::MAX << (32 - prefix)).then_some(prefix as u8)
}
