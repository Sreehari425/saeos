//! C IPv4 networking boundary. Unsupported families and flags fail explicitly.
#![allow(non_camel_case_types, dead_code, clippy::missing_safety_doc)]
use crate::{
    c::c_result,
    c_fs::Timeval,
    c_types::{FdSet, Timespec},
    errno::{Errno, set_errno},
    raw,
};
use alloc::boxed::Box;
use core::{
    ffi::{c_char, c_int, c_void},
    net::Ipv4Addr,
    ptr,
};
use saeos_c_api_macros::c_api;
#[c_api(header = "sys/socket.h")]
pub type socklen_t = u32;
#[c_api(header = "sys/socket.h")]
pub type sa_family_t = u16;
#[c_api(header = "netinet/in.h")]
pub type in_port_t = u16;
#[c_api(header = "netinet/in.h")]
pub type in_addr_t = u32;
#[c_api(header = "poll.h")]
pub type nfds_t = usize;
#[c_api(header = "sys/socket.h", name = "sockaddr")]
#[repr(C)]
pub struct Sockaddr {
    pub sa_family: sa_family_t,
    pub sa_data: [u8; 14],
}
#[c_api(header = "sys/socket.h", name = "sockaddr_storage")]
#[repr(C)]
pub struct SockaddrStorage {
    pub ss_family: sa_family_t,
    pub __padding: [u8; 118],
    pub __align: u64,
}
#[c_api(header = "netinet/in.h", name = "in_addr")]
#[repr(C)]
pub struct InAddr {
    pub s_addr: in_addr_t,
}
#[c_api(header = "netinet/in.h", name = "sockaddr_in")]
#[repr(C)]
pub struct SockaddrIn {
    pub sin_family: sa_family_t,
    pub sin_port: in_port_t,
    pub sin_addr: InAddr,
    pub sin_zero: [u8; 8],
}
#[c_api(header = "poll.h", name = "pollfd")]
#[repr(C)]
pub struct Pollfd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}
#[c_api(header = "netdb.h", name = "addrinfo")]
#[repr(C)]
pub struct Addrinfo {
    pub ai_flags: c_int,
    pub ai_family: c_int,
    pub ai_socktype: c_int,
    pub ai_protocol: c_int,
    pub ai_addrlen: socklen_t,
    pub ai_addr: *mut Sockaddr,
    pub ai_canonname: *mut c_char,
    pub ai_next: *mut Addrinfo,
}
#[c_api(header = "sys/socket.h")]
pub const AF_UNIX: c_int = 1;
#[c_api(header = "sys/socket.h")]
pub const AF_UNSPEC: c_int = 0;
#[c_api(header = "sys/socket.h")]
pub const PF_UNSPEC: c_int = AF_UNSPEC;
#[c_api(header = "sys/socket.h")]
pub const AF_INET: c_int = 2;
#[c_api(header = "sys/socket.h")]
pub const AF_INET6: c_int = 10;
#[c_api(header = "sys/socket.h")]
pub const SOCK_STREAM: c_int = 1;
#[c_api(header = "sys/socket.h")]
pub const SOCK_DGRAM: c_int = 2;
#[c_api(header = "sys/socket.h")]
pub const SOCK_NONBLOCK: c_int = 2048;
#[c_api(header = "sys/socket.h")]
pub const SOCK_CLOEXEC: c_int = 524288;
#[c_api(header = "sys/socket.h")]
pub const SOL_SOCKET: c_int = 1;
#[c_api(header = "sys/socket.h")]
pub const SO_TYPE: c_int = 3;
#[c_api(header = "sys/socket.h")]
pub const SO_ERROR: c_int = 4;
#[c_api(header = "sys/socket.h")]
pub const SO_REUSEADDR: c_int = 2;
#[c_api(header = "sys/socket.h")]
pub const SO_KEEPALIVE: c_int = 9;
#[c_api(header = "sys/socket.h")]
pub const SOMAXCONN: c_int = 128;
#[c_api(header = "sys/socket.h")]
pub const SHUT_RD: c_int = 0;
#[c_api(header = "sys/socket.h")]
pub const SHUT_WR: c_int = 1;
#[c_api(header = "sys/socket.h")]
pub const SHUT_RDWR: c_int = 2;
#[c_api(header = "sys/socket.h")]
pub const MSG_DONTWAIT: c_int = 64;
#[c_api(header = "sys/socket.h")]
pub const MSG_NOSIGNAL: c_int = 16384;
#[c_api(header = "netinet/in.h")]
pub const IPPROTO_IP: c_int = 0;
#[c_api(header = "netinet/in.h")]
pub const IPPROTO_TCP: c_int = 6;
#[c_api(header = "netinet/in.h")]
pub const IPPROTO_UDP: c_int = 17;
#[c_api(header = "netinet/in.h")]
pub const INADDR_ANY: c_int = 0;
#[c_api(header = "netinet/in.h")]
pub const INADDR_LOOPBACK: c_int = 2130706433;
#[c_api(header = "netinet/tcp.h")]
pub const TCP_NODELAY: c_int = 1;
#[c_api(header = "poll.h")]
pub const POLLIN: c_int = 1;
#[c_api(header = "poll.h")]
pub const POLLOUT: c_int = 4;
#[c_api(header = "poll.h")]
pub const POLLERR: c_int = 8;
#[c_api(header = "poll.h")]
pub const POLLHUP: c_int = 16;
#[c_api(header = "poll.h")]
pub const POLLNVAL: c_int = 32;
#[c_api(header = "netdb.h")]
pub const AI_PASSIVE: c_int = 1;
#[c_api(header = "netdb.h")]
pub const AI_CANONNAME: c_int = 2;
#[c_api(header = "netdb.h")]
pub const AI_NUMERICHOST: c_int = 4;
#[c_api(header = "netdb.h")]
pub const AI_ADDRCONFIG: c_int = 32;
#[c_api(header = "netdb.h")]
pub const AI_NUMERICSERV: c_int = 1024;
#[c_api(header = "netdb.h")]
pub const NI_NUMERICHOST: c_int = 1;
#[c_api(header = "netdb.h")]
pub const NI_NUMERICSERV: c_int = 2;
#[c_api(header = "netdb.h")]
pub const NI_MAXHOST: c_int = 1025;
#[c_api(header = "netdb.h")]
pub const NI_MAXSERV: c_int = 32;
#[c_api(header = "netdb.h")]
pub const EAI_BADFLAGS: c_int = -1;
#[c_api(header = "netdb.h")]
pub const EAI_NONAME: c_int = -2;
#[c_api(header = "netdb.h")]
pub const EAI_AGAIN: c_int = -3;
#[c_api(header = "netdb.h")]
pub const EAI_FAIL: c_int = -4;
#[c_api(header = "netdb.h")]
pub const EAI_FAMILY: c_int = -6;
#[c_api(header = "netdb.h")]
pub const EAI_SOCKTYPE: c_int = -7;
#[c_api(header = "netdb.h")]
pub const EAI_SERVICE: c_int = -8;
#[c_api(header = "netdb.h")]
pub const EAI_MEMORY: c_int = -10;
#[c_api(header = "netdb.h")]
pub const EAI_SYSTEM: c_int = -11;
#[c_api(header = "netdb.h")]
pub const EAI_OVERFLOW: c_int = -12;
#[c_api(header = "arpa/inet.h")]
pub const INET_ADDRSTRLEN: c_int = 16;
#[c_api(header = "sys/ioctl.h")]
pub const FIONBIO: c_int = 21537;
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(41, family as u64, kind as u64, protocol as u64) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn connect(fd: c_int, addr: *const Sockaddr, len: socklen_t) -> c_int {
    c_result(unsafe { raw::syscall3(42, fd as u64, addr as u64, len as u64) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn bind(fd: c_int, addr: *const Sockaddr, len: socklen_t) -> c_int {
    c_result(unsafe { raw::syscall3(49, fd as u64, addr as u64, len as u64) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(50, fd as u64, backlog as u64, 0) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn accept(fd: c_int, addr: *mut Sockaddr, len: *mut socklen_t) -> c_int {
    c_result(unsafe { raw::syscall3(43, fd as u64, addr as u64, len as u64) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(48, fd as u64, how as u64, 0) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn getsockname(fd: c_int, addr: *mut Sockaddr, len: *mut socklen_t) -> c_int {
    c_result(unsafe { raw::syscall3(51, fd as u64, addr as u64, len as u64) }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn getpeername(fd: c_int, addr: *mut Sockaddr, len: *mut socklen_t) -> c_int {
    c_result(unsafe { raw::syscall3(52, fd as u64, addr as u64, len as u64) }) as c_int
}

#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn accept4(
    fd: c_int,
    addr: *mut Sockaddr,
    len: *mut socklen_t,
    flags: c_int,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            288,
            [fd as u64, addr as u64, len as u64, flags as u64, 0, 0],
        )
    }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn setsockopt(
    fd: c_int,
    level: c_int,
    option: c_int,
    value: *const c_void,
    len: socklen_t,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            54,
            [
                fd as u64,
                level as u64,
                option as u64,
                value as u64,
                len as u64,
                0,
            ],
        )
    }) as c_int
}
#[c_api(header = "sys/socket.h")]
pub unsafe extern "C" fn getsockopt(
    fd: c_int,
    level: c_int,
    option: c_int,
    value: *mut c_void,
    len: *mut socklen_t,
) -> c_int {
    c_result(unsafe {
        raw::syscall6(
            55,
            [
                fd as u64,
                level as u64,
                option as u64,
                value as u64,
                len as u64,
                0,
            ],
        )
    }) as c_int
}
#[c_api(header = "poll.h")]
pub unsafe extern "C" fn poll(p: *mut Pollfd, count: nfds_t, timeout: c_int) -> c_int {
    c_result(unsafe { raw::syscall3(raw::nr::POLL, p as u64, count as u64, timeout as u64) })
        as c_int
}
#[c_api(header = "sys/select.h")]
pub unsafe extern "C" fn select(
    n: c_int,
    r: *mut FdSet,
    w: *mut FdSet,
    e: *mut FdSet,
    t: *mut Timeval,
) -> c_int {
    let timeout = if t.is_null() {
        None
    } else {
        let v = unsafe { &*t };
        if v.tv_sec < 0 || !(0..1000000).contains(&v.tv_usec) {
            set_errno(Errno::EINVAL);
            return -1;
        }
        Some(Timespec {
            tv_sec: v.tv_sec,
            tv_nsec: v.tv_usec * 1000,
        })
    };
    unsafe {
        crate::c_process::pselect(
            n,
            r,
            w,
            e,
            timeout.as_ref().map_or(ptr::null(), |v| v),
            ptr::null(),
        )
    }
}
#[c_api(header = "sys/ioctl.h")]
pub unsafe extern "C" fn ioctl(fd: c_int, request: usize, arg: *mut c_void) -> c_int {
    if request == FIONBIO as usize {
        let old = unsafe { crate::c_process::fcntl(fd, 3) };
        if old < 0 {
            return -1;
        }
        let flags = if unsafe { *arg.cast::<c_int>() } != 0 {
            old | 2048
        } else {
            old & !2048
        };
        return unsafe { crate::c_process::fcntl(fd, 4, flags) };
    }
    c_result(raw::ioctl(fd as u32, request as u64, arg as u64)) as c_int
}
#[c_api(header = "arpa/inet.h")]
pub extern "C" fn htons(v: u16) -> u16 {
    v.to_be()
}
#[c_api(header = "arpa/inet.h")]
pub extern "C" fn ntohs(v: u16) -> u16 {
    u16::from_be(v)
}
#[c_api(header = "arpa/inet.h")]
pub extern "C" fn htonl(v: u32) -> u32 {
    v.to_be()
}
#[c_api(header = "arpa/inet.h")]
pub extern "C" fn ntohl(v: u32) -> u32 {
    u32::from_be(v)
}
#[c_api(header = "arpa/inet.h")]
pub unsafe extern "C" fn inet_pton(family: c_int, text: *const c_char, out: *mut c_void) -> c_int {
    if family != AF_INET {
        set_errno(Errno::EAFNOSUPPORT);
        return -1;
    }
    let Ok(s) = core::str::from_utf8(unsafe { crate::c::c_bytes(text) }) else {
        return 0;
    };
    let Ok(ip) = s.parse::<Ipv4Addr>() else {
        return 0;
    };
    unsafe { ptr::copy_nonoverlapping(ip.octets().as_ptr(), out.cast(), 4) };
    1
}
#[c_api(header = "arpa/inet.h")]
pub unsafe extern "C" fn inet_ntop(
    family: c_int,
    addr: *const c_void,
    out: *mut c_char,
    len: socklen_t,
) -> *const c_char {
    if family != AF_INET {
        set_errno(Errno::EAFNOSUPPORT);
        return ptr::null();
    }
    let bytes = unsafe { ptr::read_unaligned(addr.cast::<[u8; 4]>()) };
    let mut text = Text::new();
    let s = text.render(Ipv4Addr::from(bytes));
    if s.len() + 1 > len as usize {
        set_errno(Errno::ENOSPC);
        return ptr::null();
    }
    unsafe {
        ptr::copy_nonoverlapping(s.as_ptr(), out.cast(), s.len());
        out.add(s.len()).write(0)
    };
    out
}
#[c_api(header = "netdb.h")]
pub unsafe extern "C" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const Addrinfo,
    out: *mut *mut Addrinfo,
) -> c_int {
    unsafe { out.write(ptr::null_mut()) };
    if node.is_null() && service.is_null() {
        return EAI_NONAME;
    }
    let (flags, family, kind, proto) = if hints.is_null() {
        (0, 0, 1, 0)
    } else {
        let h = unsafe { &*hints };
        (h.ai_flags, h.ai_family, h.ai_socktype, h.ai_protocol)
    };
    if family != 0 && family != 2 {
        return EAI_FAMILY;
    }
    if kind != 0 && kind != 1 && kind != 2 {
        return EAI_SOCKTYPE;
    }
    if flags & !(AI_PASSIVE | AI_NUMERICHOST | AI_NUMERICSERV | AI_ADDRCONFIG) != 0 {
        return EAI_BADFLAGS;
    }
    let port = if service.is_null() {
        0
    } else {
        let Ok(s) = core::str::from_utf8(unsafe { crate::c::c_bytes(service) }) else {
            return EAI_SERVICE;
        };
        match s.parse::<u16>() {
            Ok(p) => p,
            Err(_) => match s {
                "http" if flags & AI_NUMERICSERV == 0 => 80,
                "https" if flags & AI_NUMERICSERV == 0 => 443,
                _ => return EAI_SERVICE,
            },
        }
    };
    let ip = if node.is_null() {
        if flags & AI_PASSIVE != 0 {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        }
    } else {
        let Ok(s) = core::str::from_utf8(unsafe { crate::c::c_bytes(node) }) else {
            return EAI_NONAME;
        };
        match s.parse::<Ipv4Addr>() {
            Ok(ip) => ip,
            Err(_) => {
                if flags & AI_NUMERICHOST != 0 {
                    return EAI_NONAME;
                }
                match crate::net::resolve_ipv4(s) {
                    Ok(ip) => ip,
                    Err(crate::net::LookupError::Timeout) => return EAI_AGAIN,
                    Err(crate::net::LookupError::Network(Errno::ENOMEM)) => return EAI_MEMORY,
                    Err(_) => return EAI_NONAME,
                }
            }
        }
    };
    let kind = if kind == 0 {
        if proto == 17 { 2 } else { 1 }
    } else {
        kind
    };
    if proto != 0 && proto != if kind == 1 { 6 } else { 17 } {
        return EAI_SOCKTYPE;
    }
    let Ok(addr) = Box::try_new(SockaddrIn {
        sin_family: 2,
        sin_port: port.to_be(),
        sin_addr: InAddr {
            s_addr: u32::from_ne_bytes(ip.octets()),
        },
        sin_zero: [0; 8],
    }) else {
        return EAI_MEMORY;
    };
    let Ok(info) = Box::try_new(Addrinfo {
        ai_flags: flags,
        ai_family: 2,
        ai_socktype: kind,
        ai_protocol: if kind == 1 { 6 } else { 17 },
        ai_addrlen: 16,
        ai_addr: (&*addr as *const SockaddrIn).cast_mut().cast(),
        ai_canonname: ptr::null_mut(),
        ai_next: ptr::null_mut(),
    }) else {
        return EAI_MEMORY;
    };
    let _ = Box::into_raw(addr);
    unsafe { out.write(Box::into_raw(info)) };
    0
}
#[c_api(header = "netdb.h")]
pub unsafe extern "C" fn freeaddrinfo(mut p: *mut Addrinfo) {
    while !p.is_null() {
        let a = unsafe { Box::from_raw(p) };
        unsafe { drop(Box::from_raw(a.ai_addr.cast::<SockaddrIn>())) };
        p = a.ai_next;
    }
}
#[c_api(header = "netdb.h")]
pub extern "C" fn gai_strerror(e: c_int) -> *const c_char {
    match e {
        -2 => c"name not found",
        -3 => c"temporary DNS failure",
        -6 => c"unsupported family",
        _ => c"address lookup failed",
    }
    .as_ptr()
}
#[c_api(header = "netdb.h")]
pub unsafe extern "C" fn getnameinfo(
    addr: *const Sockaddr,
    len: socklen_t,
    host: *mut c_char,
    hostlen: socklen_t,
    serv: *mut c_char,
    servlen: socklen_t,
    flags: c_int,
) -> c_int {
    if flags & !(NI_NUMERICHOST | NI_NUMERICSERV) != 0 {
        return EAI_BADFLAGS;
    }
    if len < 16 || unsafe { (*addr).sa_family } != 2 {
        return EAI_FAMILY;
    }
    let a = unsafe { &*addr.cast::<SockaddrIn>() };
    let mut host_text = Text::new();
    let mut serv_text = Text::new();
    let h = host_text.render(Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes()));
    let s = serv_text.render(u16::from_be(a.sin_port));
    for (p, len, v) in [(host, hostlen, h), (serv, servlen, s)] {
        if !p.is_null() {
            if v.len() + 1 > len as usize {
                return EAI_OVERFLOW;
            }
            unsafe {
                ptr::copy_nonoverlapping(v.as_ptr(), p.cast(), v.len());
                p.add(v.len()).write(0)
            }
        }
    }
    0
}

#[thread_local]
static mut INET_TEXT: [u8; 16] = [0; 16];
#[c_api(header = "arpa/inet.h")]
pub unsafe extern "C" fn inet_ntoa(addr: InAddr) -> *mut c_char {
    let out = (&raw mut INET_TEXT).cast::<c_char>();
    unsafe { inet_ntop(2, (&raw const addr).cast(), out, 16) };
    out
}
#[c_api(header = "netdb.h", name = "hostent")]
#[repr(C)]
pub struct Hostent {
    pub h_name: *mut c_char,
    pub h_aliases: *mut *mut c_char,
    pub h_addrtype: c_int,
    pub h_length: c_int,
    pub h_addr_list: *mut *mut c_char,
}
#[c_api(header = "netdb.h", name = "servent")]
#[repr(C)]
pub struct Servent {
    pub s_name: *mut c_char,
    pub s_aliases: *mut *mut c_char,
    pub s_port: c_int,
    pub s_proto: *mut c_char,
}
#[thread_local]
static mut H_ERROR: c_int = 0;
#[thread_local]
static mut H_NAME: [u8; 256] = [0; 256];
#[thread_local]
static mut H_ADDR: [u8; 4] = [0; 4];
#[thread_local]
static mut H_ADDRS: [*mut c_char; 2] = [ptr::null_mut(); 2];
#[thread_local]
static mut H_ALIASES: [*mut c_char; 1] = [ptr::null_mut(); 1];
#[thread_local]
static mut HOST: Hostent = Hostent {
    h_name: ptr::null_mut(),
    h_aliases: ptr::null_mut(),
    h_addrtype: 2,
    h_length: 4,
    h_addr_list: ptr::null_mut(),
};
#[thread_local]
static mut SERVICE: Servent = Servent {
    s_name: ptr::null_mut(),
    s_aliases: ptr::null_mut(),
    s_port: 0,
    s_proto: ptr::null_mut(),
};
#[c_api(header = "netdb.h")]
pub extern "C" fn __h_errno_location() -> *mut c_int {
    &raw mut H_ERROR
}
#[c_api(header = "netdb.h")]
pub unsafe extern "C" fn gethostbyname(name: *const c_char) -> *mut Hostent {
    let bytes = unsafe { crate::c::c_bytes(name) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return ptr::null_mut();
    };
    if bytes.len() > 255 {
        return ptr::null_mut();
    }
    let ip = match crate::net::resolve_ipv4(text) {
        Ok(ip) => ip,
        Err(_) => {
            unsafe { H_ERROR = 1 };
            return ptr::null_mut();
        }
    };
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), (&raw mut H_NAME).cast(), bytes.len());
        (&raw mut H_NAME).cast::<u8>().add(bytes.len()).write(0);
        H_ADDR = ip.octets();
        H_ADDRS = [(&raw mut H_ADDR).cast(), ptr::null_mut()];
        HOST = Hostent {
            h_name: (&raw mut H_NAME).cast(),
            h_aliases: (&raw mut H_ALIASES).cast(),
            h_addrtype: 2,
            h_length: 4,
            h_addr_list: (&raw mut H_ADDRS).cast(),
        };
        H_ERROR = 0;
    }
    &raw mut HOST
}
#[c_api(header = "netdb.h")]
pub unsafe extern "C" fn getservbyname(name: *const c_char, proto: *const c_char) -> *mut Servent {
    let n = unsafe { crate::c::c_bytes(name) };
    let port = match n {
        b"http" => 80u16,
        b"https" => 443u16,
        _ => return ptr::null_mut(),
    };
    if !proto.is_null() && unsafe { crate::c::c_bytes(proto) } != b"tcp" {
        return ptr::null_mut();
    }
    unsafe {
        SERVICE = Servent {
            s_name: if port == 80 { c"http" } else { c"https" }
                .as_ptr()
                .cast_mut(),
            s_aliases: (&raw mut H_ALIASES).cast(),
            s_port: port.to_be() as c_int,
            s_proto: c"tcp".as_ptr().cast_mut(),
        }
    }
    &raw mut SERVICE
}

// All supported numeric representations fit in 16 bytes (including IPv4).
struct Text {
    bytes: [u8; 16],
    len: usize,
}
impl Text {
    fn new() -> Self {
        Self {
            bytes: [0; 16],
            len: 0,
        }
    }
    fn render(&mut self, value: impl core::fmt::Display) -> &[u8] {
        use core::fmt::Write;
        write!(self, "{value}").expect("numeric address fits");
        &self.bytes[..self.len]
    }
}
impl core::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        let target = self.bytes.get_mut(self.len..end).ok_or(core::fmt::Error)?;
        target.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
