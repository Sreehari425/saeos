//! Userspace crypto and deadline-aware OS randomness. No implicit kernel fallback.
#![no_std]
extern crate alloc;
use libsaeos::io::File;
use libsaeos::{Errno, Result, time};
pub use saeos_crypto::*;
pub mod kernel;

pub struct OsRandom(File);

impl OsRandom {
    pub fn open() -> Result<Self> {
        let file = File::open("/dev/urandom")?;
        libsaeos::descriptor::set_close_on_exec(file.fd(), true)?;
        Ok(Self(file))
    }

    pub fn fill(&mut self, mut buffer: &mut [u8], deadline: u64) -> Result<()> {
        while !buffer.is_empty() {
            match self.0.read(buffer) {
                Ok(0) => return Err(Errno::EIO),
                Ok(count) => buffer = &mut buffer[count..],
                Err(Errno::EAGAIN | Errno::EINTR) => {
                    let now = time::now();
                    if now >= deadline {
                        return Err(Errno::ETIMEDOUT);
                    }
                    time::sleep_until(deadline.min(now + 10_000_000));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
