//! Polled xHCI driver for directly attached USB boot HID devices.

mod controller;
mod protocol;
mod quirks;
mod ring;

use alloc::vec::Vec;

use crate::drivers::pci::device::PciDevice;
#[cfg(feature = "usb-keyboard")]
use crate::fs::physical_tty::{self, Backend};
use crate::mm::dma::{DmaBuffer, DmaConstraints};
use crate::scheduler;
use crate::sync::IrqSpinMutex;
use crate::task::ExitStatus;
use crate::time;

use controller::Controller;

type Result<T> = core::result::Result<T, &'static str>;

static DEVICES: IrqSpinMutex<Vec<PciDevice>> = IrqSpinMutex::new(Vec::new());

pub fn matches(device: &PciDevice) -> bool {
    (device.class, device.subclass, device.prog_if) == (0x0c, 0x03, 0x30)
}

pub fn probe(device: &PciDevice) -> Result<()> {
    DEVICES.lock().push(device.clone());
    Ok(())
}

pub fn start() {
    let count = DEVICES.lock().len();
    for _ in 0..count {
        scheduler::spawn_kernel_task(worker, "usb-hid");
    }
}

fn worker() -> ! {
    let device = DEVICES.lock().pop().expect("xHCI worker has a controller");
    if let Err(error) = Controller::new(&device).and_then(|mut controller| controller.run()) {
        crate::kinfo!("xhci: {}: {}", device.address, error);
    }
    drop(device);
    scheduler::exit_current(ExitStatus(0));
}

enum Input {
    #[cfg(feature = "usb-keyboard")]
    Keyboard(protocol::Keys),
    #[cfg(feature = "usb-mouse")]
    Mouse(crate::drivers::mouse::Input),
}

impl Input {
    fn new(kind: protocol::Kind) -> Option<Self> {
        match kind {
            #[cfg(feature = "usb-keyboard")]
            protocol::Kind::Keyboard => Some(Self::Keyboard(protocol::Keys::default())),
            #[cfg(feature = "usb-mouse")]
            protocol::Kind::Mouse => Some(Self::Mouse(crate::drivers::mouse::Input::new())),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    fn report(&mut self, report: &[u8]) {
        match self {
            #[cfg(feature = "usb-keyboard")]
            Self::Keyboard(keys) => {
                let modes = physical_tty::active_vt_key_modes();
                keys.report_at(report, time::ticks(), modes, |bytes| {
                    physical_tty::push_input_slice(Backend::Display(0), bytes);
                });
            }
            #[cfg(feature = "usb-mouse")]
            Self::Mouse(mouse) => {
                if let Some(motion) = crate::drivers::mouse_packet::usb(report) {
                    mouse.report(motion);
                }
            }
        }
    }

    fn tick(&mut self, now_ms: u64) {
        match self {
            #[cfg(feature = "usb-keyboard")]
            Self::Keyboard(keys) => {
                let modes = physical_tty::active_vt_key_modes();
                keys.tick(now_ms, modes, |bytes| {
                    physical_tty::push_input_slice(Backend::Display(0), bytes);
                });
            }
            #[cfg(feature = "usb-mouse")]
            Self::Mouse(_) => {
                let _ = now_ms;
            }
        }
    }
}

fn dma(device: crate::drivers::pci::config::Address, length: usize) -> Result<DmaBuffer> {
    DmaBuffer::new_for_device(device, length, DmaConstraints::BELOW_4G)
        .map_err(|_| "DMA allocation failed")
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
