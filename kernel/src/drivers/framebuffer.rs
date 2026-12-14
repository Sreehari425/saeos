use crate::boot::boot_info::{FramebufferInfo, PixelFormat};
use crate::drivers::font::{FONT_8X16, FONT_HEIGHT, FONT_WIDTH, glyph_for};
use crate::drivers::vga::Color;
use crate::drivers::vt::{Cell, CellAttrs, VtScreen};
use crate::sync::SpinMutex;
use core::fmt::{self, Write};
use core::ptr::write_volatile;

pub struct GopWriter {
    mapped_base_addr: u64,
    width: usize,
    height: usize,
    stride: usize,
    pixel_format: PixelFormat,
    cursor_col: usize,
    cursor_row: usize,
    drawn_cursor: Option<(usize, usize)>,
    fg_color: u32,
    bg_color: u32,
    #[cfg(feature = "gpm")]
    text: alloc::vec::Vec<u8>,
}

unsafe impl Send for GopWriter {}

impl GopWriter {
    pub const fn empty() -> Self {
        Self {
            mapped_base_addr: 0,
            width: 0,
            height: 0,
            stride: 0,
            pixel_format: PixelFormat::Rgb,
            cursor_col: 0,
            cursor_row: 0,
            drawn_cursor: None,
            fg_color: 0x00FFFFFF, // White
            bg_color: 0x00000000, // Black
            #[cfg(feature = "gpm")]
            text: alloc::vec::Vec::new(),
        }
    }

    pub fn init(&mut self, info: FramebufferInfo) {
        self.mapped_base_addr =
            crate::mm::paging::phys_to_virt(crate::mm::PhysAddr(info.base_addr)).0;
        self.width = info.width;
        self.height = info.height;
        self.stride = info.stride;
        self.pixel_format = info.pixel_format;
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.drawn_cursor = None;
        self.fg_color = 0x00FFFFFF;
        self.bg_color = 0x00000000;
        #[cfg(feature = "gpm")]
        self.text.resize(self.cols() * self.rows(), b' ');
        self.clear_screen();
    }

    pub fn pixel_size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Virtual address of the first pixel (0 until initialized).
    pub fn mapped_base(&self) -> u64 {
        self.mapped_base_addr
    }

    pub fn is_active(&self) -> bool {
        self.mapped_base_addr != 0 && self.width > 0 && self.height > 0
    }

    pub fn cols(&self) -> usize {
        if self.width == 0 {
            0
        } else {
            self.width / FONT_WIDTH
        }
    }

    pub fn rows(&self) -> usize {
        if self.height == 0 {
            0
        } else {
            self.height / FONT_HEIGHT
        }
    }

    #[inline]
    fn color_to_u32(color: Color, format: PixelFormat) -> u32 {
        let (r, g, b): (u8, u8, u8) = match color {
            Color::Black => (0, 0, 0),
            Color::Blue => (0, 0, 170),
            Color::Green => (0, 170, 0),
            Color::Cyan => (0, 170, 170),
            Color::Red => (170, 0, 0),
            Color::Magenta => (170, 0, 170),
            Color::Brown => (170, 85, 0),
            Color::LightGray => (170, 170, 170),
            Color::DarkGray => (85, 85, 85),
            Color::LightBlue => (85, 85, 255),
            Color::LightGreen => (85, 255, 85),
            Color::LightCyan => (85, 255, 255),
            Color::LightRed => (255, 85, 85),
            Color::Pink => (255, 85, 255),
            Color::Yellow => (255, 255, 85),
            Color::White => (255, 255, 255),
        };

        match format {
            PixelFormat::Rgb => ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
            PixelFormat::Bgr | PixelFormat::Unknown => {
                ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
            }
        }
    }

    pub fn set_color(&mut self, fg: Color, bg: Color) {
        self.fg_color = Self::color_to_u32(fg, self.pixel_format);
        self.bg_color = Self::color_to_u32(bg, self.pixel_format);
    }

    #[inline]
    pub fn draw_pixel(&self, x: usize, y: usize, color: u32) {
        if x < self.width && y < self.height {
            let offset = (y * self.stride + x) * 4;
            unsafe {
                let pixel_ptr = (self.mapped_base_addr + offset as u64) as *mut u32;
                write_volatile(pixel_ptr, color);
            }
        }
    }

    pub fn draw_char(&self, c: char, col: usize, row: usize, fg: u32, bg: u32) {
        let x_start = col * FONT_WIDTH;
        let y_start = row * FONT_HEIGHT;
        let glyph_idx = (c as usize).min(255);
        let glyph = &FONT_8X16[glyph_idx];

        for (dy, &row_byte) in glyph.iter().enumerate() {
            for dx in 0..8 {
                let is_fg = (row_byte & (1 << (7 - dx))) != 0;
                let color = if is_fg { fg } else { bg };
                self.draw_pixel(x_start + dx, y_start + dy, color);
            }
        }
    }

    pub fn write_byte(&mut self, byte: u8) {
        if !self.is_active() || self.cols() == 0 || self.rows() == 0 {
            return;
        }

        match byte {
            b'\n' => self.new_line(),
            // Terminal control characters, as the TTY's echo uses them:
            // backspace moves left without erasing (`\b \b` erases).
            0x08 => self.cursor_col = self.cursor_col.saturating_sub(1),
            b'\r' => self.cursor_col = 0,
            b'\t' => {
                let next = (self.cursor_col / 8 + 1) * 8;
                while self.cursor_col < next.min(self.cols()) {
                    self.write_byte(b' ');
                }
            }
            byte => {
                if self.cursor_col >= self.cols() {
                    self.new_line();
                }

                #[cfg(feature = "gpm")]
                {
                    let cell = self.cursor_row * self.cols() + self.cursor_col;
                    self.text[cell] = byte;
                }
                let c = byte as char;
                self.draw_char(
                    c,
                    self.cursor_col,
                    self.cursor_row,
                    self.fg_color,
                    self.bg_color,
                );
                self.cursor_col += 1;
            }
        }
    }

    pub fn new_line(&mut self) {
        if self.cursor_row + 1 < self.rows() {
            self.cursor_row += 1;
        } else {
            #[cfg(feature = "gpm")]
            {
                let cols = self.cols();
                let last = self.text.len() - cols;
                self.text.copy_within(cols.., 0);
                self.text[last..].fill(b' ');
            }
            // Scroll screen up by 1 text-row (FONT_HEIGHT pixel rows).
            // Copy each scanline in bulk instead of pixel-by-pixel for performance.
            let pixel_rows_to_copy = (self.rows() - 1) * FONT_HEIGHT;
            let bytes_per_row = self.stride * 4; // 4 bytes per pixel (32-bit)

            for y in 0..pixel_rows_to_copy {
                let src_offset = ((y + FONT_HEIGHT) * self.stride) * 4;
                let dst_offset = (y * self.stride) * 4;
                unsafe {
                    let src = (self.mapped_base_addr + src_offset as u64) as *const u8;
                    let dst = (self.mapped_base_addr + dst_offset as u64) as *mut u8;
                    // Copy one full scanline (stride × 4 bytes) at once
                    core::ptr::copy_nonoverlapping(src, dst, bytes_per_row);
                }
            }

            // Clear bottom text row (FONT_HEIGHT pixel rows)
            let clear_start_y = pixel_rows_to_copy;
            for y in clear_start_y..self.height {
                let row_offset = (y * self.stride) * 4;
                unsafe {
                    let row_ptr = (self.mapped_base_addr + row_offset as u64) as *mut u32;
                    // Fill the entire scanline with background colour
                    for x in 0..self.width {
                        core::ptr::write_volatile(row_ptr.add(x), self.bg_color);
                    }
                }
            }
        }
        self.cursor_col = 0;
    }

    pub fn backspace(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
            #[cfg(feature = "gpm")]
            {
                let cell = self.cursor_row * self.cols() + self.cursor_col;
                self.text[cell] = b' ';
            }
            self.draw_char(
                ' ',
                self.cursor_col,
                self.cursor_row,
                self.fg_color,
                self.bg_color,
            );
        }
    }

    pub fn clear_screen(&mut self) {
        #[cfg(feature = "gpm")]
        self.text.fill(b' ');
        for y in 0..self.height {
            for x in 0..self.width {
                self.draw_pixel(x, y, self.bg_color);
            }
        }
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.drawn_cursor = None;
    }

    #[inline]
    fn pack_rgb(&self, (r, g, b): (u8, u8, u8)) -> u32 {
        match self.pixel_format {
            PixelFormat::Rgb => ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
            PixelFormat::Bgr | PixelFormat::Unknown => {
                ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
            }
        }
    }

    pub fn draw_cell(
        &mut self,
        col: usize,
        row: usize,
        cell: Cell,
        palette: &[(u8, u8, u8); 16],
        reverse_screen: bool,
        invert_cursor: bool,
    ) {
        if !self.is_active() || col >= self.cols() || row >= self.rows() {
            return;
        }
        let mut fg_rgb = cell
            .fg
            .to_rgb(palette, cell.attrs.contains(CellAttrs::BOLD));
        let mut bg_rgb = cell.bg.to_rgb(palette, false);
        if cell.attrs.contains(CellAttrs::DIM) {
            fg_rgb = (fg_rgb.0 / 2, fg_rgb.1 / 2, fg_rgb.2 / 2);
        }
        if cell.attrs.contains(CellAttrs::REVERSE) ^ reverse_screen ^ invert_cursor {
            core::mem::swap(&mut fg_rgb, &mut bg_rgb);
        }
        if cell.attrs.contains(CellAttrs::HIDDEN) {
            fg_rgb = bg_rgb;
        }
        let fg = self.pack_rgb(fg_rgb);
        let bg = self.pack_rgb(bg_rgb);

        #[cfg(feature = "gpm")]
        {
            let idx = row * self.cols() + col;
            if idx < self.text.len() {
                self.text[idx] = if cell.ch.is_ascii() {
                    cell.ch as u8
                } else {
                    b'?'
                };
            }
        }

        let x_start = col * FONT_WIDTH;
        let y_start = row * FONT_HEIGHT;
        let glyph = glyph_for(cell.ch);
        let underline = cell.attrs.contains(CellAttrs::UNDERLINE);
        let base = self.mapped_base_addr as *mut u32;
        for (dy, &row_byte) in glyph.iter().enumerate() {
            let y = y_start + dy;
            if y >= self.height {
                break;
            }
            let bits = if underline && dy == FONT_HEIGHT - 2 {
                0xff
            } else {
                row_byte
            };
            let row_offset = y * self.stride + x_start;
            for dx in 0..FONT_WIDTH {
                if x_start + dx >= self.width {
                    break;
                }
                let color = if (bits & (1 << (7 - dx))) != 0 {
                    fg
                } else {
                    bg
                };
                unsafe {
                    write_volatile(base.add(row_offset + dx), color);
                }
            }
        }
    }

    pub fn render_vt(&mut self, vt: &mut VtScreen) {
        if !self.is_active() || self.cols() == 0 || self.rows() == 0 {
            vt.clear_dirty();
            return;
        }
        let cols = self.cols().min(vt.cols());
        let rows = self.rows().min(vt.rows());
        let palette = *vt.palette();
        let reverse_screen = vt.reverse_screen();

        // Erase old software cursor if its row isn't already being repainted.
        if let Some((old_c, old_r)) = self.drawn_cursor.take()
            && old_c < cols
            && old_r < rows
            && !vt.is_row_dirty(old_r)
        {
            let cell = vt.visible_cell(old_c, old_r);
            self.draw_cell(old_c, old_r, cell, &palette, reverse_screen, false);
        }

        for row in 0..rows {
            if !vt.is_row_dirty(row) {
                continue;
            }
            for col in 0..cols {
                let cell = vt.visible_cell(col, row);
                self.draw_cell(col, row, cell, &palette, reverse_screen, false);
            }
        }

        let (cur_c, cur_r) = vt.cursor();
        self.cursor_col = cur_c.min(cols - 1);
        self.cursor_row = cur_r.min(rows - 1);
        if vt.cursor_visible() && cur_c < cols && cur_r < rows {
            let cell = vt.visible_cell(cur_c, cur_r);
            self.draw_cell(cur_c, cur_r, cell, &palette, reverse_screen, true);
            self.drawn_cursor = Some((cur_c, cur_r));
        }

        vt.clear_dirty();
    }
}

#[cfg(feature = "gpm")]
impl super::text_mouse::Screen for GopWriter {
    fn size(&self) -> (usize, usize) {
        (self.cols(), self.rows())
    }

    fn byte(&self, cell: usize) -> u8 {
        self.text[cell]
    }

    fn invert(&mut self, cell: usize) {
        let cols = self.cols();
        let x = cell % cols * FONT_WIDTH;
        let y = cell / cols * FONT_HEIGHT;
        let base = self.mapped_base_addr as *mut u32;
        for row in y..y + FONT_HEIGHT {
            for col in x..x + FONT_WIDTH {
                unsafe {
                    let pixel = base.add(row * self.stride + col);
                    write_volatile(pixel, core::ptr::read_volatile(pixel) ^ 0x00ff_ffff);
                }
            }
        }
    }
}

impl Write for GopWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            self.write_byte(byte);
        }
        Ok(())
    }
}

pub static GOP_WRITER: SpinMutex<GopWriter> = SpinMutex::new(GopWriter::empty());
