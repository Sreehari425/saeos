//! Wide-string primitives used by the private C++ runtime.

#![allow(clippy::missing_safety_doc, non_camel_case_types)]

use core::ffi::c_int;
use core::{ptr, slice};
use saeos_c_api_macros::c_api;

type wchar_t = i32;

unsafe fn string<'a>(input: *const wchar_t) -> &'a [wchar_t] {
    let mut length = 0;
    while unsafe { input.add(length).read() } != 0 {
        length += 1;
    }
    unsafe { slice::from_raw_parts(input, length) }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcslen(input: *const wchar_t) -> usize {
    unsafe { string(input) }.len()
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcscat(dest: *mut wchar_t, src: *const wchar_t) -> *mut wchar_t {
    let offset = unsafe { wcslen(dest) };
    let count = unsafe { wcslen(src) } + 1;
    unsafe { ptr::copy_nonoverlapping(src, dest.add(offset), count) };
    dest
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcschr(input: *const wchar_t, needle: wchar_t) -> *mut wchar_t {
    let text = unsafe { string(input) };
    if needle == 0 {
        return unsafe { input.add(text.len()).cast_mut() };
    }
    text.iter()
        .position(|&c| c == needle)
        .map_or(ptr::null_mut(), |i| unsafe { input.add(i).cast_mut() })
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsrchr(input: *const wchar_t, needle: wchar_t) -> *mut wchar_t {
    let text = unsafe { string(input) };
    if needle == 0 {
        return unsafe { input.add(text.len()).cast_mut() };
    }
    text.iter()
        .rposition(|&c| c == needle)
        .map_or(ptr::null_mut(), |i| unsafe { input.add(i).cast_mut() })
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcspbrk(input: *const wchar_t, accept: *const wchar_t) -> *mut wchar_t {
    let (text, accept) = unsafe { (string(input), string(accept)) };
    text.iter()
        .position(|c| accept.contains(c))
        .map_or(ptr::null_mut(), |i| unsafe { input.add(i).cast_mut() })
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsstr(input: *const wchar_t, needle: *const wchar_t) -> *mut wchar_t {
    let (text, needle) = unsafe { (string(input), string(needle)) };
    if needle.is_empty() {
        return input.cast_mut();
    }
    text.windows(needle.len())
        .position(|part| part == needle)
        .map_or(ptr::null_mut(), |i| unsafe { input.add(i).cast_mut() })
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wmemchr(
    input: *const wchar_t,
    needle: wchar_t,
    count: usize,
) -> *mut wchar_t {
    if count == 0 {
        return ptr::null_mut();
    }
    unsafe { slice::from_raw_parts(input, count) }
        .iter()
        .position(|&c| c == needle)
        .map_or(ptr::null_mut(), |i| unsafe { input.add(i).cast_mut() })
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wmemcmp(a: *const wchar_t, b: *const wchar_t, count: usize) -> c_int {
    if count == 0 {
        return 0;
    }
    unsafe { slice::from_raw_parts(a, count).cmp(slice::from_raw_parts(b, count)) as c_int }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wmemcpy(
    dst: *mut wchar_t,
    src: *const wchar_t,
    count: usize,
) -> *mut wchar_t {
    if count != 0 {
        unsafe { ptr::copy_nonoverlapping(src, dst, count) };
    }
    dst
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wmemmove(
    dst: *mut wchar_t,
    src: *const wchar_t,
    count: usize,
) -> *mut wchar_t {
    if count != 0 {
        unsafe { ptr::copy(src, dst, count) };
    }
    dst
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wmemset(dst: *mut wchar_t, value: wchar_t, count: usize) -> *mut wchar_t {
    for i in 0..count {
        unsafe { dst.add(i).write(value) };
    }
    dst
}

type wint_t = u32;
type wctype_t = u32;

#[c_api(header = "wctype.h")]
pub extern "C" fn iswalnum(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isalnum(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswalpha(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isalpha(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswblank(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isblank(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswcntrl(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::iscntrl(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswdigit(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isdigit(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswgraph(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isgraph(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswlower(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::islower(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswprint(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isprint(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswpunct(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::ispunct(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswspace(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isspace(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswupper(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isupper(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswxdigit(ch: wint_t) -> c_int {
    c_int::try_from(ch).map_or(0, |value| crate::c_std::isxdigit(value))
}

#[c_api(header = "wctype.h")]
pub extern "C" fn towlower(ch: wint_t) -> wint_t {
    c_int::try_from(ch).map_or(ch, |value| crate::c_std::tolower(value) as wint_t)
}

#[c_api(header = "wctype.h")]
pub extern "C" fn towupper(ch: wint_t) -> wint_t {
    c_int::try_from(ch).map_or(ch, |value| crate::c_std::toupper(value) as wint_t)
}

const CLASSES: &[(&[u8], extern "C" fn(wint_t) -> c_int)] = &[
    (b"alnum", iswalnum),
    (b"alpha", iswalpha),
    (b"blank", iswblank),
    (b"cntrl", iswcntrl),
    (b"digit", iswdigit),
    (b"graph", iswgraph),
    (b"lower", iswlower),
    (b"print", iswprint),
    (b"punct", iswpunct),
    (b"space", iswspace),
    (b"upper", iswupper),
    (b"xdigit", iswxdigit),
];

#[c_api(header = "wctype.h")]
pub unsafe extern "C" fn wctype(name: *const core::ffi::c_char) -> wctype_t {
    let name = unsafe { crate::c::c_bytes(name) };
    CLASSES
        .iter()
        .position(|&(symbol, _)| symbol == name)
        .map_or(0, |i| i as u32 + 1)
}

#[c_api(header = "wctype.h")]
pub extern "C" fn iswctype(ch: wint_t, class: wctype_t) -> c_int {
    CLASSES
        .get(class.wrapping_sub(1) as usize)
        .map_or(0, |&(_, test)| test(ch))
}

use crate::errno::{Errno, set_errno};
use core::ffi::c_char;

#[c_api(header = "wchar.h", name = "mbstate_t", typedef)]
#[repr(C)]
pub struct MbState {
    pub accumulator: u32,
    pub remaining: u32,
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn mbsinit(state: *const MbState) -> c_int {
    i32::from(state.is_null() || unsafe { (*state).remaining == 0 })
}

#[c_api(header = "wchar.h")]
pub extern "C" fn btowc(byte: c_int) -> wint_t {
    if (0..=127).contains(&byte) {
        byte as wint_t
    } else {
        wint_t::MAX
    }
}

#[c_api(header = "wchar.h")]
pub extern "C" fn wctob(ch: wint_t) -> c_int {
    if ch <= 127 { ch as c_int } else { -1 }
}

#[thread_local]
static mut MULTIBYTE: MbState = MbState {
    accumulator: 0,
    remaining: 0,
};

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn mbrtowc(
    output: *mut wchar_t,
    input: *const c_char,
    count: usize,
    state: *mut MbState,
) -> usize {
    let state = unsafe {
        &mut *if state.is_null() {
            ptr::addr_of_mut!(MULTIBYTE)
        } else {
            state
        }
    };
    let invalid = |state: &mut MbState| {
        state.remaining = 0;
        state.accumulator = 0;
        set_errno(Errno::EILSEQ);
        usize::MAX
    };
    if input.is_null() {
        return if state.remaining == 0 {
            0
        } else {
            invalid(state)
        };
    }
    for i in 0..count {
        let byte = unsafe { input.add(i).read() } as u8;
        if state.remaining == 0 {
            state.accumulator = u32::from(byte);
            if !byte.is_ascii() {
                if !crate::c_std::utf8_locale() {
                    return invalid(state);
                }
                state.remaining = match byte {
                    0xc2..=0xdf => 1,
                    0xe0..=0xef => 2,
                    0xf0..=0xf4 => 3,
                    _ => return invalid(state),
                };
                continue;
            }
        } else {
            // Reject impossible prefixes immediately, even when the caller
            // supplied only the first two bytes of a longer sequence.
            let valid = match state.accumulator {
                0xe0 => 0xa0..=0xbf,
                0xed => 0x80..=0x9f,
                0xf0 => 0x90..=0xbf,
                0xf4 => 0x80..=0x8f,
                _ => 0x80..=0xbf,
            };
            if !valid.contains(&byte) {
                return invalid(state);
            }
            state.accumulator = state.accumulator << 8 | u32::from(byte);
            state.remaining -= 1;
            if state.remaining != 0 {
                continue;
            }
        }
        let bytes = state.accumulator.to_be_bytes();
        let start = (state.accumulator.leading_zeros() / 8).min(3) as usize;
        let Ok(text) = core::str::from_utf8(&bytes[start..]) else {
            return invalid(state);
        };
        let ch = text.chars().next().unwrap();
        state.accumulator = 0;
        if !output.is_null() {
            unsafe { output.write(ch as i32) };
        }
        return if ch == '\0' { 0 } else { i + 1 };
    }
    usize::MAX - 1
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn mbrlen(input: *const c_char, count: usize, state: *mut MbState) -> usize {
    unsafe { mbrtowc(ptr::null_mut(), input, count, state) }
}

#[c_api(header = "stdlib.h")]
pub unsafe extern "C" fn mbtowc(output: *mut wchar_t, input: *const c_char, count: usize) -> c_int {
    let mut state = MbState {
        accumulator: 0,
        remaining: 0,
    };
    let n = unsafe { mbrtowc(output, input, count, &mut state) };
    c_int::try_from(n).unwrap_or(-1)
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcrtomb(output: *mut c_char, ch: wchar_t, _state: *mut MbState) -> usize {
    if output.is_null() {
        return 1;
    }
    let Some(ch) =
        char::from_u32(ch as u32).filter(|ch| ch.is_ascii() || crate::c_std::utf8_locale())
    else {
        set_errno(Errno::EILSEQ);
        return usize::MAX;
    };
    let mut buf = [0; 4];
    let text = ch.encode_utf8(&mut buf);
    unsafe { ptr::copy_nonoverlapping(text.as_ptr().cast(), output, text.len()) };
    text.len()
}

#[c_api(header = "uchar.h")]
pub unsafe extern "C" fn mbrtoc32(
    output: *mut u32,
    input: *const c_char,
    count: usize,
    state: *mut MbState,
) -> usize {
    unsafe { mbrtowc(output.cast(), input, count, state) }
}

#[c_api(header = "uchar.h")]
pub unsafe extern "C" fn c32rtomb(output: *mut c_char, ch: u32, state: *mut MbState) -> usize {
    unsafe { wcrtomb(output, ch as i32, state) }
}

#[c_api(header = "wchar.h")]
pub extern "C" fn wcwidth(ch: wchar_t) -> c_int {
    use unicode_width::UnicodeWidthChar;
    if ch == 0 {
        return 0;
    }
    char::from_u32(ch as u32)
        .filter(|ch| ch.is_ascii() || crate::c_std::utf8_locale())
        .and_then(|ch| ch.width())
        .map_or(-1, |n| n as i32)
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcswidth(text: *const wchar_t, count: usize) -> c_int {
    let mut width = 0i32;
    for i in 0..count {
        let ch = unsafe { text.add(i).read() };
        if ch == 0 {
            break;
        }
        let n = wcwidth(ch);
        if n < 0 {
            return -1;
        }
        let Some(next) = width.checked_add(n) else {
            return -1;
        };
        width = next;
    }
    width
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn mbsnrtowcs(
    output: *mut wchar_t,
    input: *mut *const c_char,
    available: usize,
    capacity: usize,
    state: *mut MbState,
) -> usize {
    let mut pos = unsafe { input.read() };
    let mut n = 0;
    let mut remaining = available;
    while remaining > 0 && (output.is_null() || n < capacity) {
        let dest = if output.is_null() {
            ptr::null_mut()
        } else {
            unsafe { output.add(n) }
        };
        let bytes = unsafe { mbrtowc(dest, pos, remaining, state) };
        if bytes == usize::MAX {
            return usize::MAX;
        }
        pos = if bytes == 0 {
            ptr::null()
        } else {
            unsafe { pos.add(bytes.min(remaining)) }
        };
        if !output.is_null() {
            unsafe { input.write(pos) };
        }
        if bytes == 0 || bytes == usize::MAX - 1 {
            break;
        }
        remaining -= bytes;
        n += 1;
    }
    n
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn mbsrtowcs(
    output: *mut wchar_t,
    input: *mut *const c_char,
    capacity: usize,
    state: *mut MbState,
) -> usize {
    unsafe { mbsnrtowcs(output, input, usize::MAX, capacity, state) }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsnrtombs(
    output: *mut c_char,
    input: *mut *const wchar_t,
    available: usize,
    capacity: usize,
    state: *mut MbState,
) -> usize {
    let start = unsafe { input.read() };
    let mut n = 0;
    for i in 0..available {
        if !output.is_null() && n == capacity {
            break;
        }
        let ch = unsafe { start.add(i).read() };
        let mut buf = [0; 4];
        let bytes = unsafe { wcrtomb(buf.as_mut_ptr(), ch, state) };
        if bytes == usize::MAX {
            return usize::MAX;
        }
        if !output.is_null() {
            if bytes > capacity - n {
                break;
            }
            unsafe {
                ptr::copy_nonoverlapping(buf.as_ptr(), output.add(n), bytes);
                input.write(if ch == 0 {
                    ptr::null()
                } else {
                    start.add(i + 1)
                });
            }
        }
        if ch == 0 {
            break;
        }
        n += bytes;
    }
    n
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcscoll(a: *const wchar_t, b: *const wchar_t) -> c_int {
    unsafe { string(a).cmp(string(b)) as c_int }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsxfrm(dst: *mut wchar_t, source: *const wchar_t, size: usize) -> usize {
    let length = unsafe { wcslen(source) };
    if length < size {
        unsafe { ptr::copy_nonoverlapping(source, dst, length + 1) };
    }
    length
}

// Wide stdio is limited to the C locale: each wide character is one byte.
const WEOF: wint_t = wint_t::MAX;

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn fgetwc(stream: *mut crate::c_stdio::File) -> wint_t {
    match unsafe { crate::c_stdio::fgetc(stream) } {
        value if value < 0 => WEOF,
        value => value as wint_t,
    }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn getwc(stream: *mut crate::c_stdio::File) -> wint_t {
    unsafe { fgetwc(stream) }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn ungetwc(ch: wint_t, stream: *mut crate::c_stdio::File) -> wint_t {
    if ch == WEOF || ch > 255 {
        return WEOF;
    }
    match unsafe { crate::c_stdio::ungetc(ch as c_int, stream) } {
        value if value < 0 => WEOF,
        value => value as wint_t,
    }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn fputwc(ch: wchar_t, stream: *mut crate::c_stdio::File) -> wint_t {
    if !(0..=255).contains(&ch) {
        return WEOF;
    }
    match unsafe { crate::c_stdio::fputc(ch, stream) } {
        value if value < 0 => WEOF,
        value => value as wint_t,
    }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn putwc(ch: wchar_t, stream: *mut crate::c_stdio::File) -> wint_t {
    unsafe { fputwc(ch, stream) }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcscmp(a: *const wchar_t, b: *const wchar_t) -> c_int {
    unsafe { string(a).cmp(string(b)) as c_int }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcscpy(dst: *mut wchar_t, src: *const wchar_t) -> *mut wchar_t {
    unsafe { wmemcpy(dst, src, wcslen(src) + 1) }
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsncpy(
    dst: *mut wchar_t,
    src: *const wchar_t,
    count: usize,
) -> *mut wchar_t {
    for i in 0..count {
        let ch = unsafe { src.add(i).read() };
        unsafe { dst.add(i).write(ch) };
        if ch == 0 {
            unsafe { ptr::write_bytes(dst.add(i + 1), 0, count - i - 1) };
            break;
        }
    }
    dst
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsncat(
    dst: *mut wchar_t,
    src: *const wchar_t,
    count: usize,
) -> *mut wchar_t {
    let end = unsafe { dst.add(wcslen(dst)) };
    let mut i = 0;
    while i < count {
        let ch = unsafe { src.add(i).read() };
        if ch == 0 {
            break;
        }
        unsafe { end.add(i).write(ch) };
        i += 1;
    }
    unsafe { end.add(i).write(0) };
    dst
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsdup(src: *const wchar_t) -> *mut wchar_t {
    let bytes = (unsafe { wcslen(src) } + 1) * size_of::<wchar_t>();
    let dst = crate::c::malloc(bytes).cast::<wchar_t>();
    if !dst.is_null() {
        unsafe { wcscpy(dst, src) };
    }
    dst
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcsncasecmp(a: *const wchar_t, b: *const wchar_t, count: usize) -> c_int {
    for i in 0..count {
        let x = towlower(unsafe { a.add(i).read() } as u32);
        let y = towlower(unsafe { b.add(i).read() } as u32);
        if x != y || x == 0 {
            return x.cmp(&y) as c_int;
        }
    }
    0
}

#[c_api(header = "wchar.h")]
pub unsafe extern "C" fn wcscasecmp(a: *const wchar_t, b: *const wchar_t) -> c_int {
    unsafe { wcsncasecmp(a, b, usize::MAX) }
}
