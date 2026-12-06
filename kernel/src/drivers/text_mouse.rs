use alloc::vec::Vec;

use super::mouse_packet::{LEFT, MIDDLE, Motion};

pub trait Screen {
    fn size(&self) -> (usize, usize);
    fn byte(&self, cell: usize) -> u8;
    fn invert(&mut self, cell: usize);
}

pub struct TextMouse {
    position: Option<(i32, i32)>,
    pointer: Option<usize>,
    selection: Option<(usize, usize)>,
    dragging: Option<usize>,
}

impl TextMouse {
    pub const fn new() -> Self {
        Self {
            position: None,
            pointer: None,
            selection: None,
            dragging: None,
        }
    }

    /// XOR the current overlay onto or off of the screen.
    pub fn overlay(&self, screen: &mut dyn Screen) {
        if let Some((start, end)) = self.range() {
            for cell in start..=end {
                screen.invert(cell);
            }
        }
        if let Some(pointer) = self.pointer
            && !self
                .range()
                .is_some_and(|(start, end)| (start..=end).contains(&pointer))
        {
            screen.invert(pointer);
        }
    }

    fn range(&self) -> Option<(usize, usize)> {
        self.selection.map(|(a, b)| (a.min(b), a.max(b)))
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.dragging = None;
    }

    pub fn motion(
        &mut self,
        screen: &mut dyn Screen,
        event: Motion,
        source: usize,
        previous: u8,
        clipboard: &mut Vec<u8>,
    ) -> bool {
        let (cols, rows) = screen.size();
        if cols == 0 || rows == 0 {
            return false;
        }
        let (width, height) = ((cols * 8) as i32, (rows * 16) as i32);
        let (x, y) = self.position.unwrap_or((width / 2, height / 2));
        let x = (x + i32::from(event.dx)).clamp(0, width - 1);
        let y = (y + i32::from(event.dy)).clamp(0, height - 1);
        let cell = y as usize / 16 * cols + x as usize / 8;
        let pressed = event.buttons & !previous;
        if self.pointer == Some(cell) && event.buttons == previous {
            self.position = Some((x, y));
            return false;
        }
        self.overlay(screen);
        self.position = Some((x, y));
        self.pointer = Some(cell);
        if pressed & LEFT != 0 {
            self.selection = Some((cell, cell));
            self.dragging = Some(source);
        }
        if self.dragging == Some(source) {
            if let Some((_, end)) = &mut self.selection {
                *end = cell;
            }
            if event.buttons & LEFT == 0 {
                self.dragging = None;
                if let Some((start, end)) = self.range() {
                    copy_selection(screen, cols, start, end, clipboard);
                }
            }
        }
        self.overlay(screen);
        pressed & MIDDLE != 0
    }

    pub fn disconnect(&mut self, screen: &mut dyn Screen, source: usize) {
        if self.dragging == Some(source) {
            self.overlay(screen);
            self.clear_selection();
            self.overlay(screen);
        }
    }
}

fn copy_selection(screen: &dyn Screen, cols: usize, start: usize, end: usize, out: &mut Vec<u8>) {
    const LIMIT: usize = super::tty::LINE_MAX - 1;
    out.clear();
    for row in start / cols..=end / cols {
        if row != start / cols {
            out.push(b'\n');
        }
        let first = start.max(row * cols);
        let last = end.min((row + 1) * cols - 1);
        let line_start = out.len();
        for cell in first..=last {
            if out.len() == LIMIT {
                break;
            }
            let byte = screen.byte(cell);
            out.push(if byte.is_ascii_control() { b' ' } else { byte });
        }
        if last % cols == cols - 1 {
            while out.len() > line_start && out.last() == Some(&b' ') {
                out.pop();
            }
        }
        if out.len() == LIMIT {
            break;
        }
    }
}
