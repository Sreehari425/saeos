//! Kernel random bytes. The generator and its entropy sources have separate
//! locks and no device operation runs while the generator lock is held.

mod drbg;
#[cfg(all(test, host_model))]
mod tests;

use crate::fs::errno::{Errno, FsResult};
use drbg::Drbg;

const ENTROPY: usize = 32;
const INITIAL: usize = ENTROPY + 16;
const MAX_REQUEST: usize = 4096;
const SOFT_BYTES: usize = 1024 * 1024;
const SOFT_NS: u64 = 60_000_000_000;
const HARD_BYTES: usize = 64 * 1024 * 1024;
const HARD_CALLS: u32 = 1 << 20;

pub(crate) use saeos_crypto::wipe;

#[cfg(not(host_model))]
use saeos_crypto::Secret;

struct Generator {
    state: Option<Drbg>,
    available: bool,
    seeded_at: u64,
    bytes: usize,
    calls: u32,
}

impl Generator {
    const fn new() -> Self {
        Self {
            state: None,
            available: false,
            seeded_at: 0,
            bytes: 0,
            calls: 0,
        }
    }

    fn needed(&self, now: u64) -> usize {
        if self.state.is_none() {
            INITIAL
        } else if self.bytes >= SOFT_BYTES
            || self.calls >= HARD_CALLS
            || now.saturating_sub(self.seeded_at) >= SOFT_NS
        {
            ENTROPY
        } else {
            0
        }
    }

    fn provide(&mut self, seed: &[u8], now: u64) {
        if let Some(state) = self.state.as_mut() {
            assert_eq!(seed.len(), ENTROPY);
            state.reseed(seed);
        } else {
            assert_eq!(seed.len(), INITIAL);
            self.state = Some(Drbg::new(seed));
        }
        self.seeded_at = now;
        self.bytes = 0;
        self.calls = 0;
    }

    fn ready(&self) -> FsResult<()> {
        if self.state.is_some() && self.bytes < HARD_BYTES && self.calls < HARD_CALLS {
            Ok(())
        } else {
            Err(self.unavailable())
        }
    }

    fn unavailable(&self) -> Errno {
        if self.available {
            Errno::EAGAIN
        } else {
            Errno::ENODEV
        }
    }

    fn fill(&mut self, output: &mut [u8]) -> FsResult<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        self.ready()?;
        let count = output.len().min(MAX_REQUEST).min(HARD_BYTES - self.bytes);
        self.state
            .as_mut()
            .expect("ready generator")
            .generate(&mut output[..count]);
        self.bytes += count;
        self.calls += 1;
        Ok(count)
    }
}

#[cfg(not(host_model))]
mod runtime {
    use super::{Generator, INITIAL, Secret, wipe};
    use crate::arch::x86_64::cpu;
    use crate::fs::errno::FsResult;
    use crate::sync::IrqSpinMutex;

    static GENERATOR: IrqSpinMutex<Generator> = IrqSpinMutex::new(Generator::new());

    fn now() -> u64 {
        crate::time::now_ns()
    }

    fn cpu_fill(buf: &mut [u8]) -> bool {
        buf.chunks_mut(8).all(|chunk| {
            let Some(word) = (0..10).find_map(|_| cpu::rdrand64()) else {
                return false;
            };
            let word = Secret::new(word.to_le_bytes());
            chunk.copy_from_slice(&word.as_bytes()[..chunk.len()]);
            true
        })
    }

    fn virtio_available() -> bool {
        #[cfg(feature = "virtio-rng")]
        {
            crate::drivers::virtio_rng::available()
        }
        #[cfg(not(feature = "virtio-rng"))]
        {
            false
        }
    }

    fn virtio_poll(output: &mut [u8]) -> usize {
        #[cfg(feature = "virtio-rng")]
        {
            crate::drivers::virtio_rng::poll(output)
        }
        #[cfg(not(feature = "virtio-rng"))]
        {
            let _ = output;
            0
        }
    }

    pub fn start() {
        let cpu_available = cpu::has_rdrand();
        let available = cpu_available || virtio_available();
        GENERATOR.lock().available = available;
        if cpu_available {
            let mut seed = Secret::new([0; INITIAL]);
            if cpu_fill(seed.as_mut_bytes()) {
                GENERATOR.lock().provide(seed.as_bytes(), now());
            }
        }
        if available {
            crate::scheduler::spawn_kernel_task(worker, "entropy");
        }
    }

    fn worker() -> ! {
        let cpu_available = cpu::has_rdrand();
        let mut seed = Secret::new([0; INITIAL]);
        let mut filled = 0;
        let mut collecting_virtio = false;
        loop {
            let needed = GENERATOR.lock().needed(now());
            if needed == 0 {
                crate::scheduler::sleep_ms(100);
                continue;
            }
            if !collecting_virtio && cpu_available && cpu_fill(&mut seed.as_mut_bytes()[..needed]) {
                GENERATOR.lock().provide(&seed.as_bytes()[..needed], now());
                wipe(seed.as_mut_bytes());
                continue;
            }
            collecting_virtio = virtio_available();
            filled += virtio_poll(&mut seed.as_mut_bytes()[filled..needed]);
            if filled == needed {
                GENERATOR.lock().provide(&seed.as_bytes()[..needed], now());
                wipe(seed.as_mut_bytes());
                filled = 0;
                collecting_virtio = false;
            }
            if !virtio_available() {
                GENERATOR.lock().available = cpu_available;
                wipe(seed.as_mut_bytes());
                filled = 0;
                collecting_virtio = false;
            }
            crate::scheduler::sleep_ms(10);
        }
    }

    #[cfg(any(feature = "net", feature = "boot-test"))]
    pub fn ready() -> FsResult<()> {
        GENERATOR.lock().ready()
    }

    pub fn fill(output: &mut [u8]) -> FsResult<usize> {
        GENERATOR.lock().fill(output)
    }

    #[cfg(feature = "net")]
    pub fn word() -> FsResult<u64> {
        let mut bytes = Secret::new([0; 8]);
        let mut generator = GENERATOR.lock();
        // A kernel word is all-or-error, including at the reseed boundary.
        if super::HARD_BYTES - generator.bytes < bytes.as_bytes().len() {
            return Err(generator.unavailable());
        }
        generator.fill(bytes.as_mut_bytes())?;
        Ok(u64::from_le_bytes(*bytes.as_bytes()))
    }
}

#[cfg(not(host_model))]
pub use runtime::*;

#[cfg(host_model)]
pub fn fill(output: &mut [u8]) -> FsResult<usize> {
    use crate::fs::lock::Mutex;
    static STATE: Mutex<Generator> = Mutex::new(Generator::new());
    let mut generator = STATE.lock();
    if generator.state.is_none() {
        generator.provide(&[0x5a; INITIAL], 0);
    }
    generator.fill(output)
}
