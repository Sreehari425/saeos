//! Pure VT100 / ANSI / `TERM=linux` terminal emulator.
//!
//! Owns a virtual terminal's character cell grid, alternate screen buffer,
//! scrollback ring, cursor, SGR attributes, DEC private modes, UTF-8 decoder,
//! and VT500-style escape-sequence state machine. Has no hardware dependencies
//! and is tested directly in `tools/host-tests`.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

/// Maximum scrollback lines retained per VT.
pub const MAX_SCROLLBACK: usize = 500;
const MAX_CSI_PARAMS: usize = 16;

/// Standard Linux console 16-color VGA palette (0..=15 as `(r, g, b)`).
pub const DEFAULT_PALETTE: [(u8, u8, u8); 16] = [
    (0, 0, 0),       // 0: Black
    (170, 0, 0),     // 1: Red
    (0, 170, 0),     // 2: Green
    (170, 85, 0),    // 3: Brown / Yellow
    (0, 0, 170),     // 4: Blue
    (170, 0, 170),   // 5: Magenta
    (0, 170, 170),   // 6: Cyan
    (170, 170, 170), // 7: Light Gray
    (85, 85, 85),    // 8: Dark Gray
    (255, 85, 85),   // 9: Bright Red
    (85, 255, 85),   // 10: Bright Green
    (255, 255, 85),  // 11: Bright Yellow
    (85, 85, 255),   // 12: Bright Blue
    (255, 85, 255),  // 13: Bright Magenta
    (85, 255, 255),  // 14: Bright Cyan
    (255, 255, 255), // 15: White
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpec {
    DefaultFg,
    DefaultBg,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl ColorSpec {
    /// Resolve to 24-bit `(r, g, b)` using the active 16-color palette.
    pub fn to_rgb(self, palette: &[(u8, u8, u8); 16], bright_if_base: bool) -> (u8, u8, u8) {
        match self {
            Self::DefaultFg => {
                if bright_if_base {
                    palette[15]
                } else {
                    palette[7]
                }
            }
            Self::DefaultBg => palette[0],
            Self::Indexed(idx) => {
                let idx = if bright_if_base && idx < 8 {
                    idx + 8
                } else {
                    idx
                };
                if idx < 16 {
                    palette[idx as usize]
                } else if idx < 232 {
                    // 6x6x6 xterm color cube.
                    let n = idx - 16;
                    let r = n / 36;
                    let g = (n / 6) % 6;
                    let b = n % 6;
                    let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                    (level(r), level(g), level(b))
                } else {
                    // 24-step grayscale ramp (232..=255).
                    let g = 8 + (idx - 232) * 10;
                    (g, g, g)
                }
            }
            Self::Rgb(r, g, b) => (r, g, b),
        }
    }

    /// Resolve to a VGA 4-bit color index (0..=15 in VGA order:
    /// 0=Black, 1=Blue, 2=Green, 3=Cyan, 4=Red, 5=Magenta, 6=Brown, 7=LightGray, 8..15=bright).
    pub fn to_vga(self, palette: &[(u8, u8, u8); 16], bright_if_base: bool) -> u8 {
        // Map ANSI index (0..15) directly to VGA index (swapping R/B bits 0 and 2).
        const ANSI_TO_VGA: [u8; 16] = [0, 4, 2, 6, 1, 5, 3, 7, 8, 12, 10, 14, 9, 13, 11, 15];
        match self {
            Self::DefaultFg => {
                if bright_if_base {
                    15
                } else {
                    7
                }
            }
            Self::DefaultBg => 0,
            Self::Indexed(idx) if idx < 16 => {
                let idx = if bright_if_base && idx < 8 {
                    idx + 8
                } else {
                    idx
                };
                ANSI_TO_VGA[idx as usize]
            }
            other => {
                let (r, g, b) = other.to_rgb(palette, bright_if_base);
                let mut best = 0usize;
                let mut best_dist = u32::MAX;
                for (i, &(pr, pg, pb)) in palette.iter().enumerate() {
                    let dr = r.abs_diff(pr) as u32;
                    let dg = g.abs_diff(pg) as u32;
                    let db = b.abs_diff(pb) as u32;
                    let dist = dr * dr + dg * dg + db * db;
                    if dist < best_dist {
                        best_dist = dist;
                        best = i;
                    }
                }
                ANSI_TO_VGA[best]
            }
        }
    }
}

/// Cell rendering attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellAttrs(u8);

impl CellAttrs {
    pub const EMPTY: Self = Self(0);
    pub const BOLD: u8 = 1 << 0;
    pub const DIM: u8 = 1 << 1;
    pub const UNDERLINE: u8 = 1 << 2;
    pub const BLINK: u8 = 1 << 3;
    pub const REVERSE: u8 = 1 << 4;
    pub const HIDDEN: u8 = 1 << 5;

    pub const fn contains(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    pub fn insert(&mut self, flag: u8) {
        self.0 |= flag;
    }

    pub fn remove(&mut self, flag: u8) {
        self.0 &= !flag;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: ColorSpec,
    pub bg: ColorSpec,
    pub attrs: CellAttrs,
}

impl Cell {
    pub const BLANK: Self = Self {
        ch: ' ',
        fg: ColorSpec::DefaultFg,
        bg: ColorSpec::DefaultBg,
        attrs: CellAttrs::EMPTY,
    };

    pub const fn blank_with_bg(bg: ColorSpec) -> Self {
        Self {
            ch: ' ',
            fg: ColorSpec::DefaultFg,
            bg,
            attrs: CellAttrs::EMPTY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Ascii,
    DecGraphics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    EscapeIntermediate(u8),
    CsiEntry,
    CsiParam,
    CsiIgnore,
    OscString,
    OscEsc,
    DcsIgnore,
    DcsEsc,
}

#[derive(Clone, Copy, Debug)]
struct SavedCursor {
    col: usize,
    row: usize,
    fg: ColorSpec,
    bg: ColorSpec,
    attrs: CellAttrs,
    origin_mode: bool,
    pending_wrap: bool,
    g0: Charset,
    g1: Charset,
    shift_out: bool,
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self {
            col: 0,
            row: 0,
            fg: ColorSpec::DefaultFg,
            bg: ColorSpec::DefaultBg,
            attrs: CellAttrs::EMPTY,
            origin_mode: false,
            pending_wrap: false,
            g0: Charset::Ascii,
            g1: Charset::Ascii,
            shift_out: false,
        }
    }
}

struct AltBuffer {
    cells: Vec<Cell>,
    cursor_col: usize,
    cursor_row: usize,
    pending_wrap: bool,
    saved: SavedCursor,
}

pub struct VtScreen {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    scrollback: VecDeque<Vec<Cell>>,
    scroll_offset: usize,
    alt: Option<AltBuffer>,

    cursor_col: usize,
    cursor_row: usize,
    pending_wrap: bool,
    cursor_visible: bool,
    saved: SavedCursor,

    fg: ColorSpec,
    bg: ColorSpec,
    attrs: CellAttrs,
    palette: [(u8, u8, u8); 16],

    scroll_top: usize,
    scroll_bottom: usize,
    tab_stops: Vec<bool>,

    auto_wrap: bool,
    origin_mode: bool,
    insert_mode: bool,
    newline_mode: bool,
    app_cursor_keys: bool,
    app_keypad: bool,
    reverse_screen: bool,

    g0: Charset,
    g1: Charset,
    shift_out: bool,

    parser: ParserState,
    csi_private: u8,
    csi_params: [u16; MAX_CSI_PARAMS],
    csi_param_count: usize,
    csi_current: u16,
    csi_has_digit: bool,
    osc_buf: Vec<u8>,

    utf8_buf: [u8; 4],
    utf8_len: u8,
    utf8_expected: u8,

    last_char: char,
    responses: Vec<u8>,

    dirty_rows: Vec<bool>,
    full_redraw: bool,
}

impl VtScreen {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let mut tab_stops = vec![false; cols];
        for c in (8..cols).step_by(8) {
            tab_stops[c] = true;
        }
        Self {
            cols,
            rows,
            cells: vec![Cell::BLANK; cols * rows],
            scrollback: VecDeque::new(),
            scroll_offset: 0,
            alt: None,
            cursor_col: 0,
            cursor_row: 0,
            pending_wrap: false,
            cursor_visible: true,
            saved: SavedCursor::default(),
            fg: ColorSpec::DefaultFg,
            bg: ColorSpec::DefaultBg,
            attrs: CellAttrs::EMPTY,
            palette: DEFAULT_PALETTE,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            tab_stops,
            auto_wrap: true,
            origin_mode: false,
            insert_mode: false,
            newline_mode: false,
            app_cursor_keys: false,
            app_keypad: false,
            reverse_screen: false,
            g0: Charset::Ascii,
            g1: Charset::Ascii,
            shift_out: false,
            parser: ParserState::Ground,
            csi_private: 0,
            csi_params: [0; MAX_CSI_PARAMS],
            csi_param_count: 0,
            csi_current: 0,
            csi_has_digit: false,
            osc_buf: Vec::new(),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            last_char: ' ',
            responses: Vec::new(),
            dirty_rows: vec![true; rows],
            full_redraw: true,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.cursor_col, self.cursor_row)
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible && self.scroll_offset == 0
    }

    pub fn reverse_screen(&self) -> bool {
        self.reverse_screen
    }

    pub fn palette(&self) -> &[(u8, u8, u8); 16] {
        &self.palette
    }

    pub fn app_cursor_keys(&self) -> bool {
        self.app_cursor_keys
    }

    pub fn app_keypad(&self) -> bool {
        self.app_keypad
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt.is_some()
    }

    pub fn needs_redraw(&self) -> bool {
        self.full_redraw || self.dirty_rows.iter().any(|&d| d)
    }

    pub fn is_row_dirty(&self, row: usize) -> bool {
        self.full_redraw || self.dirty_rows.get(row).copied().unwrap_or(false)
    }

    pub fn mark_all_dirty(&mut self) {
        self.full_redraw = true;
        self.dirty_rows.fill(true);
    }

    pub fn clear_dirty(&mut self) {
        self.full_redraw = false;
        self.dirty_rows.fill(false);
    }

    fn mark_row(&mut self, row: usize) {
        if let Some(slot) = self.dirty_rows.get_mut(row) {
            *slot = true;
        }
    }

    /// Take any queued terminal query replies (e.g., CPR `\x1b[r;cR`, DA `\x1b[?6c`).
    pub fn take_responses(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.responses)
    }

    /// Cell at visible viewport `(col, row)`, taking scrollback offset into account.
    pub fn visible_cell(&self, col: usize, row: usize) -> Cell {
        if col >= self.cols || row >= self.rows {
            return Cell::BLANK;
        }
        if self.scroll_offset == 0 {
            return self.cells[row * self.cols + col];
        }
        let sb_len = self.scrollback.len();
        let offset = self.scroll_offset.min(sb_len);
        if row < offset {
            let sb_idx = sb_len - offset + row;
            self.scrollback
                .get(sb_idx)
                .and_then(|line| line.get(col))
                .copied()
                .unwrap_or(Cell::BLANK)
        } else {
            let live_row = row - offset;
            self.cells[live_row * self.cols + col]
        }
    }

    /// Adjust scrollback viewport (`delta > 0` scrolls up into history, `< 0` scrolls down).
    pub fn scroll_view(&mut self, delta: isize) -> bool {
        if self.alt.is_some() {
            return false;
        }
        let max = self.scrollback.len();
        let next = if delta >= 0 {
            self.scroll_offset.saturating_add(delta as usize).min(max)
        } else {
            self.scroll_offset.saturating_sub(delta.unsigned_abs())
        };
        if next != self.scroll_offset {
            self.scroll_offset = next;
            self.mark_all_dirty();
            true
        } else {
            false
        }
    }

    /// Snap viewport back to the live bottom (e.g. on user keypress).
    pub fn snap_to_bottom(&mut self) -> bool {
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.mark_all_dirty();
            true
        } else {
            false
        }
    }

    /// Clear the active screen and move cursor to `(0, 0)` (used by console reset).
    pub fn clear_screen(&mut self) {
        self.scroll_offset = 0;
        let blank = Cell::blank_with_bg(self.bg);
        self.cells.fill(blank);
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
        self.mark_all_dirty();
    }

    /// Set colors directly (for early/kernel color helpers).
    pub fn set_ansi_colors(&mut self, fg_ansi: u8, bg_ansi: u8) {
        self.fg = ColorSpec::Indexed(fg_ansi);
        self.bg = ColorSpec::Indexed(bg_ansi);
    }

    /// Resize the terminal grid, preserving visible content where possible.
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(1);
        let new_rows = new_rows.max(1);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        let mut next = vec![Cell::BLANK; new_cols * new_rows];
        let copy_rows = self.rows.min(new_rows);
        let copy_cols = self.cols.min(new_cols);
        for r in 0..copy_rows {
            for c in 0..copy_cols {
                next[r * new_cols + c] = self.cells[r * self.cols + c];
            }
        }
        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = next;
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.pending_wrap = false;
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.tab_stops = vec![false; new_cols];
        for c in (8..new_cols).step_by(8) {
            self.tab_stops[c] = true;
        }
        self.dirty_rows = vec![true; new_rows];
        self.full_redraw = true;
    }

    /// Feed a slice of output bytes into the terminal emulator.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() && self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.mark_all_dirty();
        }
        for &byte in bytes {
            self.process_byte(byte);
        }
    }

    fn process_byte(&mut self, byte: u8) {
        // Handle ESC/OSC/DCS/CSI states before UTF-8 decoding.
        match self.parser {
            ParserState::OscString => {
                match byte {
                    0x07 => {
                        self.finish_osc();
                        self.parser = ParserState::Ground;
                    }
                    0x1b => self.parser = ParserState::OscEsc,
                    0x18 | 0x1a => {
                        self.osc_buf.clear();
                        self.parser = ParserState::Ground;
                    }
                    _ => {
                        if self.osc_buf.len() < 256 {
                            self.osc_buf.push(byte);
                        }
                    }
                }
                return;
            }
            ParserState::OscEsc => {
                if byte == b'\\' {
                    self.finish_osc();
                    self.parser = ParserState::Ground;
                } else {
                    self.osc_buf.clear();
                    self.parser = ParserState::Escape;
                    self.process_escape(byte);
                }
                return;
            }
            ParserState::DcsIgnore => {
                match byte {
                    0x1b => self.parser = ParserState::DcsEsc,
                    0x18 | 0x1a => self.parser = ParserState::Ground,
                    _ => {}
                }
                return;
            }
            ParserState::DcsEsc => {
                if byte == b'\\' {
                    self.parser = ParserState::Ground;
                } else {
                    self.parser = ParserState::DcsIgnore;
                }
                return;
            }
            _ => {}
        }

        // C0 controls execute immediately in Ground, Escape, and CSI states (VT500 rule).
        match byte {
            0x00 | 0x07 => return, // NUL / BEL
            0x08 => {
                self.backspace();
                return;
            }
            0x09 => {
                self.tab();
                return;
            }
            0x0a..=0x0c => {
                self.line_feed();
                if self.newline_mode {
                    self.carriage_return();
                }
                return;
            }
            0x0d => {
                self.carriage_return();
                return;
            }
            0x0e => {
                self.shift_out = true;
                return;
            }
            0x0f => {
                self.shift_out = false;
                return;
            }
            0x18 | 0x1a => {
                // CAN / SUB abort any active escape sequence.
                self.parser = ParserState::Ground;
                self.utf8_len = 0;
                self.utf8_expected = 0;
                return;
            }
            0x1b => {
                self.parser = ParserState::Escape;
                self.utf8_len = 0;
                self.utf8_expected = 0;
                return;
            }
            0x01..=0x06 | 0x10..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f => return,
            _ => {}
        }

        match self.parser {
            ParserState::Ground => self.process_ground(byte),
            ParserState::Escape => self.process_escape(byte),
            ParserState::EscapeIntermediate(inter) => {
                self.process_escape_intermediate(inter, byte);
            }
            ParserState::CsiEntry | ParserState::CsiParam => self.process_csi(byte),
            ParserState::CsiIgnore => {
                if (0x40..=0x7e).contains(&byte) {
                    self.parser = ParserState::Ground;
                }
            }
            ParserState::OscString
            | ParserState::OscEsc
            | ParserState::DcsIgnore
            | ParserState::DcsEsc => unreachable!(),
        }
    }

    fn process_ground(&mut self, byte: u8) {
        if byte < 0x80 {
            if self.utf8_expected > 0 {
                self.utf8_len = 0;
                self.utf8_expected = 0;
                self.put_char('\u{FFFD}');
            }
            let ch = self.map_charset(byte as char);
            self.put_char(ch);
            return;
        }
        if byte & 0xc0 == 0x80 {
            // UTF-8 continuation byte.
            if self.utf8_expected == 0 {
                self.put_char('\u{FFFD}');
                return;
            }
            self.utf8_buf[self.utf8_len as usize] = byte;
            self.utf8_len += 1;
            if self.utf8_len == self.utf8_expected {
                let len = self.utf8_len as usize;
                self.utf8_len = 0;
                self.utf8_expected = 0;
                let ch = core::str::from_utf8(&self.utf8_buf[..len])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{FFFD}');
                self.put_char(ch);
            }
        } else {
            // UTF-8 lead byte.
            if self.utf8_expected > 0 {
                self.utf8_len = 0;
                self.utf8_expected = 0;
                self.put_char('\u{FFFD}');
            }
            let expected = if byte & 0xe0 == 0xc0 {
                2
            } else if byte & 0xf0 == 0xe0 {
                3
            } else if byte & 0xf8 == 0xf0 {
                4
            } else {
                self.put_char('\u{FFFD}');
                return;
            };
            self.utf8_buf[0] = byte;
            self.utf8_len = 1;
            self.utf8_expected = expected;
        }
    }

    fn map_charset(&self, ch: char) -> char {
        let active = if self.shift_out { self.g1 } else { self.g0 };
        if active != Charset::DecGraphics {
            return ch;
        }
        match ch {
            '`' => '◆',
            'a' => '▒',
            'f' => '°',
            'g' => '±',
            'j' => '┘',
            'k' => '┐',
            'l' => '┌',
            'm' => '└',
            'n' => '┼',
            'q' => '─',
            't' => '├',
            'u' => '┤',
            'v' => '┴',
            'w' => '┬',
            'x' => '│',
            '~' => '·',
            other => other,
        }
    }

    fn put_char(&mut self, ch: char) {
        self.last_char = ch;
        if self.pending_wrap {
            if self.auto_wrap {
                self.cursor_col = 0;
                self.line_feed();
            }
            self.pending_wrap = false;
        }
        if self.insert_mode {
            self.insert_chars(1);
        }
        let idx = self.cursor_row * self.cols + self.cursor_col;
        self.cells[idx] = Cell {
            ch,
            fg: self.fg,
            bg: self.bg,
            attrs: self.attrs,
        };
        self.mark_row(self.cursor_row);
        if self.cursor_col + 1 < self.cols {
            self.cursor_col += 1;
        } else if self.auto_wrap {
            self.pending_wrap = true;
        }
    }

    fn backspace(&mut self) {
        self.pending_wrap = false;
        self.cursor_col = self.cursor_col.saturating_sub(1);
    }

    fn carriage_return(&mut self) {
        self.pending_wrap = false;
        self.cursor_col = 0;
    }

    fn tab(&mut self) {
        self.pending_wrap = false;
        for c in (self.cursor_col + 1)..self.cols {
            if self.tab_stops[c] {
                self.cursor_col = c;
                return;
            }
        }
        self.cursor_col = self.cols - 1;
    }

    fn line_feed(&mut self) {
        self.pending_wrap = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.pending_wrap = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_down(1);
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
        }
    }

    fn scroll_up(&mut self, count: usize) {
        let top = self.scroll_top;
        let bottom = self.scroll_bottom;
        let region = bottom - top + 1;
        let n = count.min(region);
        let blank = Cell::blank_with_bg(self.bg);

        // Push scrolled-off top rows into scrollback when scrolling the full screen on primary buffer.
        if top == 0 && bottom + 1 == self.rows && self.alt.is_none() {
            for r in 0..n {
                let start = r * self.cols;
                let line = self.cells[start..start + self.cols].to_vec();
                if self.scrollback.len() >= MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.scrollback.push_back(line);
            }
        }

        if n < region {
            let src = (top + n) * self.cols;
            let end = (bottom + 1) * self.cols;
            let dst = top * self.cols;
            self.cells.copy_within(src..end, dst);
        }
        let clear_start = (bottom + 1 - n) * self.cols;
        let clear_end = (bottom + 1) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
        for r in top..=bottom {
            self.mark_row(r);
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let top = self.scroll_top;
        let bottom = self.scroll_bottom;
        let region = bottom - top + 1;
        let n = count.min(region);
        let blank = Cell::blank_with_bg(self.bg);

        if n < region {
            let src = top * self.cols;
            let end = (bottom + 1 - n) * self.cols;
            let dst = (top + n) * self.cols;
            self.cells.copy_within(src..end, dst);
        }
        let clear_start = top * self.cols;
        let clear_end = (top + n) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
        for r in top..=bottom {
            self.mark_row(r);
        }
    }

    fn insert_chars(&mut self, count: usize) {
        let row_start = self.cursor_row * self.cols;
        let n = count.min(self.cols - self.cursor_col);
        let blank = Cell::blank_with_bg(self.bg);
        if self.cursor_col + n < self.cols {
            let src = row_start + self.cursor_col;
            let end = row_start + self.cols - n;
            let dst = row_start + self.cursor_col + n;
            self.cells.copy_within(src..end, dst);
        }
        self.cells[row_start + self.cursor_col..row_start + self.cursor_col + n].fill(blank);
        self.mark_row(self.cursor_row);
    }

    fn delete_chars(&mut self, count: usize) {
        let row_start = self.cursor_row * self.cols;
        let n = count.min(self.cols - self.cursor_col);
        let blank = Cell::blank_with_bg(self.bg);
        if self.cursor_col + n < self.cols {
            let src = row_start + self.cursor_col + n;
            let end = row_start + self.cols;
            let dst = row_start + self.cursor_col;
            self.cells.copy_within(src..end, dst);
        }
        self.cells[row_start + self.cols - n..row_start + self.cols].fill(blank);
        self.mark_row(self.cursor_row);
    }

    fn save_cursor(&mut self) {
        self.saved = SavedCursor {
            col: self.cursor_col,
            row: self.cursor_row,
            fg: self.fg,
            bg: self.bg,
            attrs: self.attrs,
            origin_mode: self.origin_mode,
            pending_wrap: self.pending_wrap,
            g0: self.g0,
            g1: self.g1,
            shift_out: self.shift_out,
        };
    }

    fn restore_cursor(&mut self) {
        let s = self.saved;
        self.cursor_col = s.col.min(self.cols - 1);
        self.cursor_row = s.row.min(self.rows - 1);
        self.fg = s.fg;
        self.bg = s.bg;
        self.attrs = s.attrs;
        self.origin_mode = s.origin_mode;
        self.pending_wrap = s.pending_wrap;
        self.g0 = s.g0;
        self.g1 = s.g1;
        self.shift_out = s.shift_out;
    }

    fn reset(&mut self) {
        self.alt = None;
        self.scroll_offset = 0;
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
        self.cursor_visible = true;
        self.saved = SavedCursor::default();
        self.fg = ColorSpec::DefaultFg;
        self.bg = ColorSpec::DefaultBg;
        self.attrs = CellAttrs::EMPTY;
        self.palette = DEFAULT_PALETTE;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.tab_stops.fill(false);
        for c in (8..self.cols).step_by(8) {
            self.tab_stops[c] = true;
        }
        self.auto_wrap = true;
        self.origin_mode = false;
        self.insert_mode = false;
        self.newline_mode = false;
        self.app_cursor_keys = false;
        self.app_keypad = false;
        self.reverse_screen = false;
        self.g0 = Charset::Ascii;
        self.g1 = Charset::Ascii;
        self.shift_out = false;
        self.cells.fill(Cell::BLANK);
        self.mark_all_dirty();
    }

    fn process_escape(&mut self, byte: u8) {
        match byte {
            b'[' => {
                self.parser = ParserState::CsiEntry;
                self.csi_private = 0;
                self.csi_param_count = 0;
                self.csi_current = 0;
                self.csi_has_digit = false;
            }
            b']' => {
                self.osc_buf.clear();
                self.parser = ParserState::OscString;
            }
            b'P' | b'^' | b'_' => {
                self.parser = ParserState::DcsIgnore;
            }
            b'(' | b')' | b'*' | b'+' | b'#' => {
                self.parser = ParserState::EscapeIntermediate(byte);
            }
            b'7' => {
                self.save_cursor();
                self.parser = ParserState::Ground;
            }
            b'8' => {
                self.restore_cursor();
                self.parser = ParserState::Ground;
            }
            b'D' => {
                self.line_feed();
                self.parser = ParserState::Ground;
            }
            b'E' => {
                self.carriage_return();
                self.line_feed();
                self.parser = ParserState::Ground;
            }
            b'H' => {
                self.tab_stops[self.cursor_col] = true;
                self.parser = ParserState::Ground;
            }
            b'M' => {
                self.reverse_index();
                self.parser = ParserState::Ground;
            }
            b'c' => {
                self.reset();
                self.parser = ParserState::Ground;
            }
            b'=' => {
                self.app_keypad = true;
                self.parser = ParserState::Ground;
            }
            b'>' => {
                self.app_keypad = false;
                self.parser = ParserState::Ground;
            }
            _ => {
                self.parser = ParserState::Ground;
            }
        }
    }

    fn process_escape_intermediate(&mut self, inter: u8, byte: u8) {
        match (inter, byte) {
            (b'(', b'0') => self.g0 = Charset::DecGraphics,
            (b'(', _) => self.g0 = Charset::Ascii,
            (b')', b'0') => self.g1 = Charset::DecGraphics,
            (b')', _) => self.g1 = Charset::Ascii,
            (b'#', b'8') => {
                // DECALN: fill screen with 'E'.
                self.cells.fill(Cell {
                    ch: 'E',
                    ..Cell::BLANK
                });
                self.mark_all_dirty();
            }
            _ => {}
        }
        self.parser = ParserState::Ground;
    }

    fn push_csi_param(&mut self) {
        if self.csi_param_count < MAX_CSI_PARAMS {
            self.csi_params[self.csi_param_count] = self.csi_current;
            self.csi_param_count += 1;
        }
        self.csi_current = 0;
        self.csi_has_digit = false;
    }

    fn process_csi(&mut self, byte: u8) {
        match byte {
            b'?' | b'>' | b'<' | b'=' if self.parser == ParserState::CsiEntry => {
                self.csi_private = byte;
                self.parser = ParserState::CsiParam;
            }
            b'0'..=b'9' => {
                self.parser = ParserState::CsiParam;
                self.csi_current = self
                    .csi_current
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
                self.csi_has_digit = true;
            }
            b';' | b':' => {
                self.parser = ParserState::CsiParam;
                self.push_csi_param();
            }
            0x20..=0x2f => {
                // Intermediate byte (e.g. CSI ... SP q); ignore final cleanly.
                self.parser = ParserState::CsiIgnore;
            }
            0x40..=0x7e => {
                if self.csi_has_digit || self.csi_param_count > 0 {
                    self.push_csi_param();
                }
                self.dispatch_csi(byte);
                self.parser = ParserState::Ground;
            }
            _ => {
                self.parser = ParserState::CsiIgnore;
            }
        }
    }

    fn param(&self, index: usize, default: usize) -> usize {
        if index < self.csi_param_count {
            let v = usize::from(self.csi_params[index]);
            if v == 0 { default } else { v }
        } else {
            default
        }
    }

    fn param_zero(&self, index: usize) -> usize {
        if index < self.csi_param_count {
            usize::from(self.csi_params[index])
        } else {
            0
        }
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        if self.csi_private == b'?' {
            self.dispatch_dec_private(final_byte);
            return;
        }
        if self.csi_private != 0 {
            if self.csi_private == b'>' && final_byte == b'c' {
                // Secondary DA
                self.responses.extend_from_slice(b"\x1b[>0;10;1c");
            }
            return;
        }

        match final_byte {
            b'A' => {
                // CUU: cursor up
                self.pending_wrap = false;
                let n = self.param(0, 1);
                let top = if self.cursor_row >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.cursor_row = self.cursor_row.saturating_sub(n).max(top);
            }
            b'B' | b'e' => {
                // CUD / VPR: cursor down
                self.pending_wrap = false;
                let n = self.param(0, 1);
                let bottom = if self.cursor_row <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows - 1
                };
                self.cursor_row = (self.cursor_row + n).min(bottom);
            }
            b'C' | b'a' => {
                // CUF / HPR: cursor forward
                self.pending_wrap = false;
                let n = self.param(0, 1);
                self.cursor_col = (self.cursor_col + n).min(self.cols - 1);
            }
            b'D' => {
                // CUB: cursor backward
                self.pending_wrap = false;
                let n = self.param(0, 1);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            b'E' => {
                // CNL: cursor next line
                self.pending_wrap = false;
                let n = self.param(0, 1);
                self.cursor_row = (self.cursor_row + n).min(self.rows - 1);
                self.cursor_col = 0;
            }
            b'F' => {
                // CPL: cursor previous line
                self.pending_wrap = false;
                let n = self.param(0, 1);
                self.cursor_row = self.cursor_row.saturating_sub(n);
                self.cursor_col = 0;
            }
            b'G' | b'`' => {
                // CHA / HPA: cursor horizontal absolute (1-based)
                self.pending_wrap = false;
                self.cursor_col = (self.param(0, 1) - 1).min(self.cols - 1);
            }
            b'd' => {
                // VPA: vertical line position absolute (1-based)
                self.pending_wrap = false;
                let row = self.param(0, 1) - 1;
                self.cursor_row = if self.origin_mode {
                    (self.scroll_top + row).min(self.scroll_bottom)
                } else {
                    row.min(self.rows - 1)
                };
            }
            b'H' | b'f' => {
                // CUP / HVP: cursor position (1-based row;col)
                self.pending_wrap = false;
                let row = self.param(0, 1) - 1;
                let col = self.param(1, 1) - 1;
                self.cursor_row = if self.origin_mode {
                    (self.scroll_top + row).min(self.scroll_bottom)
                } else {
                    row.min(self.rows - 1)
                };
                self.cursor_col = col.min(self.cols - 1);
            }
            b'J' => {
                // ED: erase in display
                let blank = Cell::blank_with_bg(self.bg);
                let cur = self.cursor_row * self.cols + self.cursor_col;
                match self.param_zero(0) {
                    0 => {
                        self.cells[cur..].fill(blank);
                        for r in self.cursor_row..self.rows {
                            self.mark_row(r);
                        }
                    }
                    1 => {
                        self.cells[..=cur].fill(blank);
                        for r in 0..=self.cursor_row {
                            self.mark_row(r);
                        }
                    }
                    2 => {
                        self.cells.fill(blank);
                        self.mark_all_dirty();
                    }
                    3 => {
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                        self.cells.fill(blank);
                        self.mark_all_dirty();
                    }
                    _ => {}
                }
            }
            b'K' => {
                // EL: erase in line
                let blank = Cell::blank_with_bg(self.bg);
                let row_start = self.cursor_row * self.cols;
                let row_end = row_start + self.cols;
                let cur = row_start + self.cursor_col;
                match self.param_zero(0) {
                    0 => self.cells[cur..row_end].fill(blank),
                    1 => self.cells[row_start..=cur].fill(blank),
                    2 => self.cells[row_start..row_end].fill(blank),
                    _ => return,
                }
                self.mark_row(self.cursor_row);
            }
            b'L' => {
                // IL: insert lines within scroll region
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    let saved_top = self.scroll_top;
                    self.scroll_top = self.cursor_row;
                    self.scroll_down(self.param(0, 1));
                    self.scroll_top = saved_top;
                }
            }
            b'M' => {
                // DL: delete lines within scroll region
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    let saved_top = self.scroll_top;
                    self.scroll_top = self.cursor_row;
                    self.scroll_up(self.param(0, 1));
                    self.scroll_top = saved_top;
                }
            }
            b'@' => {
                // ICH: insert blank characters
                self.pending_wrap = false;
                self.insert_chars(self.param(0, 1));
            }
            b'P' => {
                // DCH: delete characters
                self.pending_wrap = false;
                self.delete_chars(self.param(0, 1));
            }
            b'X' => {
                // ECH: erase characters
                self.pending_wrap = false;
                let n = self.param(0, 1).min(self.cols - self.cursor_col);
                let start = self.cursor_row * self.cols + self.cursor_col;
                self.cells[start..start + n].fill(Cell::blank_with_bg(self.bg));
                self.mark_row(self.cursor_row);
            }
            b'S' => self.scroll_up(self.param(0, 1)), // SU
            b'T' => self.scroll_down(self.param(0, 1)), // SD
            b'b' => {
                // REP: repeat preceding graphic character
                let ch = self.last_char;
                let n = self.param(0, 1).min(self.cols * self.rows);
                for _ in 0..n {
                    self.put_char(ch);
                }
            }
            b'g' => match self.param_zero(0) {
                0 => self.tab_stops[self.cursor_col] = false,
                3 => self.tab_stops.fill(false),
                _ => {}
            },
            b'h' | b'l' => {
                let set = final_byte == b'h';
                for i in 0..self.csi_param_count {
                    match self.csi_params[i] {
                        4 => self.insert_mode = set,
                        20 => self.newline_mode = set,
                        _ => {}
                    }
                }
            }
            b'm' => self.apply_sgr(),
            b'n' => match self.param_zero(0) {
                5 => self.responses.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let r = if self.origin_mode {
                        self.cursor_row.saturating_sub(self.scroll_top) + 1
                    } else {
                        self.cursor_row + 1
                    };
                    let c = self.cursor_col + 1;
                    self.responses
                        .extend_from_slice(format!("\x1b[{r};{c}R").as_bytes());
                }
                _ => {}
            },
            b'c' => {
                if self.param_zero(0) == 0 {
                    // Linux console primary DA (`u8=\E[?6c`).
                    self.responses.extend_from_slice(b"\x1b[?6c");
                }
            }
            b'r' => {
                // DECSTBM: set top and bottom scroll margins (1-based)
                let top = self.param(0, 1).saturating_sub(1);
                let bottom = self
                    .param(1, self.rows)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_col = 0;
                self.cursor_row = if self.origin_mode { self.scroll_top } else { 0 };
                self.pending_wrap = false;
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn dispatch_dec_private(&mut self, final_byte: u8) {
        if !matches!(final_byte, b'h' | b'l') {
            return;
        }
        let set = final_byte == b'h';
        for i in 0..self.csi_param_count {
            match self.csi_params[i] {
                1 => self.app_cursor_keys = set,
                5 => {
                    if self.reverse_screen != set {
                        self.reverse_screen = set;
                        self.mark_all_dirty();
                    }
                }
                6 => {
                    self.origin_mode = set;
                    self.cursor_col = 0;
                    self.cursor_row = if set { self.scroll_top } else { 0 };
                    self.pending_wrap = false;
                }
                7 => self.auto_wrap = set,
                25 => self.cursor_visible = set,
                47 | 1047 => {
                    if set {
                        self.enter_alt_screen(false);
                    } else {
                        self.leave_alt_screen(false);
                    }
                }
                1049 => {
                    if set {
                        self.enter_alt_screen(true);
                    } else {
                        self.leave_alt_screen(true);
                    }
                }
                _ => {}
            }
        }
    }

    fn enter_alt_screen(&mut self, save_cursor: bool) {
        if self.alt.is_some() {
            return;
        }
        if save_cursor {
            self.save_cursor();
        }
        let blank = vec![Cell::BLANK; self.cols * self.rows];
        let main_cells = core::mem::replace(&mut self.cells, blank);
        self.alt = Some(AltBuffer {
            cells: main_cells,
            cursor_col: self.cursor_col,
            cursor_row: self.cursor_row,
            pending_wrap: self.pending_wrap,
            saved: self.saved,
        });
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
        self.scroll_offset = 0;
        self.mark_all_dirty();
    }

    fn leave_alt_screen(&mut self, restore_cursor: bool) {
        let Some(alt) = self.alt.take() else {
            return;
        };
        self.cells = alt.cells;
        self.saved = alt.saved;
        if restore_cursor {
            self.restore_cursor();
        } else {
            self.cursor_col = alt.cursor_col.min(self.cols - 1);
            self.cursor_row = alt.cursor_row.min(self.rows - 1);
            self.pending_wrap = alt.pending_wrap;
        }
        self.mark_all_dirty();
    }

    fn apply_sgr(&mut self) {
        if self.csi_param_count == 0 {
            self.fg = ColorSpec::DefaultFg;
            self.bg = ColorSpec::DefaultBg;
            self.attrs = CellAttrs::EMPTY;
            return;
        }
        let mut i = 0;
        while i < self.csi_param_count {
            match self.csi_params[i] {
                0 => {
                    self.fg = ColorSpec::DefaultFg;
                    self.bg = ColorSpec::DefaultBg;
                    self.attrs = CellAttrs::EMPTY;
                }
                1 => self.attrs.insert(CellAttrs::BOLD),
                2 => self.attrs.insert(CellAttrs::DIM),
                4 => self.attrs.insert(CellAttrs::UNDERLINE),
                5 | 6 => self.attrs.insert(CellAttrs::BLINK),
                7 => self.attrs.insert(CellAttrs::REVERSE),
                8 => self.attrs.insert(CellAttrs::HIDDEN),
                21 | 22 => {
                    self.attrs.remove(CellAttrs::BOLD);
                    self.attrs.remove(CellAttrs::DIM);
                }
                24 => self.attrs.remove(CellAttrs::UNDERLINE),
                25 => self.attrs.remove(CellAttrs::BLINK),
                27 => self.attrs.remove(CellAttrs::REVERSE),
                28 => self.attrs.remove(CellAttrs::HIDDEN),
                30..=37 => self.fg = ColorSpec::Indexed((self.csi_params[i] - 30) as u8),
                38 => {
                    if let Some((color, consumed)) = self.parse_extended_color(i + 1) {
                        self.fg = color;
                        i += consumed;
                    }
                }
                39 => self.fg = ColorSpec::DefaultFg,
                40..=47 => self.bg = ColorSpec::Indexed((self.csi_params[i] - 40) as u8),
                48 => {
                    if let Some((color, consumed)) = self.parse_extended_color(i + 1) {
                        self.bg = color;
                        i += consumed;
                    }
                }
                49 => self.bg = ColorSpec::DefaultBg,
                90..=97 => self.fg = ColorSpec::Indexed((self.csi_params[i] - 90 + 8) as u8),
                100..=107 => self.bg = ColorSpec::Indexed((self.csi_params[i] - 100 + 8) as u8),
                _ => {}
            }
            i += 1;
        }
    }

    fn parse_extended_color(&self, start: usize) -> Option<(ColorSpec, usize)> {
        if start >= self.csi_param_count {
            return None;
        }
        match self.csi_params[start] {
            5 if start + 1 < self.csi_param_count => {
                let idx = (self.csi_params[start + 1] & 0xff) as u8;
                Some((ColorSpec::Indexed(idx), 2))
            }
            2 if start + 3 < self.csi_param_count => {
                let r = (self.csi_params[start + 1] & 0xff) as u8;
                let g = (self.csi_params[start + 2] & 0xff) as u8;
                let b = (self.csi_params[start + 3] & 0xff) as u8;
                Some((ColorSpec::Rgb(r, g, b), 4))
            }
            _ => None,
        }
    }

    fn finish_osc(&mut self) {
        // Linux console palette OSC: `]P<idx><rr><gg><bb>` (7 hex chars) and `]R` (reset).
        if self.osc_buf.as_slice() == b"R" {
            self.palette = DEFAULT_PALETTE;
            self.mark_all_dirty();
        } else if self.osc_buf.len() == 8 && self.osc_buf[0] == b'P' {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(idx), Some(r1), Some(r0), Some(g1), Some(g0), Some(b1), Some(b0)) = (
                hex(self.osc_buf[1]),
                hex(self.osc_buf[2]),
                hex(self.osc_buf[3]),
                hex(self.osc_buf[4]),
                hex(self.osc_buf[5]),
                hex(self.osc_buf[6]),
                hex(self.osc_buf[7]),
            ) {
                self.palette[idx as usize] = ((r1 << 4) | r0, (g1 << 4) | g0, (b1 << 4) | b0);
                self.mark_all_dirty();
            }
        }
        self.osc_buf.clear();
    }
}
