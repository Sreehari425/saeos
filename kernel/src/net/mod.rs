//! One IPv4 interface with a polling NIC worker.

pub mod config;
pub mod dhcp;
pub mod socket;
pub mod stack;
pub mod wire;

#[cfg(not(host_model))]
mod runtime {
    use super::config::{Mode, Settings};
    use super::socket::{Kind, Socket};
    use super::stack::Stack;
    use super::wire::MAX_FRAME;
    use crate::drivers::e1000::Device;
    use crate::fs::errno::{Errno, FsResult};
    use crate::sync::IrqSpinMutex;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::net::SocketAddrV4;

    static DEVICE: IrqSpinMutex<Option<Device>> = IrqSpinMutex::new(None);
    static STACK: IrqSpinMutex<Option<Stack>> = IrqSpinMutex::new(None);
    const NS_PER_MS: u64 = 1_000_000;
    const POLL_MS: u64 = 10;

    fn now() -> u64 {
        crate::time::now_ns() / NS_PER_MS
    }

    pub fn present() -> bool {
        DEVICE.lock().is_some()
    }

    pub fn install(device: Device) {
        *DEVICE.lock() = Some(device);
    }

    pub fn start() {
        let settings = match Settings::parse(&crate::cmdline::params()) {
            Ok(settings) => settings,
            Err(reason) => {
                crate::kwarn!("net: {reason}");
                return;
            }
        };
        if settings.mode == Mode::Off {
            return;
        }
        let Some((mac, link)) = DEVICE
            .lock()
            .as_ref()
            .map(|device| (device.mac(), device.link_up()))
        else {
            return;
        };
        // DHCP transactions need a per-client identifier even on CPUs without RDRAND.
        let xid = crate::arch::x86_64::cpu::rdrand64().map_or_else(
            || u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ crate::time::now_ns() as u32,
            |value| value as u32,
        );
        let mut stack = Stack::new(mac, settings, xid, now());
        stack.link_up = link;
        *STACK.lock() = Some(stack);
        crate::scheduler::spawn_kernel_task(run, "net");
    }

    fn run() -> ! {
        // Probe runs only during boot. The worker owns the live DMA rings
        // thereafter and releases the stack lock between frames.
        let mut device = DEVICE.lock().take().expect("network worker requires a NIC");
        let mut buffer = [0; MAX_FRAME];
        loop {
            let time = now();
            {
                let mut state = STACK.lock();
                let stack = state
                    .as_mut()
                    .expect("network worker requires an interface");
                stack.link_up = device.link_up();
                stack.poll(time);
            }
            for _ in 0..32 {
                let Some(length) = device.receive(&mut buffer) else {
                    break;
                };
                if let Some(stack) = STACK.lock().as_mut() {
                    stack.receive(&buffer[..length], time);
                }
            }
            if let Some(stack) = STACK.lock().as_mut() {
                stack.poll(time);
            }
            for _ in 0..32 {
                let mut state = STACK.lock();
                let Some(stack) = state.as_mut() else { break };
                let Some(frame) = stack.front() else { break };
                if !device.transmit(frame) {
                    break;
                }
                stack.sent();
            }
            crate::scheduler::sleep_ms(POLL_MS);
        }
    }

    pub fn open(kind: Kind) -> FsResult<Arc<Socket>> {
        STACK
            .lock()
            .as_mut()
            .ok_or(Errno::ENODEV)?
            .sockets
            .open(kind)
    }

    pub fn bind(socket: &Arc<Socket>, address: SocketAddrV4) -> FsResult<()> {
        STACK
            .lock()
            .as_mut()
            .ok_or(Errno::ENODEV)?
            .bind(socket, address)
    }

    pub fn send(socket: &Arc<Socket>, destination: SocketAddrV4, payload: &[u8]) -> FsResult<()> {
        STACK
            .lock()
            .as_mut()
            .ok_or(Errno::ENODEV)?
            .send(socket, destination, payload, now())
    }

    pub fn status() -> Vec<u8> {
        STACK.lock().as_ref().map_or_else(
            || b"link unavailable\n".to_vec(),
            |stack| stack.status().into_bytes(),
        )
    }
}

#[cfg(not(host_model))]
pub use runtime::{bind, install, open, present, send, start, status};
