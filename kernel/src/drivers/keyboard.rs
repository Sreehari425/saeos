use crate::drivers::keymap::{self, Modifiers};
use crate::fs::physical_tty::{self, Backend};
use crate::sync::IrqSpinMutex;

struct KeyboardState {
    lshift: bool,
    rshift: bool,
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    caps_lock: bool,
    num_lock: bool,
    scroll_lock: bool,
    extended: bool,
    /// Remaining bytes of a `0xE1` Pause sequence to ignore.
    pause_skip: u8,
}

impl KeyboardState {
    pub const fn new() -> Self {
        Self {
            lshift: false,
            rshift: false,
            lctrl: false,
            rctrl: false,
            lalt: false,
            ralt: false,
            caps_lock: false,
            num_lock: true,
            scroll_lock: false,
            extended: false,
            pause_skip: 0,
        }
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            shift: self.lshift || self.rshift,
            ctrl: self.lctrl || self.rctrl,
            alt: self.lalt || self.ralt,
            caps_lock: self.caps_lock,
            num_lock: self.num_lock,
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

    if state.pause_skip > 0 {
        state.pause_skip -= 1;
        return;
    }
    if scancode == 0xe1 {
        // Pause/Break sends 6 bytes: E1 1D 45 E1 9D C5.
        state.pause_skip = 5;
        return;
    }
    if scancode == 0xe0 {
        state.extended = true;
        return;
    }
    let extended = core::mem::take(&mut state.extended);
    let pressed = scancode & 0x80 == 0;
    let code = u16::from(scancode & 0x7f) | (u16::from(extended) << 8);
    let captured = super::seat::key(code, pressed);

    match code {
        0x2A => {
            state.lshift = pressed;
            return;
        }
        0x36 => {
            state.rshift = pressed;
            return;
        }
        0x1D => {
            state.lctrl = pressed;
            return;
        }
        0x11D => {
            state.rctrl = pressed;
            return;
        }
        0x38 => {
            state.lalt = pressed;
            return;
        }
        0x138 => {
            state.ralt = pressed;
            return;
        }
        0x3A => {
            if pressed {
                state.caps_lock = !state.caps_lock;
            }
            return;
        }
        0x45 => {
            if pressed {
                state.num_lock = !state.num_lock;
            }
            return;
        }
        0x46 => {
            if pressed {
                state.scroll_lock = !state.scroll_lock;
            }
            return;
        }
        _ => {}
    }

    if !pressed || captured {
        return;
    }

    let mods = state.modifiers();
    drop(state);

    // Linux console scrollback: Shift+PageUp / Shift+PageDown.
    if mods.shift && !mods.ctrl && !mods.alt {
        match code {
            0x149 => {
                physical_tty::scroll_active_vt(12);
                return;
            }
            0x151 => {
                physical_tty::scroll_active_vt(-12);
                return;
            }
            _ => {}
        }
    }

    let modes = physical_tty::active_vt_key_modes();
    if let Some(output) = keymap::translate(code, mods, modes) {
        physical_tty::push_input_slice(Backend::Display(0), output.as_slice());
    }
}
