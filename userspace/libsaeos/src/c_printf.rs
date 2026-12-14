//! Shared printf parser for descriptor streams and bounded C strings.

#![allow(clippy::missing_safety_doc)]

use crate::c::c_bytes;
use crate::c_stdio::{File, stdout, write_formatted};
use crate::errno::{Errno, set_errno};
use alloc::{format, string::String, vec::Vec};
use core::ffi::{VaList, c_char, c_int, c_void};
use core::ptr;
use saeos_c_api_macros::c_api;

enum Destination {
    Stream(Vec<u8>),
    String { pointer: *mut u8, capacity: usize },
}

struct Output {
    destination: Destination,
    count: usize,
}

impl Output {
    fn write(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        match &mut self.destination {
            Destination::Stream(data) => {
                data.try_reserve(bytes.len()).map_err(|_| Errno::ENOMEM)?;
                data.extend_from_slice(bytes);
            }
            Destination::String { pointer, capacity } => {
                let length = bytes.len().min(capacity.saturating_sub(self.count));
                if length != 0 {
                    unsafe {
                        ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.add(self.count), length)
                    };
                }
            }
        }
        self.count = self
            .count
            .checked_add(bytes.len())
            .filter(|&count| count <= c_int::MAX as usize)
            .ok_or(Errno::EOVERFLOW)?;
        Ok(())
    }

    fn pad(&mut self, byte: u8, mut count: usize) -> Result<(), Errno> {
        let chunk = [byte; 64];
        while count != 0 {
            let length = count.min(chunk.len());
            self.write(&chunk[..length])?;
            count -= length;
        }
        Ok(())
    }

    fn field(
        &mut self,
        spec: &Spec,
        prefix: &[u8],
        body: &[u8],
        zeroes: usize,
        numeric: bool,
    ) -> Result<(), Errno> {
        let padding = spec
            .width
            .saturating_sub(prefix.len() + body.len() + zeroes);
        let zero_pad = numeric && spec.zero && spec.precision.is_none() && !spec.left;
        if !spec.left && !zero_pad {
            self.pad(b' ', padding)?;
        }
        self.write(prefix)?;
        self.pad(b'0', zeroes + if zero_pad { padding } else { 0 })?;
        self.write(body)?;
        if spec.left {
            self.pad(b' ', padding)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Spec {
    left: bool,
    zero: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
    length: Length,
}

#[derive(Default)]
enum Length {
    #[default]
    Int,
    Char,
    Short,
    Wide,
    LongDouble,
}

fn decimal(format: &mut &[u8]) -> Result<usize, Errno> {
    let mut number = 0;
    while let [byte @ b'0'..=b'9', rest @ ..] = format {
        number = (number * 10 + usize::from(*byte - b'0')).min(c_int::MAX as usize + 1);
        if number > c_int::MAX as usize {
            return Err(Errno::EOVERFLOW);
        }
        *format = rest;
    }
    Ok(number)
}

impl Spec {
    unsafe fn parse(format: &mut &[u8], args: &mut VaList<'_>) -> Result<Self, Errno> {
        let mut spec = Self::default();
        while let [flag, rest @ ..] = *format {
            match flag {
                b'-' => spec.left = true,
                b'0' => spec.zero = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alternate = true,
                b'\'' => {} // The C locale has no grouping separator.
                _ => break,
            }
            *format = rest;
        }
        spec.width = if let [b'*', rest @ ..] = *format {
            *format = rest;
            let width = unsafe { args.next_arg::<c_int>() };
            spec.left |= width < 0;
            width.unsigned_abs() as usize
        } else {
            decimal(format)?
        };
        if let [b'.', rest @ ..] = *format {
            *format = rest;
            spec.precision = if let [b'*', rest @ ..] = *format {
                *format = rest;
                usize::try_from(unsafe { args.next_arg::<c_int>() }).ok()
            } else {
                Some(decimal(format)?)
            };
        }
        let (length, count) = match *format {
            [b'h', b'h', ..] => (Length::Char, 2),
            [b'h', ..] => (Length::Short, 1),
            [b'l', b'l', ..] => (Length::Wide, 2),
            [b'l' | b'j' | b'z' | b't', ..] => (Length::Wide, 1),
            [b'L', ..] => (Length::LongDouble, 1),
            _ => (Length::Int, 0),
        };
        spec.length = length;
        *format = &format[count..];
        Ok(spec)
    }

    fn sign(&self, negative: bool) -> &'static [u8] {
        if negative {
            b"-"
        } else if self.plus {
            b"+"
        } else if self.space {
            b" "
        } else {
            b""
        }
    }

    unsafe fn signed(&self, args: &mut VaList<'_>) -> i64 {
        unsafe {
            match self.length {
                Length::Char => i64::from(args.next_arg::<c_int>() as i8),
                Length::Short => i64::from(args.next_arg::<c_int>() as i16),
                Length::Wide => args.next_arg::<i64>(),
                _ => i64::from(args.next_arg::<c_int>()),
            }
        }
    }

    unsafe fn unsigned(&self, args: &mut VaList<'_>) -> u64 {
        unsafe {
            match self.length {
                Length::Char => u64::from(args.next_arg::<c_int>() as u8),
                Length::Short => u64::from(args.next_arg::<c_int>() as u16),
                Length::Wide => args.next_arg::<u64>(),
                _ => u64::from(args.next_arg::<u32>()),
            }
        }
    }
}

fn integer(
    output: &mut Output,
    spec: &Spec,
    kind: u8,
    mut value: u64,
    sign: &[u8],
) -> Result<(), Errno> {
    let original = value;
    let base = match kind {
        b'o' => 8,
        b'x' | b'X' | b'p' => 16,
        _ => 10,
    };
    let alphabet = if kind == b'X' {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut digits = [0; 24];
    let mut start = digits.len();
    if value != 0 || spec.precision != Some(0) || kind == b'p' {
        loop {
            start -= 1;
            digits[start] = alphabet[(value % base) as usize];
            value /= base;
            if value == 0 {
                break;
            }
        }
    }
    let body = &digits[start..];
    let mut zeros = spec.precision.unwrap_or(0).saturating_sub(body.len());
    if kind == b'o' && spec.alternate && body.first() != Some(&b'0') {
        zeros = zeros.max(1);
    }
    let prefix = if kind == b'p' || (kind == b'x' && spec.alternate && original != 0) {
        b"0x"
    } else if kind == b'X' && spec.alternate && original != 0 {
        b"0X"
    } else {
        sign
    };
    output.field(spec, prefix, body, zeros, true)
}

fn hex_digits(value: f64, precision: Option<usize>, alternate: bool) -> String {
    let bits = value.to_bits();
    let mut exponent = ((bits >> 52) as i32 - 1023).max(-1022);
    let mut significand = (bits & ((1 << 52) - 1)) | (u64::from(bits >> 52 != 0) << 52);
    if value == 0.0 {
        exponent = 0;
    }
    if let Some(digits) = precision.filter(|&p| p < 13) {
        let discard = 52 - digits * 4;
        let half = 1u64 << (discard - 1);
        let removed = significand & ((half << 1) - 1);
        significand >>= discard;
        if removed > half || (removed == half && significand & 1 != 0) {
            significand += 1;
        }
        significand <<= discard;
    }
    let whole = significand >> 52;
    let fraction = format!("{:013x}", significand & ((1 << 52) - 1));
    let digits = precision.unwrap_or_else(|| fraction.trim_end_matches('0').len());
    let mut text = format!("{whole:x}");
    if digits != 0 || alternate {
        text.push('.');
        text.push_str(&fraction[..digits.min(13)]);
        text.extend(core::iter::repeat_n('0', digits.saturating_sub(13)));
    }
    text.push_str(&format!("p{exponent:+}"));
    text
}

fn trim_fraction(text: &str) -> &str {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text
    }
}

fn float(output: &mut Output, mut spec: Spec, kind: u8, value: f64) -> Result<(), Errno> {
    let precision = spec.precision.unwrap_or(6);
    if precision > 1024 {
        return Err(Errno::EOVERFLOW);
    }
    let lower = kind.to_ascii_lowercase();
    let number = value.abs();
    let mut body = if value.is_nan() {
        String::from("nan")
    } else if value.is_infinite() {
        String::from("inf")
    } else {
        match lower {
            b'f' => {
                let mut text = format!("{number:.precision$}");
                if precision == 0 && spec.alternate {
                    text.push('.');
                }
                text
            }
            b'e' | b'g' => {
                let significant = if lower == b'e' {
                    precision + 1
                } else {
                    precision.max(1)
                };
                let scientific = format!("{:.*e}", significant - 1, number);
                let (mantissa, exponent) = scientific.split_once('e').unwrap();
                let exponent: i32 = exponent.parse().unwrap();
                let trim = lower == b'g' && !spec.alternate;
                if lower == b'g' && exponent >= -4 && exponent < significant as i32 {
                    let places = (significant as i32 - 1 - exponent) as usize;
                    let mut text = format!("{number:.places$}");
                    if trim {
                        text.truncate(trim_fraction(&text).len());
                    } else if places == 0 {
                        text.push('.');
                    }
                    text
                } else {
                    let head = if trim {
                        trim_fraction(mantissa)
                    } else {
                        mantissa
                    };
                    let point = if spec.alternate && !head.contains('.') {
                        "."
                    } else {
                        ""
                    };
                    format!("{head}{point}e{exponent:+03}")
                }
            }
            b'a' => hex_digits(number, spec.precision, spec.alternate),
            _ => unreachable!(),
        }
    };
    if kind.is_ascii_uppercase() {
        body.make_ascii_uppercase();
    }
    let sign = spec.sign(value.is_sign_negative());
    let mut prefix = [0; 3];
    prefix[..sign.len()].copy_from_slice(sign);
    let mut prefix_len = sign.len();
    if lower == b'a' && value.is_finite() {
        prefix[prefix_len..prefix_len + 2].copy_from_slice(if kind == b'a' {
            b"0x"
        } else {
            b"0X"
        });
        prefix_len += 2;
    }
    spec.precision = None;
    output.field(
        &spec,
        &prefix[..prefix_len],
        body.as_bytes(),
        0,
        value.is_finite(),
    )
}

unsafe fn format(
    output: &mut Output,
    mut format: &[u8],
    mut args: VaList<'_>,
) -> Result<(), Errno> {
    while let Some(index) = format.iter().position(|&byte| byte == b'%') {
        output.write(&format[..index])?;
        format = &format[index + 1..];
        let spec = unsafe { Spec::parse(&mut format, &mut args) }?;
        let Some((&kind, rest)) = format.split_first() else {
            return Err(Errno::EINVAL);
        };
        format = rest;
        match kind {
            b'%' => output.write(b"%")?,
            b'd' | b'i' => {
                let value = unsafe { spec.signed(&mut args) };
                integer(
                    output,
                    &spec,
                    kind,
                    value.unsigned_abs(),
                    spec.sign(value < 0),
                )?;
            }
            b'u' | b'o' | b'x' | b'X' => {
                let value = unsafe { spec.unsigned(&mut args) };
                integer(output, &spec, kind, value, b"")?;
            }
            b'p' => {
                let pointer = unsafe { args.next_arg::<*const c_void>() };
                integer(output, &spec, kind, pointer.addr() as u64, b"")?;
            }
            b'c' => {
                let byte = unsafe { args.next_arg::<c_int>() } as u8;
                output.field(&spec, b"", &[byte], 0, false)?;
            }
            b's' => {
                let pointer = unsafe { args.next_arg::<*const c_char>() };
                if pointer.is_null() {
                    let bytes = b"(null)";
                    let length = spec.precision.unwrap_or(bytes.len()).min(bytes.len());
                    output.field(&spec, b"", &bytes[..length], 0, false)?;
                } else {
                    let mut size = 0;
                    let max = spec.precision.unwrap_or(isize::MAX as usize);
                    while size < max && unsafe { pointer.add(size).read() } != 0 {
                        size += 1;
                    }
                    let bytes = unsafe { core::slice::from_raw_parts(pointer.cast(), size) };
                    output.field(&spec, b"", bytes, 0, false)?;
                }
            }
            b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G'
                if !matches!(spec.length, Length::LongDouble) =>
            {
                let value = unsafe { args.next_arg::<f64>() };
                float(output, spec, kind, value)?;
            }
            _ => return Err(Errno::EINVAL),
        }
    }
    output.write(format)
}

fn result(result: Result<(), Errno>, count: usize) -> c_int {
    match result {
        Ok(()) => count as c_int,
        Err(error) => {
            set_errno(error);
            -1
        }
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vsnprintf(
    buffer: *mut c_char,
    size: usize,
    spec: *const c_char,
    args: VaList<'_>,
) -> c_int {
    let capacity = size.saturating_sub(1);
    let mut output = Output {
        destination: Destination::String {
            pointer: buffer.cast(),
            capacity,
        },
        count: 0,
    };
    let status = unsafe { format(&mut output, c_bytes(spec), args) };
    if size != 0 {
        unsafe { buffer.add(output.count.min(capacity)).write(0) };
    }
    result(status, output.count)
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn snprintf(
    buffer: *mut c_char,
    size: usize,
    spec: *const c_char,
    args: ...
) -> c_int {
    unsafe { vsnprintf(buffer, size, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vsprintf(
    buffer: *mut c_char,
    spec: *const c_char,
    args: VaList<'_>,
) -> c_int {
    unsafe { vsnprintf(buffer, usize::MAX, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn sprintf(buffer: *mut c_char, spec: *const c_char, args: ...) -> c_int {
    unsafe { vsprintf(buffer, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vfprintf(file: *mut File, spec: *const c_char, args: VaList<'_>) -> c_int {
    let mut output = Output {
        destination: Destination::Stream(Vec::new()),
        count: 0,
    };
    let status = unsafe { format(&mut output, c_bytes(spec), args) };
    if status.is_err() {
        return result(status, output.count);
    }
    let Destination::Stream(data) = output.destination else {
        unreachable!()
    };
    if unsafe { write_formatted(file, &data) } {
        output.count as c_int
    } else {
        -1
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fprintf(file: *mut File, spec: *const c_char, args: ...) -> c_int {
    unsafe { vfprintf(file, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vprintf(spec: *const c_char, args: VaList<'_>) -> c_int {
    unsafe { vfprintf(stdout, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn printf(spec: *const c_char, args: ...) -> c_int {
    unsafe { vprintf(spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vsscanf(
    text: *const c_char,
    spec: *const c_char,
    mut args: VaList<'_>,
) -> c_int {
    let bytes = unsafe { c_bytes(text) };
    let mut format = unsafe { c_bytes(spec) };
    let mut offset = 0;
    let mut assignments = 0;
    while let Some((&token, rest)) = format.split_first() {
        format = rest;
        if crate::c_std::isspace(token.into()) != 0 {
            while bytes
                .get(offset)
                .is_some_and(|&b| crate::c_std::isspace(b.into()) != 0)
            {
                offset += 1;
            }
            continue;
        }
        if token != b'%' || format.first() == Some(&b'%') {
            if token == b'%' {
                format = &format[1..];
            }
            if bytes.get(offset) != Some(&token) {
                return if offset == bytes.len() && assignments == 0 {
                    -1
                } else {
                    assignments
                };
            }
            offset += 1;
            continue;
        }
        let discard = format.first() == Some(&b'*');
        if discard {
            format = &format[1..];
        }
        let Ok(width) = decimal(&mut format) else {
            return assignments;
        };
        let (length, consumed) = match format {
            [b'h', b'h', ..] => (Length::Char, 2),
            [b'h', ..] => (Length::Short, 1),
            [b'l', b'l', ..] => (Length::Wide, 2),
            [b'l' | b'j' | b'z' | b't', ..] => (Length::Wide, 1),
            _ => (Length::Int, 0),
        };
        let Some((&kind, remaining)) = format[consumed..].split_first() else {
            break;
        };
        format = remaining;
        if !matches!(kind, b'c' | b'n') {
            while bytes
                .get(offset)
                .is_some_and(|&b| crate::c_std::isspace(b.into()) != 0)
            {
                offset += 1;
            }
        }
        let available = bytes.len() - offset;
        if available == 0 && kind != b'n' {
            return if assignments == 0 { -1 } else { assignments };
        }
        let limit = if width == 0 {
            available
        } else {
            width.min(available)
        };
        let field = &bytes[offset..offset + limit];
        match kind {
            b's' | b'c' => {
                let size = if kind == b'c' {
                    let size = width.max(1);
                    if available < size {
                        return if assignments == 0 { -1 } else { assignments };
                    }
                    size
                } else {
                    field
                        .iter()
                        .position(|&b| crate::c_std::isspace(b.into()) != 0)
                        .unwrap_or(limit)
                };
                if !discard {
                    let output = unsafe { args.next_arg::<*mut c_char>() };
                    unsafe { ptr::copy_nonoverlapping(field.as_ptr(), output.cast(), size) };
                    if kind == b's' {
                        unsafe { output.add(size).write(0) };
                    }
                    assignments += 1;
                }
                offset += size;
            }
            b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
                let (value, used, _) = crate::c_std::parse_double(field);
                if used == 0 {
                    return assignments;
                }
                if !discard {
                    if matches!(length, Length::Wide) {
                        unsafe { args.next_arg::<*mut f64>().write(value) };
                    } else {
                        unsafe { args.next_arg::<*mut f32>().write(value as f32) };
                    }
                    assignments += 1;
                }
                offset += used;
            }
            b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'n' => {
                let value = if kind == b'n' {
                    offset as u64
                } else {
                    let base = match kind {
                        b'i' => 0,
                        b'o' => 8,
                        b'x' | b'X' => 16,
                        _ => 10,
                    };
                    let mut scratch = Vec::new();
                    let input = if limit == available {
                        unsafe { text.add(offset) }
                    } else {
                        if scratch.try_reserve(limit + 1).is_err() {
                            set_errno(Errno::ENOMEM);
                            return assignments;
                        }
                        scratch.extend_from_slice(field);
                        scratch.push(0);
                        scratch.as_ptr().cast()
                    };
                    let mut end = ptr::null_mut();
                    let value = if matches!(kind, b'd' | b'i') {
                        unsafe { crate::c_std::strtoll(input, &mut end, base) as u64 }
                    } else {
                        unsafe { crate::c_std::strtoull(input, &mut end, base) }
                    };
                    let took = end.addr() - input.addr();
                    if took == 0 {
                        return assignments;
                    }
                    offset += took;
                    value
                };
                if !discard {
                    let output = unsafe { args.next_arg::<*mut c_void>() };
                    unsafe {
                        match length {
                            Length::Char => output.cast::<u8>().write(value as u8),
                            Length::Short => output.cast::<u16>().write(value as u16),
                            Length::Wide => output.cast::<u64>().write(value),
                            _ => output.cast::<u32>().write(value as u32),
                        }
                    }
                    assignments += c_int::from(kind != b'n');
                }
            }
            _ => return assignments,
        }
    }
    assignments
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn sscanf(text: *const c_char, spec: *const c_char, args: ...) -> c_int {
    unsafe { vsscanf(text, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vfscanf(
    stream: *mut crate::c_stdio::File,
    spec: *const c_char,
    args: VaList<'_>,
) -> c_int {
    if stream.is_null() || spec.is_null() {
        return -1;
    }
    let mut buf = [0u8; 4096];
    let got = unsafe { crate::c_stdio::fgets(buf.as_mut_ptr().cast::<c_char>(), buf.len() as c_int, stream) };
    if got.is_null() {
        return -1;
    }
    unsafe { vsscanf(buf.as_ptr().cast::<c_char>(), spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fscanf(
    stream: *mut crate::c_stdio::File,
    spec: *const c_char,
    args: ...,
) -> c_int {
    unsafe { vfscanf(stream, spec, args) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn vasprintf(
    buffer: *mut *mut c_char,
    spec: *const c_char,
    args: VaList<'_>,
) -> c_int {
    let mut output = Output {
        destination: Destination::Stream(Vec::new()),
        count: 0,
    };
    let status = unsafe { format(&mut output, c_bytes(spec), args) };
    let count = result(status, output.count);
    if count < 0 {
        return -1;
    }
    let Destination::Stream(bytes) = output.destination else {
        unreachable!()
    };
    let allocated = crate::c::malloc(bytes.len() + 1).cast::<c_char>();
    if allocated.is_null() {
        return -1;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast(), allocated, bytes.len());
        allocated.add(bytes.len()).write(0);
        buffer.write(allocated);
    }
    count
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn asprintf(
    buffer: *mut *mut c_char,
    spec: *const c_char,
    args: ...
) -> c_int {
    unsafe { vasprintf(buffer, spec, args) }
}
