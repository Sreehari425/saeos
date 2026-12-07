//! Legacy mouse input. COM2 is opt-in and independent of the COM1 console.

use super::mouse_packet::{Microsoft, Motion, Ps2};
use crate::arch::x86_64::cpu::{inb, outb};
use crate::scheduler;
use crate::sync::IrqSpinMutex;
use core::sync::atomic::{AtomicUsize, Ordering};

const STATUS: u16 = 0x64;
const DATA: u16 = 0x60;
const OUTPUT_FULL: u8 = 1;
const INPUT_FULL: u8 = 2;
const AUX_DATA: u8 = 0x20;
const BAD_DATA: u8 = 0xc0;
const COM2: u16 = 0x2f8;

// Polling and the keyboard IRQ share the same 8042 output buffer.
static I8042: IrqSpinMutex<()> = IrqSpinMutex::new(());

fn read_8042() -> Option<(u8, u8)> {
    let status = unsafe { inb(STATUS) };
    (status & OUTPUT_FULL != 0).then(|| (status, unsafe { inb(DATA) }))
}

#[cfg(feature = "keyboard")]
pub fn keyboard_irq() {
    // Leave AUX bytes in the buffer for the polling task.
    let _controller = I8042.lock();
    let status = unsafe { inb(STATUS) };
    if status & (OUTPUT_FULL | AUX_DATA) == OUTPUT_FULL {
        let byte = unsafe { inb(DATA) };
        if status & BAD_DATA == 0 {
            super::keyboard::handle_scancode(byte);
        }
    }
}

fn write_8042(port: u16, byte: u8) -> Option<()> {
    for _ in 0..10_000 {
        if unsafe { inb(STATUS) } & INPUT_FULL == 0 {
            unsafe { outb(port, byte) };
            return Some(());
        }
    }
    None
}

fn response(aux: bool) -> Option<u8> {
    for _ in 0..10_000 {
        if let Some((status, byte)) = read_8042()
            && status & BAD_DATA == 0
        {
            if (status & AUX_DATA != 0) == aux {
                return Some(byte);
            }
            #[cfg(feature = "keyboard")]
            if status & AUX_DATA == 0 {
                super::keyboard::handle_scancode(byte);
            }
        }
    }
    None
}

fn init_ps2() -> Option<()> {
    let _controller = I8042.lock();
    // Pause keyboard traffic while reading the controller configuration byte.
    write_8042(STATUS, 0xad)?;
    let result = (|| {
        for _ in 0..32 {
            let Some((status, byte)) = read_8042() else {
                break;
            };
            #[cfg(feature = "keyboard")]
            if status & (AUX_DATA | BAD_DATA) == 0 {
                super::keyboard::handle_scancode(byte);
            }
            #[cfg(not(feature = "keyboard"))]
            let _ = (status, byte);
        }
        write_8042(STATUS, 0x20)?;
        let config = response(false)?;
        write_8042(STATUS, 0x60)?;
        // Clear the AUX interrupt enable and enable the AUX clock.
        write_8042(DATA, config & !0x22)?;
        for command in [0xf6, 0xf4] {
            write_8042(STATUS, 0xd4)?;
            write_8042(DATA, command)?;
            if response(true)? != 0xfa {
                return None;
            }
        }
        Some(())
    })();
    if cfg!(feature = "keyboard") {
        let _ = write_8042(STATUS, 0xae);
    }
    if result.is_none() {
        let _ = write_8042(STATUS, 0xa7);
    }
    result
}

/// Track button edges independently for each physical device.
pub(crate) struct Input {
    source: usize,
    buttons: u8,
}

impl Input {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self {
            source: NEXT.fetch_add(1, Ordering::Relaxed),
            buttons: 0,
        }
    }

    pub fn report(&mut self, motion: Motion) {
        if !super::seat::pointer(motion) {
            super::console::mouse_motion(motion, self.source, self.buttons);
        }
        self.buttons = motion.buttons;
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        super::console::mouse_disconnected(self.source);
    }
}

fn ps2_worker() -> ! {
    let mut decoder = Ps2::default();
    let mut input = Input::new();
    loop {
        for _ in 0..32 {
            let event = {
                let _controller = I8042.lock();
                let Some((status, byte)) = read_8042() else {
                    break;
                };
                if status & AUX_DATA != 0 {
                    if status & BAD_DATA != 0 {
                        decoder = Ps2::default();
                        None
                    } else {
                        decoder.feed(byte)
                    }
                } else {
                    #[cfg(feature = "keyboard")]
                    if status & BAD_DATA == 0 {
                        super::keyboard::handle_scancode(byte);
                    }
                    None
                }
            };
            if let Some(event) = event {
                input.report(event);
            }
        }
        scheduler::sleep_ms(4);
    }
}

fn serial_worker() -> ! {
    unsafe {
        outb(COM2 + 1, 0);
        outb(COM2 + 3, 0x80);
        outb(COM2, 96); // 115200 / 96 = 1200 baud.
        outb(COM2 + 1, 0);
        outb(COM2 + 3, 0x02); // 7N1.
        outb(COM2 + 2, 0x07); // Enable and clear FIFOs.
        outb(COM2 + 4, 1); // DTR supplies power. Pulse RTS to reset the mouse.
    }
    scheduler::sleep_ms(100);
    unsafe { outb(COM2 + 4, 3) };
    scheduler::sleep_ms(100);
    // The mouse emits an identification byte after RTS rises.
    for _ in 0..16 {
        if unsafe { inb(COM2 + 5) } & 1 == 0 {
            break;
        }
        let _ = unsafe { inb(COM2) };
    }
    crate::kinfo!("mouse: Microsoft serial protocol on COM2");
    let mut decoder = Microsoft::default();
    let mut input = Input::new();
    loop {
        for _ in 0..16 {
            let status = unsafe { inb(COM2 + 5) };
            if status & 1 == 0 {
                break;
            }
            let byte = unsafe { inb(COM2) } & 0x7f;
            if status & 0x1e != 0 {
                decoder = Microsoft::default();
            } else if let Some(event) = decoder.feed(byte) {
                input.report(event);
            }
        }
        scheduler::sleep_ms(4);
    }
}

pub fn start() {
    let params = crate::cmdline::params();
    if !params.flag("saeos.mouse.no-ps2") && init_ps2().is_some() {
        crate::kinfo!("mouse: PS/2 auxiliary port ready");
        scheduler::spawn_kernel_task(ps2_worker, "ps2-mouse");
    }
    if params.get("saeos.mouse.serial") == Some("com2") && unsafe { inb(COM2 + 5) } != 0xff {
        scheduler::spawn_kernel_task(serial_worker, "serial-mouse");
    }
}
