use crate::fs::physical_tty::{self, Backend};
use crate::sync::IrqSpinMutex;

struct KeyboardState {
    lshift: bool,
    rshift: bool,
    caps_lock: bool,
    /// Either Ctrl key (the right one arrives as E0 1D, and the E0 prefix
    /// is ignored).
    control: bool,
    extended: bool,
}

impl KeyboardState {
    pub const fn new() -> Self {
        Self {
            lshift: false,
            rshift: false,
            caps_lock: false,
            control: false,
            extended: false,
        }
    }
}

static KEYBOARD_STATE: IrqSpinMutex<KeyboardState> = IrqSpinMutex::new(KeyboardState::new());

/// Initialize the 8042 PS/2 keyboard controller.
/// Enables the keyboard port, enables IRQ1 interrupts in the configuration byte, and starts keyboard scanning.
pub fn init() {
    unsafe {
        // Drain any pending output in 8042 buffer
        while (inb(0x64) & 0x01) != 0 {
            let _ = inb(0x60);
        }

        // Enable first PS/2 port (keyboard)
        outb(0x64, 0xAE);

        // Read 8042 Controller Configuration Byte
        outb(0x64, 0x20);
        wait_input_full();
        let mut config = inb(0x60);

        // Enable IRQ1 (bit 0) and enable port clock (clear bit 4)
        config |= 0x01; // First PS/2 port interrupt enabled
        config &= !0x10; // First PS/2 port clock enabled

        // Write updated Configuration Byte back
        outb(0x64, 0x60);
        wait_input_empty();
        outb(0x60, config);

        // Send enable scanning command to keyboard
        wait_input_empty();
        outb(0x60, 0xF4);

        // Drain response
        let mut timeout = 10000;
        while (inb(0x64) & 0x01) != 0 && timeout > 0 {
            let _ = inb(0x60);
            timeout -= 1;
        }
    }
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        core::arch::asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack));
    }
    value
}

#[inline]
unsafe fn outb(port: u16, value: u8) {
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
    }
}

#[inline]
unsafe fn wait_input_empty() {
    for _ in 0..100_000 {
        if (unsafe { inb(0x64) } & 0x02) == 0 {
            break;
        }
    }
}

#[inline]
unsafe fn wait_input_full() {
    for _ in 0..100_000 {
        if (unsafe { inb(0x64) } & 0x01) != 0 {
            break;
        }
    }
}

pub fn handle_scancode(scancode: u8) {
    let mut state = KEYBOARD_STATE.lock();

    if scancode == 0xe0 {
        state.extended = true;
        return;
    }
    let extended = core::mem::take(&mut state.extended);
    let code = u16::from(scancode & 0x7f) | (u16::from(extended) << 8);
    let captured = super::seat::key(code, scancode & 0x80 == 0);

    // Check release events (high bit set = 0x80)
    match scancode {
        0x2A => {
            state.lshift = true;
            return;
        }
        0xAA => {
            state.lshift = false;
            return;
        }
        0x36 => {
            state.rshift = true;
            return;
        }
        0xB6 => {
            state.rshift = false;
            return;
        }
        0x3A => {
            state.caps_lock = !state.caps_lock;
            return;
        }
        0x1D => {
            state.control = true;
            return;
        }
        0x9D => {
            state.control = false;
            return;
        }
        _ => {}
    }

    if scancode & 0x80 != 0 {
        // Other key release event, ignore
        return;
    }

    let byte = super::keymap::translate(
        scancode,
        state.lshift || state.rshift,
        state.caps_lock,
        state.control,
    );
    drop(state);
    if let Some(byte) = byte
        && !captured
    {
        physical_tty::push_input(Backend::Display, byte);
    }
}
