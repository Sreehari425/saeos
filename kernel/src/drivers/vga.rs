use crate::arch::x86_64::cpu;
use crate::drivers::font::cp437_for;
use crate::drivers::vt::{CellAttrs, VtScreen};
use crate::sync::SpinMutex;
use core::fmt::{self, Write};
use core::ptr::{read_volatile, write_volatile};

pub const BUFFER_HEIGHT: usize = 25;
pub const BUFFER_WIDTH: usize = 80;
pub const VGA_BUFFER_ADDRESS: usize = 0xb8000;

const VGA_CRTC_INDEX_PORT: u16 = 0x3D4;
const VGA_CRTC_DATA_PORT: u16 = 0x3D5;
const CURSOR_START_REG: u8 = 0x0A;
const CURSOR_LOCATION_HIGH_REG: u8 = 0x0E;
const CURSOR_LOCATION_LOW_REG: u8 = 0x0F;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    Blue = 1,
    Green = 2,
    Cyan = 3,
    Red = 4,
    Magenta = 5,
    Brown = 6,
    LightGray = 7,
    DarkGray = 8,
    LightBlue = 9,
    LightGreen = 10,
    LightCyan = 11,
    LightRed = 12,
    Pink = 13,
    Yellow = 14,
    White = 15,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct ColorCode(u8);

impl ColorCode {
    pub const fn new(foreground: Color, background: Color) -> ColorCode {
        ColorCode(((background as u8) << 4) | (foreground as u8))
    }

    pub const fn value(&self) -> u8 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct ScreenChar {
    pub ascii_character: u8,
    pub color_code: ColorCode,
}

#[repr(transparent)]
pub struct Buffer {
    chars: [[ScreenChar; BUFFER_WIDTH]; BUFFER_HEIGHT],
}

pub struct Writer {
    column_position: usize,
    row_position: usize,
    color_code: ColorCode,
    buffer: *mut Buffer,
}

unsafe impl Send for Writer {}

impl Writer {
    pub const fn new() -> Self {
        Self {
            column_position: 0,
            row_position: 0,
            color_code: ColorCode::new(Color::White, Color::Black),
            buffer: VGA_BUFFER_ADDRESS as *mut Buffer,
        }
    }

    pub fn update_cursor(&self) {
        let pos = (self.row_position * BUFFER_WIDTH + self.column_position) as u16;
        unsafe {
            cpu::outb(VGA_CRTC_INDEX_PORT, CURSOR_LOCATION_HIGH_REG);
            cpu::outb(VGA_CRTC_DATA_PORT, ((pos >> 8) & 0xFF) as u8);
            cpu::outb(VGA_CRTC_INDEX_PORT, CURSOR_LOCATION_LOW_REG);
            cpu::outb(VGA_CRTC_DATA_PORT, (pos & 0xFF) as u8);
        }
    }

    pub fn set_buffer_address(&mut self, physical_address: u64) {
        // `mm::init` maps VGA text memory into the direct map even when it
        // sits in a reserved hole the direct map otherwise skips.
        self.buffer =
            crate::mm::paging::phys_to_virt(crate::mm::PhysAddr(physical_address)).0 as *mut Buffer;
    }

    pub fn set_color(&mut self, color: ColorCode) {
        self.color_code = color;
    }

    pub fn write_byte(&mut self, byte: u8) {
        match byte {
            b'\n' => self.new_line(),
            // Terminal control characters, as the TTY's echo uses them:
            // backspace moves left without erasing (`\b \b` erases).
            0x08 => {
                if self.column_position > 0 {
                    self.column_position -= 1;
                    self.update_cursor();
                }
            }
            b'\r' => {
                self.column_position = 0;
                self.update_cursor();
            }
            b'\t' => {
                let next = (self.column_position / 8 + 1) * 8;
                while self.column_position < next.min(BUFFER_WIDTH) {
                    self.write_byte(b' ');
                }
            }
            byte => {
                if self.column_position >= BUFFER_WIDTH {
                    self.new_line();
                }

                let row = self.row_position;
                let col = self.column_position;

                let color_code = self.color_code;
                unsafe {
                    write_volatile(
                        &mut (*self.buffer).chars[row][col],
                        ScreenChar {
                            ascii_character: byte,
                            color_code,
                        },
                    );
                }
                self.column_position += 1;
                self.update_cursor();
            }
        }
    }

    pub fn write_string(&mut self, s: &str) {
        for byte in s.bytes() {
            match byte {
                0x20..=0x7e | b'\n' | b'\r' | b'\t' | 0x08 => self.write_byte(byte),
                _ => self.write_byte(0xfe),
            }
        }
    }

    pub fn write_line(&mut self, s: &str) {
        self.write_string(s);
        self.write_byte(b'\n');
    }

    pub fn new_line(&mut self) {
        if self.row_position < BUFFER_HEIGHT - 1 {
            self.row_position += 1;
        } else {
            // Scroll rows up by 1
            for row in 1..BUFFER_HEIGHT {
                for col in 0..BUFFER_WIDTH {
                    unsafe {
                        let character = read_volatile(&(*self.buffer).chars[row][col]);
                        write_volatile(&mut (*self.buffer).chars[row - 1][col], character);
                    }
                }
            }
            self.clear_row(BUFFER_HEIGHT - 1);
        }
        self.column_position = 0;
        self.update_cursor();
    }

    pub fn clear_row(&mut self, row: usize) {
        let blank = ScreenChar {
            ascii_character: b' ',
            color_code: self.color_code,
        };
        for col in 0..BUFFER_WIDTH {
            unsafe {
                write_volatile(&mut (*self.buffer).chars[row][col], blank);
            }
        }
    }

    pub fn backspace(&mut self) {
        if self.column_position > 0 {
            self.column_position -= 1;
            let blank = ScreenChar {
                ascii_character: b' ',
                color_code: self.color_code,
            };
            unsafe {
                write_volatile(
                    &mut (*self.buffer).chars[self.row_position][self.column_position],
                    blank,
                );
            }
            self.update_cursor();
        }
    }

    pub fn clear_screen(&mut self) {
        for row in 0..BUFFER_HEIGHT {
            self.clear_row(row);
        }
        self.row_position = 0;
        self.column_position = 0;
        self.update_cursor();
    }

    pub fn set_cursor_visible(&self, visible: bool) {
        unsafe {
            cpu::outb(VGA_CRTC_INDEX_PORT, CURSOR_START_REG);
            let current = cpu::inb(VGA_CRTC_DATA_PORT);
            let next = if visible {
                current & !0x20
            } else {
                current | 0x20
            };
            cpu::outb(VGA_CRTC_INDEX_PORT, CURSOR_START_REG);
            cpu::outb(VGA_CRTC_DATA_PORT, next);
        }
    }

    pub fn render_vt(&mut self, vt: &mut VtScreen) {
        let cols = BUFFER_WIDTH.min(vt.cols());
        let rows = BUFFER_HEIGHT.min(vt.rows());
        let palette = *vt.palette();
        let reverse_screen = vt.reverse_screen();
        for row in 0..rows {
            if !vt.is_row_dirty(row) {
                continue;
            }
            for col in 0..cols {
                let cell = vt.visible_cell(col, row);
                let mut fg = cell
                    .fg
                    .to_vga(&palette, cell.attrs.contains(CellAttrs::BOLD));
                let mut bg = cell.bg.to_vga(&palette, false) & 0x07;
                if cell.attrs.contains(CellAttrs::REVERSE) ^ reverse_screen {
                    let old_fg = fg;
                    fg = bg;
                    bg = old_fg & 0x07;
                }
                if cell.attrs.contains(CellAttrs::HIDDEN) {
                    fg = bg;
                }
                let attr = (bg << 4) | (fg & 0x0f);
                let screen_char = ScreenChar {
                    ascii_character: cp437_for(cell.ch),
                    color_code: ColorCode(attr),
                };
                unsafe {
                    write_volatile(&mut (*self.buffer).chars[row][col], screen_char);
                }
            }
        }
        let (cur_c, cur_r) = vt.cursor();
        self.column_position = cur_c.min(BUFFER_WIDTH - 1);
        self.row_position = cur_r.min(BUFFER_HEIGHT - 1);
        self.update_cursor();
        self.set_cursor_visible(vt.cursor_visible());
        vt.clear_dirty();
    }
}

#[cfg(all(feature = "gpm", feature = "vga-text"))]
impl super::text_mouse::Screen for Writer {
    fn size(&self) -> (usize, usize) {
        (BUFFER_WIDTH, BUFFER_HEIGHT)
    }

    fn byte(&self, cell: usize) -> u8 {
        let char_ptr =
            unsafe { &raw const (*self.buffer).chars[cell / BUFFER_WIDTH][cell % BUFFER_WIDTH] };
        unsafe { read_volatile(char_ptr) }.ascii_character
    }

    fn invert(&mut self, cell: usize) {
        let char_ptr =
            unsafe { &raw mut (*self.buffer).chars[cell / BUFFER_WIDTH][cell % BUFFER_WIDTH] };
        let mut character = unsafe { read_volatile(char_ptr) };
        // Flip the RGB bits of both colors, preserving intensity and blink.
        character.color_code.0 ^= 0x77;
        unsafe { write_volatile(char_ptr, character) };
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_string(s);
        Ok(())
    }
}

pub static WRITER: SpinMutex<Writer> = SpinMutex::new(Writer::new());

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    WRITER.lock().write_fmt(args).unwrap();
    crate::drivers::serial::SERIAL1
        .lock()
        .write_fmt(args)
        .unwrap();
}

pub fn clear_screen() {
    WRITER.lock().clear_screen();
}

pub fn backspace() {
    WRITER.lock().backspace();
}

pub fn update_cursor() {
    WRITER.lock().update_cursor();
}

pub fn set_color(foreground: Color, background: Color) {
    WRITER
        .lock()
        .set_color(ColorCode::new(foreground, background));
}
