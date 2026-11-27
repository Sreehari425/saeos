//! Show the kernel's Ethernet interface and IPv4 address from `/proc/netcfg`.

#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use libsaeos::prelude::*;
use libsaeos::{Args, entry, fs};

entry!(main);

fn broadcast(address: &str) -> Option<Ipv4Addr> {
    let (ip, prefix) = address.split_once('/')?;
    let ip = ip.parse::<Ipv4Addr>().ok()?;
    let prefix = prefix.parse::<u8>().ok()?;
    // Point-to-point /31 and single-address /32 networks have no directed broadcast.
    (1..31)
        .contains(&prefix)
        .then(|| Ipv4Addr::from_bits(ip.to_bits() | (u32::MAX >> prefix)))
}

fn main(_args: Args) -> i32 {
    const NETCFG: &str = "/proc/netcfg";

    if !matches!(
        coreutils::arguments().as_slice(),
        ["a" | "address"] | ["a" | "address", "show"]
    ) {
        eprintln!("usage: ip address [show]");
        return 2;
    }

    let config = match fs::read_to_string(NETCFG) {
        Ok(config) => config,
        Err(error) => return coreutils::report("ip", NETCFG, error),
    };
    let field = |key| {
        config
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(name, value)| (name == key).then_some(value))
    };
    let link = field("link");
    if link == Some("unavailable") {
        println!("No network interfaces");
        return 0;
    }
    let (Some(link @ ("up" | "down")), Some(name), Some(mtu), Some(mac)) =
        (link, field("interface"), field("mtu"), field("mac"))
    else {
        eprintln!("ip: {NETCFG}: incomplete interface data");
        return 1;
    };

    let (flags, state) = if link == "up" {
        ("BROADCAST,UP,LOWER_UP", "UP")
    } else {
        ("NO-CARRIER,BROADCAST,UP", "DOWN")
    };
    println!("1: {name}: <{flags}> mtu {mtu} state {state}");
    println!("    link/ether {mac} brd ff:ff:ff:ff:ff:ff");
    if let Some(address) = field("address") {
        let broadcast = broadcast(address)
            .map(|ip| format!(" brd {ip}"))
            .unwrap_or_default();
        let dynamic = if field("mode") == Some("dhcp") {
            " dynamic"
        } else {
            ""
        };
        println!("    inet {address}{broadcast}{dynamic} {name}");
    }
    0
}
