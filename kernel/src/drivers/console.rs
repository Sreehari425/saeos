//! The kernel console: the screen (VGA text or the GOP framebuffer) and
//! the serial port.
//!
//! While a program owns the screen (`/dev/fb0` is open,
//! [`take_screen`]), the console stops drawing on it, as Linux does in
//! `KD_GRAPHICS` mode; the kernel log and serial output go on. When the
//! program lets go ([`release_screen`]) the screen is cleared and the
//! console draws again. A panic takes the screen back at once.

use crate::boot::boot_info::DisplayMode;
#[cfg(feature = "framebuffer")]
use crate::drivers::framebuffer::GOP_WRITER;
#[cfg(feature = "serial")]
use crate::drivers::serial::SERIAL1;
use crate::drivers::vga::Color;
#[cfg(feature = "vga-text")]
use crate::drivers::vga::{self, WRITER as VGA_WRITER};
use crate::sync::IrqSpinMutex;
use core::fmt;
#[cfg(any(feature = "vga-text", feature = "framebuffer", feature = "serial"))]
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleKind {
    Vga,
    #[cfg(feature = "framebuffer")]
    Gop,
}

struct ConsoleState {
    kind: ConsoleKind,
    #[cfg(feature = "gpm")]
    mouse: super::text_mouse::TextMouse,
}

static CONSOLE_STATE: IrqSpinMutex<ConsoleState> = IrqSpinMutex::new(ConsoleState {
    kind: ConsoleKind::Vga,
    #[cfg(feature = "gpm")]
    mouse: super::text_mouse::TextMouse::new(),
});

/// A program owns the screen: draw nothing on it. An atomic, so the
/// panic path can take the screen back without a lock.
static GRAPHICS: AtomicBool = AtomicBool::new(false);

fn drawing() -> bool {
    !GRAPHICS.load(Ordering::Acquire)
}

/// A program takes the screen: the console stops drawing on it.
pub fn take_screen() {
    #[cfg(feature = "gpm")]
    let mut state = CONSOLE_STATE.lock();
    #[cfg(feature = "gpm")]
    if drawing() {
        state.with_screen(|mouse, screen| {
            mouse.overlay(screen);
            mouse.clear_selection();
        });
    }
    GRAPHICS.store(true, Ordering::Release);
}

/// The program let go: clear the screen and draw again.
pub fn release_screen() {
    let mut state = CONSOLE_STATE.lock();
    GRAPHICS.store(false, Ordering::Release);
    clear_locked(&mut state);
    drop(state);
    crate::fs::physical_tty::clear_visible_vt();
}

/// A graphical seat let go: allow console drawing again without wiping the VT
/// cell grid (the caller immediately repaints the target VT via `redraw_vt`).
pub fn release_screen_keep_vt() {
    let _state = CONSOLE_STATE.lock();
    GRAPHICS.store(false, Ordering::Release);
}

/// Active console dimensions `(rows, cols, x_pixels, y_pixels)`.
pub fn dimensions() -> (u16, u16, u16, u16) {
    let state = CONSOLE_STATE.lock();
    match state.kind {
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => {
            let writer = GOP_WRITER.lock();
            if writer.is_active() && writer.cols() > 0 && writer.rows() > 0 {
                let (w, h) = writer.pixel_size();
                return (
                    writer.rows().min(u16::MAX as usize) as u16,
                    writer.cols().min(u16::MAX as usize) as u16,
                    w.min(u16::MAX as usize) as u16,
                    h.min(u16::MAX as usize) as u16,
                );
            }
            (25, 80, 0, 0)
        }
        ConsoleKind::Vga => (25, 80, 0, 0),
    }
}

/// Flush dirty rows and cursor from a VT screen buffer to the active display.
pub(crate) fn render_vt(vt: &mut super::vt::VtScreen) {
    #[allow(unused_mut)]
    let mut state = CONSOLE_STATE.lock();
    if !drawing() {
        return;
    }
    #[cfg(feature = "gpm")]
    state.before_write();
    match state.kind {
        #[cfg(feature = "vga-text")]
        ConsoleKind::Vga => VGA_WRITER.lock().render_vt(vt),
        #[cfg(not(feature = "vga-text"))]
        ConsoleKind::Vga => vt.clear_dirty(),
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => GOP_WRITER.lock().render_vt(vt),
    }
    #[cfg(feature = "gpm")]
    state.after_write();
}

/// For the fatal path: draw again, whatever the screen shows.
pub fn reclaim_screen_for_panic() {
    GRAPHICS.store(false, Ordering::Release);
}

/// Hold the console lock (the panic-lock test panics while holding it).
#[cfg(feature = "panic-lock-test")]
pub fn lock_for_panic_test() -> impl Sized {
    CONSOLE_STATE.lock()
}

pub fn init(display_mode: DisplayMode) {
    let mut state = CONSOLE_STATE.lock();
    match display_mode {
        DisplayMode::VgaText { buffer_addr } => {
            state.kind = ConsoleKind::Vga;
            #[cfg(feature = "vga-text")]
            {
                VGA_WRITER.lock().set_buffer_address(buffer_addr as u64);
                VGA_WRITER.lock().clear_screen();
            }
            #[cfg(not(feature = "vga-text"))]
            let _ = buffer_addr;
        }
        DisplayMode::GopFramebuffer(info) => {
            #[cfg(feature = "framebuffer")]
            {
                state.kind = ConsoleKind::Gop;
                GOP_WRITER.lock().init(info);
            }
            #[cfg(not(feature = "framebuffer"))]
            {
                let _ = info;
                state.kind = ConsoleKind::Vga;
                #[cfg(feature = "vga-text")]
                {
                    VGA_WRITER.lock().clear_screen();
                }
            }
        }
    }
}

pub fn clear_screen() {
    let mut state = CONSOLE_STATE.lock();
    if drawing() {
        clear_locked(&mut state);
    }
}

fn clear_locked(state: &mut ConsoleState) {
    match state.kind {
        #[cfg(feature = "vga-text")]
        ConsoleKind::Vga => VGA_WRITER.lock().clear_screen(),
        #[cfg(not(feature = "vga-text"))]
        ConsoleKind::Vga => {}
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => GOP_WRITER.lock().clear_screen(),
    }
    #[cfg(feature = "gpm")]
    state.with_screen(|mouse, screen| {
        mouse.clear_selection();
        mouse.overlay(screen);
    });
}

pub fn backspace() {
    #[allow(unused_mut)]
    let mut state = CONSOLE_STATE.lock();
    if !drawing() {
        return;
    }
    #[cfg(feature = "gpm")]
    state.before_write();
    match state.kind {
        #[cfg(feature = "vga-text")]
        ConsoleKind::Vga => VGA_WRITER.lock().backspace(),
        #[cfg(not(feature = "vga-text"))]
        ConsoleKind::Vga => {}
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => GOP_WRITER.lock().backspace(),
    }
    #[cfg(feature = "gpm")]
    state.after_write();
}

pub fn set_color(fg: Color, bg: Color) {
    let state = CONSOLE_STATE.lock();
    match state.kind {
        #[cfg(feature = "vga-text")]
        ConsoleKind::Vga => vga::set_color(fg, bg),
        #[cfg(not(feature = "vga-text"))]
        ConsoleKind::Vga => {
            let _ = (fg, bg);
        }
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => GOP_WRITER.lock().set_color(fg, bg),
    }
}

#[doc(hidden)]
pub(crate) fn write_display(args: fmt::Arguments) {
    #[allow(unused_mut)]
    let mut state = CONSOLE_STATE.lock();
    if !drawing() {
        return;
    }
    #[cfg(feature = "gpm")]
    state.before_write();
    match state.kind {
        #[cfg(feature = "vga-text")]
        ConsoleKind::Vga => {
            VGA_WRITER.lock().write_fmt(args).unwrap();
        }
        #[cfg(not(feature = "vga-text"))]
        ConsoleKind::Vga => {
            let _ = args;
        }
        #[cfg(feature = "framebuffer")]
        ConsoleKind::Gop => {
            GOP_WRITER.lock().write_fmt(args).unwrap();
        }
    }
    #[cfg(feature = "gpm")]
    state.after_write();
}

#[cfg(feature = "gpm")]
impl ConsoleState {
    fn with_screen<T>(
        &mut self,
        operation: impl FnOnce(
            &mut super::text_mouse::TextMouse,
            &mut dyn super::text_mouse::Screen,
        ) -> T,
    ) -> Option<T> {
        match self.kind {
            #[cfg(feature = "vga-text")]
            ConsoleKind::Vga => Some(operation(&mut self.mouse, &mut *VGA_WRITER.lock())),
            #[cfg(not(feature = "vga-text"))]
            ConsoleKind::Vga => {
                let _ = (&mut self.mouse, operation);
                None
            }
            #[cfg(feature = "framebuffer")]
            ConsoleKind::Gop => Some(operation(&mut self.mouse, &mut *GOP_WRITER.lock())),
        }
    }

    fn before_write(&mut self) {
        self.with_screen(|mouse, screen| {
            mouse.overlay(screen);
            mouse.clear_selection();
        });
    }

    fn after_write(&mut self) {
        self.with_screen(|mouse, screen| mouse.overlay(screen));
    }
}

#[cfg(feature = "gpm")]
pub fn mouse_motion(event: super::mouse_packet::Motion, source: usize, previous: u8) {
    crate::fs::physical_tty::mouse_input(|clipboard| {
        let mut state = CONSOLE_STATE.lock();
        drawing()
            && state
                .with_screen(|mouse, screen| {
                    mouse.motion(screen, event, source, previous, clipboard)
                })
                .unwrap_or(false)
    });
}

#[cfg(feature = "gpm")]
pub fn mouse_disconnected(source: usize) {
    let mut state = CONSOLE_STATE.lock();
    if drawing() {
        state.with_screen(|mouse, screen| mouse.disconnect(screen, source));
    }
}

pub(crate) fn write_serial(args: fmt::Arguments) {
    #[cfg(feature = "serial")]
    SERIAL1.lock().write_fmt(args).unwrap();
    #[cfg(not(feature = "serial"))]
    let _ = args;
}

pub fn _print(args: fmt::Arguments) {
    crate::klog::record(args);
    write_display(args);
    write_serial(args);
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::drivers::console::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}
