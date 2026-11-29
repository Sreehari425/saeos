//! Bounded decoding and encoding of SSH strings and the broker protocol.
use alloc::vec::Vec;

pub const IDENT: &[u8] = b"SSH-2.0-SaeOS";
pub const KEY_ALG: &[u8] = b"ssh-ed25519";
const KEX: &[u8] = b"curve25519-sha256";
const STRICT_CLIENT: &[u8] = b"kex-strict-c-v00@openssh.com";
const CIPHER: &[u8] = b"chacha20-poly1305@openssh.com";
const MAC: &[u8] = b"hmac-sha2-256";

pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        Some(value)
    }

    pub fn array<const N: usize>(&mut self) -> Option<&'a [u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub fn boolean(&mut self) -> Option<bool> {
        self.byte().map(|value| value != 0)
    }

    pub fn number(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(*self.array()?))
    }

    pub fn string(&mut self, limit: usize) -> Option<&'a [u8]> {
        let size = self.number()? as usize;
        (size <= limit).then(|| self.take(size)).flatten()
    }

    pub fn rest(&self) -> &'a [u8] {
        self.0
    }

    pub fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

pub fn number(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub fn string(out: &mut Vec<u8>, bytes: &[u8]) {
    number(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

pub fn key_blob(public: &[u8; 32]) -> Vec<u8> {
    let mut key = Vec::new();
    string(&mut key, KEY_ALG);
    string(&mut key, public);
    key
}

pub fn public_key(blob: &[u8]) -> Option<&[u8; 32]> {
    let mut reader = Reader::new(blob);
    if reader.string(24)? != KEY_ALG {
        return None;
    }
    let public = reader.string(32)?.try_into().ok()?;
    reader.end()?;
    Some(public)
}

pub fn signature(blob: &[u8]) -> Option<&[u8; 64]> {
    let mut reader = Reader::new(blob);
    if reader.string(24)? != KEY_ALG {
        return None;
    }
    let signature = reader.string(64)?.try_into().ok()?;
    reader.end()?;
    Some(signature)
}

pub fn signed_user_request(session: &[u8; 32], user: &[u8], key: &[u8]) -> Vec<u8> {
    let mut request = Vec::new();
    string(&mut request, session);
    request.push(50);
    string(&mut request, user);
    string(&mut request, b"ssh-connection");
    string(&mut request, b"publickey");
    request.push(1);
    string(&mut request, KEY_ALG);
    string(&mut request, key);
    request
}

pub fn ident_valid(line: &[u8]) -> bool {
    line.len() <= 253
        && line.iter().all(|byte| (0x20..=0x7e).contains(byte))
        && line
            .strip_prefix(b"SSH-2.0-")
            .is_some_and(|software| !software.is_empty() && software[0] != b' ')
}

pub fn proposal(cookie: &[u8; 16], initial: bool) -> Vec<u8> {
    let mut packet = alloc::vec![20];
    packet.extend_from_slice(cookie);
    string(
        &mut packet,
        if initial {
            b"curve25519-sha256,ext-info-s,kex-strict-s-v00@openssh.com"
        } else {
            KEX
        },
    );
    for list in [
        KEY_ALG, CIPHER, CIPHER, MAC, MAC, b"none", b"none", b"", b"",
    ] {
        string(&mut packet, list);
    }
    packet.extend_from_slice(&[0; 5]);
    packet
}

pub struct Proposal {
    pub discard_guess: bool,
    pub ext_info: bool,
}

pub fn negotiate(packet: &[u8], initial: bool) -> Option<Proposal> {
    if packet.len() > 8192 {
        return None;
    }
    let mut reader = Reader::new(packet);
    if reader.byte()? != 20 {
        return None;
    }
    reader.take(16)?;
    let kex = reader.string(4096)?;
    let host = reader.string(4096)?;
    if !contains(kex, KEX) || !contains(host, KEY_ALG) || (initial && !contains(kex, STRICT_CLIENT))
    {
        return None;
    }
    for required in [CIPHER, CIPHER, b"", b"", b"none", b"none", b"", b""] {
        let list = reader.string(4096)?;
        if !required.is_empty() && !contains(list, required) {
            return None;
        }
    }
    let guess = reader.boolean()?;
    reader.number()?;
    reader.end()?;
    Some(Proposal {
        discard_guess: guess && (first_name(kex) != KEX || first_name(host) != KEY_ALG),
        ext_info: initial && contains(kex, b"ext-info-c"),
    })
}

fn first_name(list: &[u8]) -> &[u8] {
    list.split(|&byte| byte == b',').next().unwrap_or(&[])
}

fn contains(list: &[u8], name: &[u8]) -> bool {
    list.split(|&byte| byte == b',').any(|entry| entry == name)
}

/// RFC 4251 positive mpint. X25519 output is interpreted as network-order
/// bytes in SSH's exchange hash despite the curve's native encoding.
pub fn mpint(output: &mut Vec<u8>, bytes: &[u8; 32]) {
    let start = bytes
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(bytes.len());
    let body = &bytes[start..];
    let leading = body.first().is_some_and(|byte| byte & 0x80 != 0);
    number(output, body.len() as u32 + u32::from(leading));
    if leading {
        output.push(0);
    }
    output.extend_from_slice(body);
}

pub fn base64_into(input: &[u8], output: &mut Vec<u8>, limit: usize) -> Option<()> {
    let mut bits = 0;
    let mut value = 0u16;
    let mut padding = 0;
    for &byte in input {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            _ => return None,
        };
        if padding != 0 {
            return None;
        }
        value = (value << 6) | u16::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if output.len() == limit {
                return None;
            }
            output.push((value >> bits) as u8);
        }
    }
    let expected = match bits {
        0 => 0,
        2 => 1,
        4 => 2,
        _ => return None,
    };
    if (padding != 0 && padding != expected) || value & ((1 << bits) - 1) != 0 {
        return None;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base64(input: &[u8], limit: usize) -> Option<Vec<u8>> {
        let mut result = Vec::new();
        base64_into(input, &mut result, limit)?;
        Some(result)
    }

    #[test]
    fn wire_rejects_truncated_oversized_and_noncanonical_input() {
        assert_eq!(Reader::new(&[0xff; 4]).string(40), None);
        assert_eq!(Reader::new(b"\0\0\0\x04xy").string(4), None);
        assert!(base64(b"abc!", 8).is_none());
        assert!(base64(b"YR==", 8).is_none());
        assert!(base64(b"YQ=", 8).is_none());
        assert_eq!(base64(b"YQ==", 8).unwrap(), b"a");
        assert!(!ident_valid(b"SSH-2.0-unsafe\x1b[2J"));
    }

    #[test]
    fn proposal_and_key_decoders_survive_truncation_and_mutation() {
        let mut offer = proposal(&[0x42; 16], true);
        let offset = offer
            .windows(b"s-v00".len())
            .position(|window| window == b"s-v00")
            .unwrap();
        offer[offset] = b'c';
        assert!(negotiate(&offer, true).is_some());
        for end in 0..offer.len() {
            assert!(negotiate(&offer[..end], true).is_none());
        }
        let mut seed = 0x51f2_18a4u32;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let mut candidate = offer.clone();
            let index = seed as usize % candidate.len();
            candidate[index] ^= (seed >> 16) as u8;
            let _ = negotiate(&candidate, true);
            let _ = public_key(&candidate);
            let _ = signature(&candidate);
            let _ = base64(&candidate, 256);
        }
    }

    #[test]
    fn signed_requests_bind_the_user_and_the_original_session() {
        let key = key_blob(&[9; 32]);
        let first = signed_user_request(&[1; 32], b"sae", &key);
        assert_ne!(first, signed_user_request(&[2; 32], b"sae", &key));
        assert_ne!(first, signed_user_request(&[1; 32], b"user", &key));
    }
}
