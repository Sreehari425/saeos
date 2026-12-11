//! C-locale character and string operations, numeric conversions, and exit hooks.

#![allow(clippy::missing_safety_doc)]

use crate::c::{c_bytes, malloc};
use crate::c_types::{intmax_t, uintmax_t};
use crate::errno::{Errno, set_errno};
use crate::sync::Mutex;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_longlong, c_uint, c_ulong, c_ulonglong, c_void};
use core::ptr;
use saeos_c_api_macros::c_api;

fn test_ascii(value: c_int, predicate: fn(u8) -> bool) -> c_int {
    u8::try_from(value).is_ok_and(predicate).into()
}

#[c_api(header = "ctype.h")]
pub extern "C" fn isalnum(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_alphanumeric())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isalpha(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_alphabetic())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isblank(value: c_int) -> c_int {
    test_ascii(value, |b| matches!(b, b' ' | b'\t'))
}
#[c_api(header = "ctype.h")]
pub extern "C" fn iscntrl(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_control())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isdigit(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_digit())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isgraph(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_graphic())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn islower(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_lowercase())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isprint(value: c_int) -> c_int {
    test_ascii(value, |b| b == b' ' || b.is_ascii_graphic())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn ispunct(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_punctuation())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isspace(value: c_int) -> c_int {
    test_ascii(value, |b| matches!(b, b' ' | b'\t'..=b'\r'))
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isupper(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_uppercase())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isxdigit(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii_hexdigit())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn isascii(value: c_int) -> c_int {
    test_ascii(value, |b| b.is_ascii())
}

#[c_api(header = "ctype.h")]
pub extern "C" fn tolower(value: c_int) -> c_int {
    u8::try_from(value).map_or(value, |b| b.to_ascii_lowercase().into())
}
#[c_api(header = "ctype.h")]
pub extern "C" fn toupper(value: c_int) -> c_int {
    u8::try_from(value).map_or(value, |b| b.to_ascii_uppercase().into())
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strnlen(text: *const c_char, limit: usize) -> usize {
    (0..limit)
        .find(|&index| unsafe { text.add(index).read() == 0 })
        .unwrap_or(limit)
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strncmp(left: *const c_char, right: *const c_char, limit: usize) -> c_int {
    unsafe { compare(left, right, limit, false) }
}

#[c_api(header = "strings.h")]
pub unsafe extern "C" fn strncasecmp(
    left: *const c_char,
    right: *const c_char,
    limit: usize,
) -> c_int {
    unsafe { compare(left, right, limit, true) }
}

#[c_api(header = "strings.h")]
pub unsafe extern "C" fn strcasecmp(left: *const c_char, right: *const c_char) -> c_int {
    unsafe { strncasecmp(left, right, usize::MAX) }
}

unsafe fn compare(left: *const c_char, right: *const c_char, limit: usize, fold: bool) -> c_int {
    for index in 0..limit {
        let (mut a, mut b) =
            unsafe { (left.add(index).read() as u8, right.add(index).read() as u8) };
        if fold {
            a = a.to_ascii_lowercase();
            b = b.to_ascii_lowercase();
        }
        if a != b || a == 0 {
            return c_int::from(a) - c_int::from(b);
        }
    }
    0
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strchr(text: *const c_char, character: c_int) -> *mut c_char {
    let bytes = unsafe { c_bytes(text) };
    if character as u8 == 0 {
        return unsafe { text.add(bytes.len()).cast_mut() };
    }
    bytes
        .iter()
        .position(|&b| b == character as u8)
        .map_or(ptr::null_mut(), |i| unsafe { text.add(i).cast_mut() })
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strrchr(text: *const c_char, character: c_int) -> *mut c_char {
    let bytes = unsafe { c_bytes(text) };
    if character as u8 == 0 {
        return unsafe { text.add(bytes.len()).cast_mut() };
    }
    bytes
        .iter()
        .rposition(|&b| b == character as u8)
        .map_or(ptr::null_mut(), |i| unsafe { text.add(i).cast_mut() })
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strstr(text: *const c_char, needle: *const c_char) -> *mut c_char {
    let (bytes, needle) = unsafe { (c_bytes(text), c_bytes(needle)) };
    if needle.is_empty() {
        return text.cast_mut();
    }
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .map_or(ptr::null_mut(), |i| unsafe { text.add(i).cast_mut() })
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn memchr(
    data: *const c_void,
    character: c_int,
    length: usize,
) -> *mut c_void {
    let bytes = data.cast::<u8>();
    (0..length)
        .find(|&i| unsafe { bytes.add(i).read() == character as u8 })
        .map_or(ptr::null_mut(), |i| unsafe {
            bytes.add(i).cast_mut().cast()
        })
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strdup(text: *const c_char) -> *mut c_char {
    unsafe { strndup(text, usize::MAX) }
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strndup(text: *const c_char, limit: usize) -> *mut c_char {
    let size = unsafe { strnlen(text, limit) };
    let output = malloc(size + 1).cast::<c_char>();
    if !output.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(text, output, size);
            output.add(size).write(0);
        }
    }
    output
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn stpcpy(output: *mut c_char, text: *const c_char) -> *mut c_char {
    let size = unsafe { c_bytes(text) }.len();
    unsafe {
        ptr::copy_nonoverlapping(text, output, size + 1);
        output.add(size)
    }
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strncpy(
    output: *mut c_char,
    text: *const c_char,
    count: usize,
) -> *mut c_char {
    let size = unsafe { strnlen(text, count) };
    unsafe {
        ptr::copy_nonoverlapping(text, output, size);
        output.add(size).write_bytes(0, count - size);
    }
    output
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strcat(output: *mut c_char, text: *const c_char) -> *mut c_char {
    let end = unsafe { c_bytes(output) }.len();
    unsafe { stpcpy(output.add(end), text) };
    output
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strspn(text: *const c_char, accept: *const c_char) -> usize {
    let (text, accept) = unsafe { (c_bytes(text), c_bytes(accept)) };
    text.iter().take_while(|byte| accept.contains(byte)).count()
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strcspn(text: *const c_char, reject: *const c_char) -> usize {
    let (text, reject) = unsafe { (c_bytes(text), c_bytes(reject)) };
    text.iter()
        .take_while(|byte| !reject.contains(byte))
        .count()
}

unsafe fn number(
    input: *const c_char,
    end: *mut *mut c_char,
    mut base: c_int,
    signed: bool,
) -> (u64, bool) {
    let bytes = unsafe { c_bytes(input) };
    if !end.is_null() {
        unsafe { end.write(input.cast_mut()) };
    }
    if base != 0 && !(2..=36).contains(&base) {
        set_errno(Errno::EINVAL);
        return (0, false);
    }
    let mut index = bytes
        .iter()
        .take_while(|&&byte| isspace(byte.into()) != 0)
        .count();
    let negative = bytes.get(index) == Some(&b'-');
    if matches!(bytes.get(index), Some(b'+' | b'-')) {
        index += 1;
    }
    if matches!(base, 0 | 16)
        && matches!(bytes.get(index..), Some([b'0', b'x' | b'X', digit, ..]) if digit.is_ascii_hexdigit())
    {
        index += 2;
        base = 16;
    }
    if base == 0 {
        base = if bytes.get(index) == Some(&b'0') {
            8
        } else {
            10
        };
    }
    let begin = index;
    let mut value = 0u64;
    let max = if signed {
        i64::MAX as u64 + u64::from(negative)
    } else {
        u64::MAX
    };
    let mut overflow = false;
    while let Some(digit) = bytes
        .get(index)
        .and_then(|&b| (b as char).to_digit(base as u32))
    {
        match value
            .checked_mul(base as u64)
            .and_then(|v| v.checked_add(digit.into()))
        {
            Some(next) if next <= max => value = next,
            _ => overflow = true,
        }
        index += 1;
    }
    if begin != index && !end.is_null() {
        unsafe { end.write(input.add(index).cast_mut()) };
    }
    if overflow {
        set_errno(Errno::ERANGE);
        (max, signed && negative)
    } else {
        (value, negative)
    }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn strtol(text: *const c_char, end: *mut *mut c_char, base: c_int) -> c_long {
    unsafe { strtoll(text, end, base) as c_long }
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn strtoll(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> c_longlong {
    let (value, negative) = unsafe { number(text, end, base, true) };
    (if negative {
        value.wrapping_neg()
    } else {
        value
    }) as c_longlong
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn strtoul(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> c_ulong {
    unsafe { strtoull(text, end, base) as c_ulong }
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn strtoull(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> c_ulonglong {
    let (value, negative) = unsafe { number(text, end, base, false) };
    (if negative {
        value.wrapping_neg()
    } else {
        value
    }) as c_ulonglong
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn atoi(text: *const c_char) -> c_int {
    unsafe { strtol(text, ptr::null_mut(), 10) as c_int }
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn atol(text: *const c_char) -> c_long {
    unsafe { strtol(text, ptr::null_mut(), 10) }
}
#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn atoll(text: *const c_char) -> c_longlong {
    unsafe { strtoll(text, ptr::null_mut(), 10) }
}

#[thread_local]
static mut ERROR_TEXT: [u8; 96] = [0; 96];

#[c_api(header = "string.h")]
pub extern "C" fn strerror(error: c_int) -> *mut c_char {
    let message = Errno(error).description().as_bytes();
    let buffer = (&raw mut ERROR_TEXT).cast::<u8>();
    unsafe {
        ptr::copy_nonoverlapping(message.as_ptr(), buffer, message.len());
        buffer.add(message.len()).write(0);
    }
    buffer.cast()
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn perror(prefix: *const c_char) {
    let message = strerror(crate::errno::errno().0);
    let stream = unsafe { crate::c_stdio::stderr };
    if !prefix.is_null() && unsafe { prefix.read() } != 0 {
        unsafe { crate::c_stdio::fputs(prefix, stream) };
        unsafe { crate::c_stdio::fputs(c": ".as_ptr(), stream) };
    }
    unsafe { crate::c_stdio::fputs(message, stream) };
    unsafe { crate::c_stdio::fputc(b'\n'.into(), stream) };
}

type ExitHandler = extern "C" fn();
static EXIT_HANDLERS: Mutex<Vec<ExitHandler>> = Mutex::new(Vec::new());

#[c_api(header = "stdlib.h")]
pub extern "C" fn atexit(handler: extern "C" fn()) -> c_int {
    let mut list = EXIT_HANDLERS.lock();
    if list.try_reserve(1).is_err() {
        return -1;
    }
    list.push(handler);
    0
}

pub(crate) fn run_exit_handlers() {
    loop {
        let handler = EXIT_HANDLERS.lock().pop();
        match handler {
            Some(handler) => handler(),
            None => return,
        }
    }
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn abort() -> ! {
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}

#[c_api(header = "inttypes.h")]
pub unsafe extern "C" fn strtoimax(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> intmax_t {
    unsafe { strtoll(text, end, base) as intmax_t }
}

#[c_api(header = "inttypes.h")]
pub unsafe extern "C" fn strtoumax(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> uintmax_t {
    unsafe { strtoull(text, end, base) as uintmax_t }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn strtod(text: *const c_char, end: *mut *mut c_char) -> f64 {
    let bytes = unsafe { c_bytes(text) };
    let start = bytes
        .iter()
        .take_while(|&&byte| isspace(byte.into()) != 0)
        .count();
    let mut cursor = start + usize::from(matches!(bytes.get(start), Some(b'-' | b'+')));
    let whole = cursor;
    while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
        cursor += 1;
    }
    let mut digits = cursor - whole;
    if bytes.get(cursor) == Some(&b'.') {
        cursor += 1;
        let fraction = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        digits += cursor - fraction;
    }
    if digits == 0 {
        if !end.is_null() {
            unsafe { end.write(text.cast_mut()) };
        }
        return 0.0;
    }
    if matches!(bytes.get(cursor), Some(b'e' | b'E')) {
        let mut exponent = cursor + 1;
        if matches!(bytes.get(exponent), Some(b'-' | b'+')) {
            exponent += 1;
        }
        let begin = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent != begin {
            cursor = exponent;
        }
    }
    if !end.is_null() {
        unsafe { end.write(text.add(cursor).cast_mut()) };
    }
    let number = core::str::from_utf8(&bytes[start..cursor])
        .unwrap()
        .parse::<f64>()
        .unwrap();
    if number.is_infinite() {
        set_errno(Errno::ERANGE);
    }
    number
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn atof(text: *const c_char) -> f64 {
    unsafe { strtod(text, ptr::null_mut()) }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn qsort(
    buffer: *mut c_void,
    count: usize,
    size: usize,
    compare: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
) {
    if size == 0 || count < 2 {
        return;
    }
    let item = |index: usize| unsafe { buffer.cast::<u8>().add(index * size) };
    let sift = |mut root: usize, end: usize| {
        while root < end / 2 {
            let mut child = root * 2 + 1;
            if child + 1 < end && unsafe { compare(item(child).cast(), item(child + 1).cast()) } < 0
            {
                child += 1;
            }
            if unsafe { compare(item(root).cast(), item(child).cast()) } >= 0 {
                break;
            }
            unsafe { ptr::swap_nonoverlapping(item(root), item(child), size) };
            root = child;
        }
    };
    for start in (0..count / 2).rev() {
        sift(start, count);
    }
    for end in (1..count).rev() {
        unsafe { ptr::swap_nonoverlapping(item(0), item(end), size) };
        sift(0, end);
    }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn bsearch(
    key: *const c_void,
    array: *const c_void,
    count: usize,
    size: usize,
    compare: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
) -> *mut c_void {
    let (mut start, mut end) = (0, count);
    while start < end {
        let index = start + (end - start) / 2;
        let element = unsafe { array.cast::<u8>().add(index * size).cast::<c_void>() };
        match unsafe { compare(key, element) }.cmp(&0) {
            core::cmp::Ordering::Equal => return element.cast_mut(),
            core::cmp::Ordering::Less => end = index,
            core::cmp::Ordering::Greater => start = index + 1,
        }
    }
    ptr::null_mut()
}

#[c_api(header = "assert.h")]
pub unsafe extern "C" fn __saeos_assert_fail(
    expression: *const c_char,
    file: *const c_char,
    line: c_uint,
    function: *const c_char,
) -> ! {
    unsafe {
        crate::c_printf::fprintf(
            crate::c_stdio::stderr,
            c"%s:%u: %s: assertion '%s' failed\n".as_ptr(),
            file,
            line,
            function,
            expression,
        );
    }
    abort()
}

#[c_api(header = "locale.h")]
pub unsafe extern "C" fn setlocale(category: c_int, locale: *const c_char) -> *mut c_char {
    if (0..=6).contains(&category)
        && (locale.is_null() || matches!(unsafe { c_bytes(locale) }, b"" | b"C" | b"POSIX"))
    {
        c"C".as_ptr().cast_mut()
    } else {
        ptr::null_mut()
    }
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strcoll(left: *const c_char, right: *const c_char) -> c_int {
    unsafe { crate::c::strcmp(left, right) }
}

#[c_api(header = "stdlib.h")]
pub extern "C" fn abs(value: c_int) -> c_int {
    value.wrapping_abs()
}
#[c_api(header = "stdlib.h")]
pub extern "C" fn labs(value: c_long) -> c_long {
    value.wrapping_abs()
}
#[c_api(header = "stdlib.h")]
pub extern "C" fn llabs(value: c_longlong) -> c_longlong {
    value.wrapping_abs()
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strpbrk(text: *const c_char, accept: *const c_char) -> *mut c_char {
    let offset = unsafe { strcspn(text, accept) };
    let found = unsafe { text.add(offset) };
    if unsafe { found.read() } == 0 {
        ptr::null_mut()
    } else {
        found.cast_mut()
    }
}

// C permits changing the global environ pointer itself. Take the current
// entries from it before replacing the array owned by putenv.
#[repr(transparent)]
struct EnvPointer(*mut c_char);
unsafe impl Send for EnvPointer {}
static ENV_ARRAY: Mutex<Vec<EnvPointer>> = Mutex::new(Vec::new());

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn putenv(entry: *mut c_char) -> c_int {
    let bytes = unsafe { c_bytes(entry) };
    let separator = bytes.iter().position(|&b| b == b'=');
    let name = &bytes[..separator.unwrap_or(bytes.len())];
    if name.is_empty() {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let mut array = ENV_ARRAY.lock();
    let mut next = Vec::new();
    let mut cursor = unsafe { crate::c::environ };
    if !cursor.is_null() {
        loop {
            let current = unsafe { cursor.read() };
            if current.is_null() {
                break;
            }
            let current_bytes = unsafe { c_bytes(current) };
            if !current_bytes.starts_with(name) || current_bytes.get(name.len()) != Some(&b'=') {
                if next.try_reserve(1).is_err() {
                    set_errno(Errno::ENOMEM);
                    return -1;
                }
                next.push(EnvPointer(current));
            }
            cursor = unsafe { cursor.add(1) };
        }
    }
    if next.try_reserve(2).is_err() {
        set_errno(Errno::ENOMEM);
        return -1;
    }
    if separator.is_some() {
        next.push(EnvPointer(entry));
    }
    next.push(EnvPointer(ptr::null_mut()));
    // The vector owns the pointer array. The environment strings belong to
    // startup or the callers of putenv.
    unsafe { crate::c::environ = next.as_mut_ptr().cast() };
    *array = next;
    0
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn mkstemp(template: *mut c_char) -> c_int {
    use crate::c::{close, open_mode, read};
    const LETTERS: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    let length = unsafe { c_bytes(template) }.len();
    if length < 6 || !unsafe { c_bytes(template) }.ends_with(b"XXXXXX") {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let random = unsafe { open_mode(c"/dev/urandom".as_ptr(), 0, 0) };
    if random < 0 {
        return -1;
    }
    let name = unsafe { template.add(length - 6) }.cast::<u8>();
    let mut result = -1;
    for _ in 0..128 {
        let mut entropy = [0u8; 6];
        let got = unsafe { read(random, entropy.as_mut_ptr().cast(), entropy.len()) };
        if got != entropy.len() as crate::c_types::ssize_t {
            if got >= 0 {
                set_errno(Errno::EIO);
            }
            break;
        }
        for (index, value) in entropy.into_iter().enumerate() {
            unsafe { name.add(index).write(LETTERS[usize::from(value & 63)]) };
        }
        result = unsafe { open_mode(template, 0o302, 0o600) };
        if result >= 0 || crate::errno::errno() != Errno::EEXIST {
            break;
        }
    }
    let error = crate::errno::errno();
    close(random);
    if result < 0 {
        set_errno(error);
    }
    result
}

#[c_api(header = "string.h")]
pub unsafe extern "C" fn strncat(
    destination: *mut c_char,
    source: *const c_char,
    limit: usize,
) -> *mut c_char {
    let offset = unsafe { crate::c::strlen(destination) };
    let count = unsafe { strnlen(source, limit) };
    unsafe {
        ptr::copy_nonoverlapping(source, destination.add(offset), count);
        destination.add(offset + count).write(0)
    };
    destination
}
