//! The bounded response parser used by the SAEOS HTTP client.

use alloc::vec::Vec;

const MAX_HEADERS: usize = 8192;

#[derive(Debug, PartialEq, Eq)]
pub enum Body {
    Length(u64),
    UntilEof,
}

impl Body {
    pub fn consume<'a>(&mut self, bytes: &'a [u8]) -> &'a [u8] {
        match self {
            Self::UntilEof => bytes,
            Self::Length(remaining) => {
                let count = (*remaining).min(bytes.len() as u64);
                *remaining -= count;
                &bytes[..count as usize]
            }
        }
    }

    pub fn complete(&self) -> bool {
        *self == Self::Length(0)
    }

    pub fn eof(&self) -> Result<(), &'static str> {
        if matches!(self, Self::Length(1..)) {
            Err("truncated HTTP body")
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
pub struct Headers(Vec<u8>);

impl Headers {
    /// Return the bytes consumed from this read and the framing, once known.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(usize, Option<Body>), &'static str> {
        for (index, byte) in bytes.iter().enumerate() {
            if self.0.len() >= MAX_HEADERS {
                return Err("HTTP headers exceed 8 KiB");
            }
            self.0.push(*byte);
            if self.0.ends_with(b"\r\n\r\n") {
                return Ok((index + 1, Some(parse(&self.0)?)));
            }
        }
        Ok((bytes.len(), None))
    }
}

fn parse(headers: &[u8]) -> Result<Body, &'static str> {
    let headers = core::str::from_utf8(headers).map_err(|_| "invalid HTTP headers")?;
    let mut lines = headers[..headers.len() - 4].split("\r\n");
    let status = lines.next().ok_or("missing HTTP status")?;
    let (version, status) = status.split_once(' ').ok_or("invalid HTTP status")?;
    let (code, reason) = status.split_once(' ').ok_or("invalid HTTP status")?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || code.len() != 3
        || !code.bytes().all(|byte| byte.is_ascii_digit())
        || !valid_value(reason)
    {
        return Err("invalid HTTP status");
    }
    let code = code.parse::<u16>().map_err(|_| "invalid HTTP status")?;
    if !(200..=599).contains(&code) {
        return Err("unsupported HTTP status");
    }

    let mut length = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid HTTP header")?;
        if key.is_empty() || !key.bytes().all(token) || !valid_value(value) {
            return Err("invalid HTTP header");
        }
        if key.eq_ignore_ascii_case("transfer-encoding")
            || key.eq_ignore_ascii_case("content-encoding")
                && !value
                    .trim_matches([' ', '\t'])
                    .eq_ignore_ascii_case("identity")
        {
            return Err("unsupported HTTP encoding");
        }
        if key.eq_ignore_ascii_case("content-length") {
            let value = value.trim_matches([' ', '\t']);
            if length.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err("invalid HTTP Content-Length");
            }
            length = Some(
                value
                    .parse::<u64>()
                    .map_err(|_| "invalid HTTP Content-Length")?,
            );
        }
    }
    Ok(match code {
        204 | 304 => Body::Length(0),
        _ => length.map_or(Body::UntilEof, Body::Length),
    })
}

fn valid_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || byte >= b' ' && byte != 0x7f)
}

fn token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&byte)
}
