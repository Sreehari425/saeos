//! Bounded DNS name encoding and response parsing.

use alloc::vec::Vec;
use core::net::Ipv4Addr;

const HEADER: usize = 12;
const A: u16 = 1;
const CNAME: u16 = 5;
const IN: u16 = 1;
const MAX_ALIASES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    wire: Vec<u8>,
}

impl Name {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_suffix('.').unwrap_or(text);
        if text.len() > 253 {
            return None;
        }
        let mut wire = Vec::with_capacity(text.len() + 2);
        for label in text.as_bytes().split(|byte| *byte == b'.') {
            if label.is_empty()
                || label.len() > 63
                || !label
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            {
                return None;
            }
            wire.push(label.len() as u8);
            wire.extend(label.iter().map(u8::to_ascii_lowercase));
        }
        wire.push(0);
        Some(Self { wire })
    }

    fn decode(message: &[u8], position: &mut usize) -> Option<Self> {
        let mut wire = Vec::new();
        let mut cursor = *position;
        let mut jumps = 0;
        loop {
            let length = *message.get(cursor)?;
            if length & 0xc0 == 0xc0 {
                let tail = *message.get(cursor + 1)?;
                let target = usize::from(u16::from_be_bytes([length & 0x3f, tail]));
                if target < HEADER || target >= cursor || jumps == 16 {
                    return None;
                }
                if jumps == 0 {
                    *position = cursor + 2;
                }
                jumps += 1;
                cursor = target;
                continue;
            }
            if length > 63 || wire.len() + 1 + usize::from(length) > 255 {
                return None;
            }
            wire.push(length);
            cursor += 1;
            if length == 0 {
                if jumps == 0 {
                    *position = cursor;
                }
                return Some(Self { wire });
            }
            let end = cursor + usize::from(length);
            wire.extend(message.get(cursor..end)?.iter().map(u8::to_ascii_lowercase));
            cursor = end;
        }
    }
}

fn word(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

pub fn query(name: &Name, id: u16) -> Vec<u8> {
    let mut request = alloc::vec![0; HEADER];
    request[..2].copy_from_slice(&id.to_be_bytes());
    request[2] = 1; // Recursion desired.
    request[5] = 1;
    request.extend_from_slice(&name.wire);
    request.extend_from_slice(&[0, 1, 0, 1]); // A, IN
    request
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Address(Ipv4Addr),
    Alias(Name),
    Negative,
    Truncated,
    Retry,
}

/// A packet with a mismatched or malformed question cannot answer the request.
pub fn answer(message: &[u8], id: u16, name: &Name) -> Option<Answer> {
    if message.len() < HEADER
        || word(message) != id
        || message[2] & 0xf8 != 0x80
        || word(&message[4..]) != 1
    {
        return None;
    }
    let mut pos = HEADER;
    if Name::decode(message, &mut pos)? != *name || message.get(pos..pos + 4)? != [0, 1, 0, 1] {
        return None;
    }
    pos += 4;
    if message[2] & 2 != 0 {
        return Some(Answer::Truncated);
    }
    match message[3] & 15 {
        0 => {}
        3 => return Some(Answer::Negative),
        _ => return Some(Answer::Retry),
    }

    let records = usize::from(word(&message[6..]));
    // A minimal resource record is at least a root name and ten fixed bytes.
    if records > (message.len() - pos) / 11 {
        return None;
    }
    let mut answers = Vec::new();
    for _ in 0..records {
        let owner = Name::decode(message, &mut pos)?;
        let record = message.get(pos..pos + 10)?;
        let kind = word(record);
        let class = word(&record[2..]);
        let length = usize::from(word(&record[8..]));
        pos += 10;
        let end = pos + length;
        let data = message.get(pos..end)?;
        if class == IN {
            match kind {
                A if length == 4 => {
                    answers.push((
                        owner,
                        Answer::Address(Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?)),
                    ));
                }
                CNAME => {
                    let target = Name::decode(message, &mut pos)?;
                    if pos != end {
                        return None;
                    }
                    answers.push((owner, Answer::Alias(target)));
                }
                _ => {}
            }
        }
        pos = end;
    }

    let mut current = name;
    let mut visited = Vec::new();
    for _ in 0..=MAX_ALIASES {
        if visited.contains(&current) {
            return None;
        }
        visited.push(current);
        match answers
            .iter()
            .find(|(owner, _)| owner == current)
            .map(|(_, value)| value)
        {
            Some(Answer::Address(address)) => return Some(Answer::Address(*address)),
            Some(Answer::Alias(target)) => current = target,
            None if current == name => return Some(Answer::Negative),
            None => return Some(Answer::Alias(current.clone())),
            _ => return None,
        }
    }
    None
}
