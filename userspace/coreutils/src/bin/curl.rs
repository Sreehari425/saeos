//! Fetch a single HTTP URL, with verified HTTPS in OpenSSL-enabled builds.

#![no_std]
#![no_main]

use core::net::SocketAddrV4;
use coreutils::http::Headers;
use libsaeos::net::{TcpStream, resolve_ipv4};
use libsaeos::prelude::*;
use libsaeos::{Args, entry, io, time};

entry!(main);

struct Url<'a> {
    host: &'a str,
    secure: bool,
    authority: &'a str,
    port: u16,
    path: String,
}

impl<'a> Url<'a> {
    fn parse(url: &'a str) -> Option<Self> {
        let (url, secure) = if let Some(url) = url.strip_prefix("https://") {
            (url, true)
        } else {
            (url.strip_prefix("http://")?, false)
        };
        if url.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return None;
        }
        let url = url.split('#').next()?;
        let end = url.find(['/', '?']).unwrap_or(url.len());
        let (authority, target) = url.split_at(end);
        let (host, port) = if let Some((host, port)) = authority.split_once(':') {
            (host, port.parse::<u16>().ok().filter(|port| *port != 0)?)
        } else {
            (authority, if secure { 443 } else { 80 })
        };
        if host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        {
            return None;
        }
        let path = if target.starts_with('/') {
            String::from(target)
        } else {
            format!("/{target}")
        };
        Some(Self {
            host,
            secure,
            authority,
            port,
            path,
        })
    }
}

fn fetch(url: Url<'_>, ca: &str) -> core::result::Result<(), String> {
    let ip = resolve_ipv4(url.host).map_err(|error| format!("{}: {error}", url.host))?;
    let deadline = time::now().saturating_add(30 * time::NANOS_PER_SECOND);
    let remote = SocketAddrV4::new(ip, url.port);
    let socket =
        TcpStream::connect_until(remote, deadline).map_err(|error| format!("{remote}: {error}"))?;
    let mut socket = if url.secure {
        #[cfg(feature = "openssl-https")]
        {
            Transport::Tls(libsaeos_openssl::Stream::connect(
                socket, url.host, ca, deadline,
            )?)
        }
        #[cfg(not(feature = "openssl-https"))]
        {
            let _ = ca;
            return Err(String::from("HTTPS requires the OpenSSL image"));
        }
    } else {
        Transport::Plain(socket)
    };
    let request = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nConnection: close\r\n\r\n",
        url.path, url.authority
    );
    socket
        .write_all_until(request.as_bytes(), deadline)
        .map_err(|error| format!("{error}"))?;

    let mut read = |buf: &mut [u8]| {
        socket
            .read_until(buf, deadline)
            .map_err(|error| format!("{error}"))
    };
    let mut buffer = [0; 4096];
    let mut headers = Headers::default();
    let (mut body, mut offset, mut count) = loop {
        let count = read(&mut buffer)?;
        if count == 0 {
            return Err(String::from("truncated HTTP headers"));
        }
        let (offset, body) = headers.push(&buffer[..count]).map_err(String::from)?;
        if let Some(body) = body {
            break (body, offset, count);
        }
    };
    loop {
        io::write_all(1, body.consume(&buffer[offset..count]))
            .map_err(|error| format!("stdout: {error}"))?;
        if body.complete() {
            break;
        }
        count = read(&mut buffer)?;
        if count == 0 {
            body.eof().map_err(String::from)?;
            break;
        }
        offset = 0;
    }
    socket.shutdown_until(deadline)
}

fn main(_args: Args) -> i32 {
    let args = coreutils::arguments();
    let (url, ca) = match args.as_slice() {
        [url] => (*url, "/etc/ssl/certs/ca-certificates.crt"),
        [option, ca, url] if *option == "--cacert" => (*url, *ca),
        _ => {
            eprintln!("usage: curl [--cacert FILE] http[s]://HOST[:PORT][/PATH]");
            return 2;
        }
    };
    let Some(url) = Url::parse(url) else {
        eprintln!("curl: expected an HTTP or HTTPS URL");
        return 2;
    };
    match fetch(url, ca) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("curl: {error}");
            1
        }
    }
}

enum Transport {
    Plain(TcpStream),
    #[cfg(feature = "openssl-https")]
    Tls(libsaeos_openssl::Stream),
}
impl Transport {
    fn shutdown_until(&mut self, deadline: u64) -> core::result::Result<(), String> {
        match self {
            Self::Plain(_) => {
                let _ = deadline;
                Ok(())
            }
            #[cfg(feature = "openssl-https")]
            Self::Tls(s) => s.shutdown_until(deadline),
        }
    }

    fn read_until(&mut self, buf: &mut [u8], deadline: u64) -> core::result::Result<usize, String> {
        match self {
            Self::Plain(s) => s.read_until(buf, deadline).map_err(|e| format!("{e}")),
            #[cfg(feature = "openssl-https")]
            Self::Tls(s) => s.read_until(buf, deadline),
        }
    }
    fn write_all_until(&mut self, buf: &[u8], deadline: u64) -> core::result::Result<(), String> {
        match self {
            Self::Plain(s) => s.write_all_until(buf, deadline).map_err(|e| format!("{e}")),
            #[cfg(feature = "openssl-https")]
            Self::Tls(s) => s.write_all_until(buf, deadline),
        }
    }
}
