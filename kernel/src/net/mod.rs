//! One IPv4 interface with a polling NIC worker.

pub mod config;
pub mod dhcp;
pub mod socket;
pub mod stack;
pub mod tcp;
mod tcp_wire;
pub mod wire;

/// A single Ethernet adapter owned by the network worker after boot.
#[cfg(not(host_model))]
pub trait EthernetDevice: Send {
    fn mac(&self) -> wire::Mac;
    fn link_up(&self) -> bool;

    /// Try to receive one frame with its FCS stripped. Return `None` when
    /// no frame is ready, or `Some(0)` after consuming a discarded frame.
    fn receive(&mut self, out: &mut [u8; wire::MAX_FRAME]) -> Option<usize>;

    /// Copy a frame for transmission, including padding/FCS as required by
    /// the adapter. Return `false` if the frame must be retried. Never block.
    fn transmit(&mut self, frame: &[u8]) -> bool;
}

#[cfg(not(host_model))]
mod runtime {
    use super::EthernetDevice;
    use super::config::{Mode, Settings};
    use super::socket::{Kind, Socket};
    use super::stack::Stack;
    use super::tcp::{Socket as Stream, Tcp};
    use super::wire::MAX_FRAME;
    use crate::fs::errno::{Errno, FsResult};
    use crate::sync::IrqSpinMutex;
    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::net::SocketAddrV4;

    static DEVICE: IrqSpinMutex<Option<Box<dyn EthernetDevice>>> = IrqSpinMutex::new(None);
    static STACK: IrqSpinMutex<Option<Stack>> = IrqSpinMutex::new(None);
    const NS_PER_MS: u64 = 1_000_000;
    const POLL_MS: u64 = 10;

    fn now() -> u64 {
        crate::time::now_ns() / NS_PER_MS
    }

    /// Called by NIC probes during PCI discovery. Initialization runs only
    /// while networking is enabled and the adapter slot is empty.
    pub fn attach<D: EthernetDevice + 'static>(
        initialize: impl FnOnce() -> Result<D, &'static str>,
    ) -> Result<(), &'static str> {
        if !matches!(Settings::parse(&crate::cmdline::params()), Ok(settings) if settings.mode != Mode::Off)
            || DEVICE.lock().is_some()
        {
            return Ok(());
        }
        let device = initialize()?;
        *DEVICE.lock() = Some(Box::new(device));
        Ok(())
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
        let xid = crate::random::word().map_or_else(
            |_| u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ crate::time::now_ns() as u32,
            |value| value as u32,
        );
        let mut stack = Stack::new(mac, settings, xid, now());
        stack.link_up = link;
        *STACK.lock() = Some(stack);
        crate::scheduler::spawn_kernel_task(run, "net");
    }

    fn run() -> ! {
        // Probe runs only during boot. The worker owns the adapter thereafter
        // and releases the stack lock between frames.
        let mut device = DEVICE.lock().take().expect("network worker requires a NIC");
        let mut buffer = [0; MAX_FRAME];
        loop {
            let time = now();
            let generation = readiness_generation();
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
                    stack.receive(buffer.get(..length).unwrap_or_default(), time);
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
            if generation != readiness_generation() {
                crate::scheduler::wake_io();
            }
            crate::scheduler::sleep_ms(POLL_MS);
        }
    }

    fn readiness_generation() -> u64 {
        STACK
            .lock()
            .as_ref()
            .map_or(0, |stack| stack.tcp.readiness_generation())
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

    pub fn with_tcp<T>(
        operation: impl FnOnce(&mut Tcp, Option<super::config::Config>, u64) -> FsResult<T>,
    ) -> FsResult<T> {
        let mut state = STACK.lock();
        let stack = state.as_mut().ok_or(Errno::ENODEV)?;
        let config = stack.config();
        let generation = stack.tcp.readiness_generation();
        let result = operation(&mut stack.tcp, config, now());
        let changed = generation != stack.tcp.readiness_generation();
        drop(state);
        if changed {
            crate::scheduler::wake_io();
        }
        result
    }

    pub fn tcp_write(socket: &Stream, bytes: &[u8]) -> FsResult<usize> {
        with_tcp(|tcp, _, _| tcp.write(socket, bytes))
    }

    pub fn status() -> Vec<u8> {
        STACK.lock().as_ref().map_or_else(
            || b"link unavailable\n".to_vec(),
            |stack| stack.status().into_bytes(),
        )
    }
}

#[cfg(not(host_model))]
pub use runtime::{attach, bind, open, send, start, status, tcp_write, with_tcp};
