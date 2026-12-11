//! Verified, deadline-aware OpenSSL client connections over SAEOS TCP.
#![no_std]
extern crate alloc;
use alloc::{
    ffi::CString,
    string::{String, ToString},
};
use core::{
    ffi::{c_char, c_int, c_void},
    ptr::NonNull,
};
use libsaeos::{net::TcpStream, raw, time};
unsafe extern "C" {
    fn saeos_tls_new(
        fd: c_int,
        host: *const c_char,
        is_ip: c_int,
        ca: *const c_char,
    ) -> *mut c_void;
    fn saeos_tls_handshake(ssl: *mut c_void) -> c_int;
    fn saeos_tls_read(ssl: *mut c_void, p: *mut c_void, len: c_int) -> c_int;
    fn saeos_tls_write(ssl: *mut c_void, p: *const c_void, len: c_int) -> c_int;
    fn saeos_tls_shutdown(ssl: *mut c_void) -> c_int;
    fn saeos_tls_free(ssl: *mut c_void);
    fn saeos_tls_error(out: *mut c_char, len: usize);
}
fn error() -> String {
    let mut out = [0u8; 256];
    unsafe { saeos_tls_error(out.as_mut_ptr().cast(), out.len()) };
    let n = out.iter().position(|b| *b == 0).unwrap_or(out.len());
    String::from_utf8_lossy(&out[..n]).into_owned()
}
pub struct Stream {
    ssl: NonNull<c_void>,
    socket: TcpStream,
}
impl Stream {
    pub fn connect(socket: TcpStream, host: &str, ca: &str, deadline: u64) -> Result<Self, String> {
        time::realtime().map_err(|_| String::from("HTTPS requires a wall clock"))?;
        let host_c = CString::new(host).map_err(|_| String::from("invalid TLS host"))?;
        let ca = CString::new(ca).map_err(|_| String::from("invalid CA file path"))?;
        let ssl = NonNull::new(unsafe {
            saeos_tls_new(
                socket.fd() as c_int,
                host_c.as_ptr(),
                host.parse::<core::net::Ipv4Addr>().is_ok().into(),
                ca.as_ptr(),
            )
        })
        .ok_or_else(error)?;
        let mut stream = Self { ssl, socket };
        loop {
            let r = unsafe { saeos_tls_handshake(stream.ssl.as_ptr()) };
            if r > 0 {
                return Ok(stream);
            }
            stream.retry(r, deadline)?;
        }
    }
    fn retry(&mut self, result: c_int, deadline: u64) -> Result<(), String> {
        if !matches!(result, -2 | -3) {
            return Err(error());
        }
        let now = time::now();
        if now >= deadline {
            return Err("TLS request timed out".to_string());
        }
        #[repr(C)]
        struct Poll {
            fd: c_int,
            events: i16,
            revents: i16,
        }
        let mut p = Poll {
            fd: self.socket.fd() as c_int,
            events: if result == -2 { 1 } else { 4 },
            revents: 0,
        };
        let ms = (deadline - now).div_ceil(1_000_000).min(i32::MAX as u64);
        let r = unsafe { raw::syscall3(raw::nr::POLL, &raw mut p as u64, 1, ms) };
        if r == 0 {
            return Err("TLS request timed out".to_string());
        }
        if r < 0 && r != -4 {
            return Err("TLS socket polling failed".to_string());
        }
        Ok(())
    }
    /// Send close_notify without requiring the peer to close a framed response.
    pub fn shutdown_until(&mut self, deadline: u64) -> Result<(), String> {
        loop {
            let r = unsafe { saeos_tls_shutdown(self.ssl.as_ptr()) };
            if r > 0 {
                return Ok(());
            }
            self.retry(r, deadline)?;
        }
    }
    pub fn read_until(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, String> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if time::now() >= deadline {
                return Err("TLS request timed out".to_string());
            }
            let r = unsafe {
                saeos_tls_read(
                    self.ssl.as_ptr(),
                    out.as_mut_ptr().cast(),
                    out.len().min(i32::MAX as usize) as c_int,
                )
            };
            if r >= 0 {
                return Ok(r as usize);
            }
            self.retry(r, deadline)?;
        }
    }
    pub fn write_all_until(&mut self, mut bytes: &[u8], deadline: u64) -> Result<(), String> {
        while !bytes.is_empty() {
            if time::now() >= deadline {
                return Err("TLS request timed out".to_string());
            }
            let r = unsafe {
                saeos_tls_write(
                    self.ssl.as_ptr(),
                    bytes.as_ptr().cast(),
                    bytes.len().min(i32::MAX as usize) as c_int,
                )
            };
            if r > 0 {
                bytes = &bytes[r as usize..]
            } else {
                self.retry(r, deadline)?
            }
        }
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { saeos_tls_free(self.ssl.as_ptr()) }
    }
}
