//! Polled xHCI driver for a directly attached USB boot keyboard.

mod controller;
mod protocol;
mod ring;

use alloc::vec::Vec;

use crate::drivers::pci::device::PciDevice;
use crate::fs::physical_tty::{self, Backend};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use crate::scheduler;
use crate::sync::SpinMutex;
use crate::task::ExitStatus;
use crate::time;

use controller::Controller;

type Result<T> = core::result::Result<T, &'static str>;

static DEVICES: SpinMutex<Vec<PciDevice>> = SpinMutex::new(Vec::new());

pub fn matches(device: &PciDevice) -> bool {
    (device.class, device.subclass, device.prog_if) == (0x0c, 0x03, 0x30)
}

pub fn probe(device: &PciDevice) -> Result<()> {
    DEVICES.lock().push(device.clone());
    Ok(())
}

pub fn start() {
    if !DEVICES.lock().is_empty() {
        scheduler::spawn_kernel_task(worker, "usb-keyboard");
    }
}

fn worker() -> ! {
    let devices = core::mem::take(&mut *DEVICES.lock());
    for device in &devices {
        match run(device) {
            Ok(()) => break,
            Err(error) => crate::kinfo!("xhci: {}: {}", device.address, error),
        }
    }
    drop(devices);
    scheduler::exit_current(ExitStatus(0));
}

fn run(device: &PciDevice) -> Result<()> {
    let mut controller = Controller::new(device)?;
    let port = controller.find_keyboard()?;
    crate::kinfo!("xhci: USB keyboard ready on root port {}", port);
    let mut keys = protocol::Keys::default();
    controller.read_keyboard(port, |report| {
        keys.report(report, |byte| {
            physical_tty::push_input(Backend::Display, byte)
        });
    })?;
    crate::kinfo!("xhci: USB keyboard disconnected from root port {}", port);
    Ok(())
}

fn dma(length: usize) -> Result<DmaBuffer> {
    DmaBuffer::new(length, DmaConstraints::BELOW_4G).map_err(|_| "DMA allocation failed")
}

fn deadline(ms: u64) -> u64 {
    time::ticks().saturating_add(ms)
}

fn wait(ms: u64, mut ready: impl FnMut() -> bool) -> bool {
    let until = deadline(ms);
    loop {
        if ready() {
            return true;
        }
        if time::ticks() >= until {
            return false;
        }
        scheduler::sleep_ms(1);
    }
}
