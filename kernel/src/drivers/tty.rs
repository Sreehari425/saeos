//! Canonical ("cooked") `N_TTY` line discipline for physical TTYs and PTY slaves.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub const LINE_MAX: usize = 4096;

const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;
const CONTROL_C: u8 = 0x03;
const CONTROL_D: u8 = 0x04;
const CONTROL_R: u8 = 0x12;
const CONTROL_U: u8 = 0x15;
const CONTROL_V: u8 = 0x16;
const CONTROL_W: u8 = 0x17;
const ERASE_ECHO: &[u8] = b"\x08 \x08";

#[derive(Clone, Copy)]
pub(crate) struct CanonicalControls {
    pub erase: u8,
    pub kill: u8,
    pub eof: u8,
    pub eol: u8,
    pub reprint: u8,
    pub word_erase: u8,
    pub lnext: u8,
    pub eol2: u8,
    pub visual_erase: bool,
    pub visual_kill: bool,
    pub echo_kill_nl: bool,
    pub echo_ctl: bool,
    pub echo_nl: bool,
    pub iexten: bool,
    pub utf8: bool,
}

impl Default for CanonicalControls {
    fn default() -> Self {
        Self {
            erase: DELETE,
            kill: CONTROL_U,
            eof: CONTROL_D,
            eol: 0,
            reprint: CONTROL_R,
            word_erase: CONTROL_W,
            lnext: CONTROL_V,
            eol2: 0,
            visual_erase: true,
            visual_kill: true,
            echo_kill_nl: true,
            echo_ctl: true,
            echo_nl: false,
            iexten: true,
            utf8: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Record {
    /// A completed line and how much of it has been read.
    Line(Vec<u8>, usize),
    EndOfFile,
}

#[derive(Debug)]
pub struct LineDiscipline {
    /// The line being edited.
    line: Vec<u8>,
    /// How many columns each character of `line` was echoed as (a Tab is
    /// echoed as spaces to the next tab stop; `ECHOCTL` control chars are 2),
    /// so erasing takes back exactly what was drawn.
    widths: Vec<u8>,
    ready: VecDeque<Record>,
    echo_enabled: bool,
    /// `VLNEXT` (`^V`) was pressed: quote the very next input byte literally.
    pending_literal: bool,
}

impl Default for LineDiscipline {
    fn default() -> Self {
        Self::new()
    }
}

impl LineDiscipline {
    pub const fn new() -> Self {
        Self {
            line: Vec::new(),
            widths: Vec::new(),
            ready: VecDeque::new(),
            echo_enabled: true,
            pending_literal: false,
        }
    }

    pub fn echo(&self) -> bool {
        self.echo_enabled
    }

    pub fn set_echo(&mut self, enabled: bool) {
        self.echo_enabled = enabled;
    }

    pub fn is_literal_next(&self) -> bool {
        self.pending_literal
    }

    pub fn flush_input(&mut self) {
        self.line.clear();
        self.widths.clear();
        self.ready.clear();
        self.pending_literal = false;
    }

    /// Whether `read` has something to return.
    pub fn has_input(&self) -> bool {
        !self.ready.is_empty()
    }

    /// Total readable bytes across all completed canonical records (for `FIONREAD`).
    pub fn queued_bytes(&self) -> usize {
        self.ready
            .iter()
            .map(|record| match record {
                Record::Line(line, consumed) => line.len().saturating_sub(*consumed),
                Record::EndOfFile => 0,
            })
            .sum()
    }

    /// Erase the last character (a whole UTF-8 sequence when `utf8` is true). False if empty.
    fn erase_character(&mut self, echo: &mut Vec<u8>, visual: bool, utf8: bool) -> bool {
        let Some(mut last) = self.line.pop() else {
            return false;
        };
        if utf8 {
            // Continuation bytes are 0b10xx_xxxx: drop back to the start byte.
            while last & 0xc0 == 0x80 {
                match self.line.pop() {
                    Some(byte) => last = byte,
                    None => break,
                }
            }
        }
        let width = self.widths.pop().unwrap_or(1);
        if self.echo_enabled && visual {
            for _ in 0..width {
                echo.extend_from_slice(ERASE_ECHO);
            }
        }
        true
    }

    /// The column the next character is echoed at, counted from the start of the line.
    fn column(&self) -> usize {
        self.widths.iter().map(|&width| usize::from(width)).sum()
    }

    fn complete(&mut self) {
        let line = core::mem::take(&mut self.line);
        self.widths.clear();
        self.pending_literal = false;
        self.ready.push_back(Record::Line(line, 0));
    }

    fn echo_byte(byte: u8, echo_ctl: bool, echo: &mut Vec<u8>) -> u8 {
        if echo_ctl && (byte < 0x20 || byte == DELETE) && !matches!(byte, b'\n' | b'\r' | b'\t') {
            echo.push(b'^');
            echo.push(if byte == DELETE { b'?' } else { byte + 64 });
            2
        } else {
            echo.push(byte);
            1
        }
    }

    fn push_text(&mut self, byte: u8, echo: &mut Vec<u8>, controls: CanonicalControls) {
        if self.line.len() >= LINE_MAX - 1 {
            return;
        }
        if byte == b'\t' {
            let width = 8 - self.column() % 8;
            self.line.push(byte);
            self.widths.push(width as u8);
            if self.echo_enabled {
                echo.resize(echo.len() + width, b' ');
            }
            return;
        }
        self.line.push(byte);
        let is_cont = controls.utf8 && (byte & 0xc0 == 0x80);
        if self.echo_enabled {
            let w = Self::echo_byte(byte, controls.echo_ctl, echo);
            if !is_cont {
                self.widths.push(w);
            }
        } else if !is_cont {
            let w = if controls.echo_ctl
                && (byte < 0x20 || byte == DELETE)
                && !matches!(byte, b'\n' | b'\r' | b'\t')
            {
                2
            } else {
                1
            };
            self.widths.push(w);
        }
    }

    /// Physical-console helper (kept for host model unit tests).
    pub fn input(&mut self, byte: u8, echo: &mut Vec<u8>) {
        match byte {
            CONTROL_C => {
                self.line.clear();
                self.widths.clear();
                self.pending_literal = false;
                if self.echo_enabled {
                    echo.extend_from_slice(b"^C\n");
                }
            }
            b'\r' => self.input_canonical(b'\n', echo, CanonicalControls::default()),
            b'\n' | b'\t' | BACKSPACE | CONTROL_D | CONTROL_U | CONTROL_W | 0x20.. => {
                self.input_canonical(byte, echo, CanonicalControls::default())
            }
            _ => {}
        }
    }

    pub(crate) fn input_canonical(
        &mut self,
        byte: u8,
        echo: &mut Vec<u8>,
        controls: CanonicalControls,
    ) {
        if self.pending_literal {
            self.pending_literal = false;
            self.push_text(byte, echo, controls);
            return;
        }
        let matches = |control| control != 0 && byte == control;
        match byte {
            b'\n' => {
                self.line.push(byte);
                if self.echo_enabled || controls.echo_nl {
                    echo.push(byte);
                }
                self.complete();
            }
            _ if matches(controls.eol) || (controls.iexten && matches(controls.eol2)) => {
                self.push_text(byte, echo, controls);
                self.complete();
            }
            _ if controls.iexten && matches(controls.lnext) => {
                self.pending_literal = true;
                if self.echo_enabled && controls.echo_ctl {
                    echo.extend_from_slice(b"^\x08");
                }
            }
            _ if controls.iexten && matches(controls.reprint) => {
                if self.echo_enabled {
                    if controls.echo_ctl {
                        Self::echo_byte(byte, true, echo);
                    }
                    echo.push(b'\n');
                    let snapshot = self.line.clone();
                    let mut col = 0usize;
                    for b in snapshot {
                        if b == b'\t' {
                            let w = 8 - col % 8;
                            echo.resize(echo.len() + w, b' ');
                            col += w;
                        } else {
                            let w = Self::echo_byte(b, controls.echo_ctl, echo);
                            if !(controls.utf8 && (b & 0xc0 == 0x80)) {
                                col += usize::from(w);
                            }
                        }
                    }
                }
            }
            _ if matches(controls.erase) || (controls.erase == DELETE && byte == BACKSPACE) => {
                if self.erase_character(echo, controls.visual_erase, controls.utf8)
                    && !controls.visual_erase
                    && self.echo_enabled
                {
                    Self::echo_byte(byte, controls.echo_ctl, echo);
                }
            }
            _ if matches(controls.kill) => {
                let visual = controls.visual_kill && controls.visual_erase;
                while self.erase_character(echo, visual, controls.utf8) {}
                if self.echo_enabled && !visual {
                    Self::echo_byte(byte, controls.echo_ctl, echo);
                    if controls.echo_kill_nl {
                        echo.push(b'\n');
                    }
                }
            }
            _ if controls.iexten && matches(controls.word_erase) => {
                while self.line.last().is_some_and(|&b| b == b' ' || b == b'\t') {
                    self.erase_character(echo, controls.visual_erase, controls.utf8);
                }
                while self.line.last().is_some_and(|&b| b != b' ' && b != b'\t') {
                    self.erase_character(echo, controls.visual_erase, controls.utf8);
                }
            }
            _ if matches(controls.eof) && self.line.is_empty() => {
                self.ready.push_back(Record::EndOfFile);
            }
            _ if matches(controls.eof) => self.complete(),
            _ => self.push_text(byte, echo, controls),
        }
    }

    pub(crate) fn take_unread(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for record in self.ready.drain(..) {
            if let Record::Line(line, consumed) = record {
                bytes.extend_from_slice(&line[consumed..]);
            }
        }
        bytes.append(&mut self.line);
        self.widths.clear();
        self.pending_literal = false;
        bytes
    }

    pub(crate) fn queue_record(&mut self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.ready.push_back(Record::Line(bytes, 0));
        }
    }

    /// Copy from the oldest completed line into `buffer`: never more than
    /// one line per call, as a canonical-mode read. `Some(0)` is end of
    /// file; `None` means no line is complete yet.
    pub fn read(&mut self, buffer: &mut [u8]) -> Option<usize> {
        match self.ready.front_mut()? {
            Record::EndOfFile => {
                self.ready.pop_front();
                Some(0)
            }
            Record::Line(line, consumed) => {
                let count = (line.len() - *consumed).min(buffer.len());
                buffer[..count].copy_from_slice(&line[*consumed..*consumed + count]);
                *consumed += count;
                if *consumed == line.len() {
                    self.ready.pop_front();
                }
                Some(count)
            }
        }
    }
}
