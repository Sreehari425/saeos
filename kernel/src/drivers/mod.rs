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
pub mod pci;
pub mod serial;
pub mod tty;
pub mod vga;
#[cfg(feature = "virtio-rng")]
pub mod virtio_rng;

pub use console::{backspace, clear_screen, set_color};
pub use keyboard::pop_key;
pub use vga::{Color, ColorCode};
