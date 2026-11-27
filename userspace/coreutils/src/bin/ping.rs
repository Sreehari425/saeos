//! Finite IPv4 ICMP Echo probes.

#![no_std]
#![no_main]

use core::net::SocketAddrV4;
use libsaeos::net::{DatagramSocket, probe, resolve_ipv4};
use libsaeos::prelude::*;
use libsaeos::{Args, entry, time};

entry!(main);

struct Options {
    host: &'static str,
    count: u16,
    timeout: u64,
}

impl Options {
    fn parse() -> Option<Self> {
        let mut args = libsaeos::env::args().skip(1);
        let mut count = 4;
        let mut seconds = 1;
        let mut host = None;
        while let Some(arg) = args.next() {
            match arg {
                "-c" => count = args.next()?.parse::<u16>().ok().filter(|n| *n > 0)?,
                "-W" => {
                    seconds = args
                        .next()?
                        .parse::<u64>()
                        .ok()
                        .filter(|n| (1..=60).contains(n))?
                }
                arg if !arg.starts_with('-') && host.is_none() => host = Some(arg),
                _ => return None,
            }
        }
        Some(Self {
            host: host?,
            count,
            timeout: seconds * time::NANOS_PER_SECOND,
        })
    }
}

fn ping(options: Options) -> core::result::Result<i32, String> {
    let address =
        resolve_ipv4(options.host).map_err(|error| format!("{}: {error}", options.host))?;
    let socket = DatagramSocket::echo().map_err(|error| format!("{error}"))?;
    let destination = SocketAddrV4::new(address, 0);
    let mut replies = 0_u32;
    let mut buffer = [0; 1500];

    println!("PING {} ({address})", options.host);
    for sequence in 1..=options.count {
        let start = time::now();
        let deadline = start.saturating_add(options.timeout);
        let request = probe::request(sequence, start);
        loop {
            match socket.send_to(destination, &request) {
                Ok(_) => break,
                Err(Errno::EAGAIN) if time::now() < deadline => {
                    time::sleep(time::NANOS_PER_MILLISECOND * 10)
                }
                Err(error) => return Err(format!("{error}")),
            }
        }
        while let Some((count, source)) = socket
            .recv_until(&mut buffer, deadline)
            .map_err(|error| format!("{error}"))?
        {
            if probe::matches(address, source, &request, &buffer[..count]) {
                let microseconds = time::now().saturating_sub(start) / 1000;
                println!(
                    "{count} bytes from {}: icmp_seq={sequence} time={}.{:03} ms",
                    source.ip(),
                    microseconds / 1000,
                    microseconds % 1000
                );
                replies += 1;
                break;
            }
        }
        if sequence < options.count {
            time::sleep_until(start.saturating_add(time::NANOS_PER_SECOND));
        }
    }
    let sent = u32::from(options.count);
    let loss = (sent - replies) * 100 / sent;
    println!("--- {} ping statistics ---", options.host);
    println!("{sent} packets transmitted, {replies} received, {loss}% packet loss");
    Ok(i32::from(replies == 0))
}

fn main(_args: Args) -> i32 {
    let Some(options) = Options::parse() else {
        eprintln!("usage: ping [-c COUNT] [-W SECONDS] HOST");
        return 2;
    };
    match ping(options) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("ping: {error}");
            2
        }
    }
}
