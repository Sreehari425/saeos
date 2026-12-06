#[cfg(feature = "ac97")]
pub mod ac97;
#[cfg(feature = "bochs-vbe")]
pub mod bochs_vbe;
pub mod console;
#[cfg(feature = "e1000")]
pub mod e1000;
pub mod fb;
pub mod font;
#[cfg(feature = "framebuffer")]
pub mod framebuffer;
#[cfg(feature = "hda")]
pub mod hda;
pub mod keyboard;
mod keymap;
#[cfg(feature = "gpm")]
pub mod mouse;
#[cfg(feature = "gpm")]
mod mouse_packet;
pub mod pci;
pub mod serial;
#[cfg(feature = "gpm")]
mod text_mouse;
pub mod tty;
pub mod vga;
#[cfg(feature = "virtio-gpu")]
pub mod virtio_gpu;
#[cfg(any(feature = "virtio-gpu", feature = "virtio-rng"))]
mod virtio_pci;
#[cfg(feature = "virtio-rng")]
pub mod virtio_rng;

#[cfg(any(feature = "usb-keyboard", feature = "usb-mouse"))]
pub mod xhci;

pub use console::{backspace, clear_screen, set_color};
pub use vga::{Color, ColorCode};
