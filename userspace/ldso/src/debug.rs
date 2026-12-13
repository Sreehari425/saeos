//! All diagnostics run under the loader lock (or single-threaded at startup).
use super::*;
use core::{
    cell::Cell,
    fmt::{self, Write},
};

pub const NAMESPACES: u16 = 256;
pub const AUDIT: u16 = 128;
pub const VERSIONS: u16 = 64;
pub const LIBS: u16 = 1;
pub const FILES: u16 = 2;
pub const RELOC: u16 = 4;
pub const SYMBOLS: u16 = 8;
pub const BINDINGS: u16 = 16;
pub const STATISTICS: u16 = 32;

struct Line([u8; 1024], usize);
impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = s.len().min(self.0.len() - 1 - self.1);
        for &b in &s.as_bytes()[..n] {
            self.0[self.1] = if b.is_ascii_control() { b'?' } else { b };
            self.1 += 1;
        }
        Ok(())
    }
}
fn emit(args: fmt::Arguments) {
    let mut line = Line([0; 1024], 0);
    let _ = write!(line, "[ld.so] {args}");
    line.0[line.1] = b'\n';
    call(1, 2, line.0.as_ptr() as usize, line.1 + 1);
}

#[derive(Default)]
pub struct Debug {
    pub mask: u16,
    warned: bool,
    pub inspections: usize,
    pub indexes: Cell<usize>,
    pub loaded: usize,
    pub unloaded: usize,
    pub ordinary: usize,
    pub eager: usize,
    pub deferred: usize,
    pub published: usize,
    pub repeated: usize,
    pub promoted: usize,
    pub entries: usize,
    pub lookups: Cell<usize>,
    pub failed: Cell<usize>,
    pub startup_ns: u64,
    pub resolver_ns: u64,
    pub bloom: Cell<usize>,
    pub candidates: Cell<usize>,
    pub comparisons: Cell<usize>,
    pub mismatches: Cell<usize>,
    pub scopes: usize,
    pub reused: usize,
    pub validation_ns: u64,
    pub resolver_allocs: usize,
}
impl Debug {
    pub fn configure(&mut self, list: &str) {
        for name in
            list.split(|c: char| c == ',' || c == ':' || c.is_ascii_whitespace() || c == '\x0b')
        {
            self.mask |= match name {
                "" => 0,
                "libs" => LIBS,
                "files" => FILES,
                "reloc" => RELOC,
                "symbols" => SYMBOLS,
                "bindings" => BINDINGS,
                "audit" => AUDIT,
                "versions" => VERSIONS,
                "statistics" => STATISTICS,
                "namespaces" => NAMESPACES,
                "all" => u16::MAX,
                "help" => {
                    emit(format_args!(
                        "LD_DEBUG categories: libs files reloc symbols bindings statistics versions audit namespaces all help"
                    ));
                    exit(0)
                }
                _ => {
                    if !self.warned {
                        emit(format_args!("unknown LD_DEBUG category {name}"));
                        self.warned = true;
                    }
                    0
                }
            };
        }
    }
    pub fn log(&self, category: u16, args: fmt::Arguments) {
        if self.mask & category != 0 {
            emit(args)
        }
    }
    pub fn enabled(&self, bit: u16) -> bool {
        self.mask & bit != 0
    }
    pub fn statistics(&self) -> bool {
        self.mask & STATISTICS != 0
    }
    pub fn time(&self) -> u64 {
        if !self.statistics() {
            return 0;
        }
        let mut ts = [0u64; 2];
        if call(228, 1, ts.as_mut_ptr() as usize, 0) != 0 {
            return 0;
        }
        ts[0] * 1_000_000_000 + ts[1]
    }
    pub fn summary(&self, phase: &str, objects: &[object::Object]) {
        if !self.statistics() {
            return;
        }
        let outstanding: usize = objects
            .iter()
            .map(|o| o.slots.iter().filter(|s| s.bound.is_none()).count())
            .sum();
        emit(format_args!(
            "statistics: {phase} loaded={} unloaded={} ordinary={} plt={} eager={} deferred={} published={} repeated={} promoted={} entries={} lookups={} failed={} outstanding={outstanding} startup_ns={} resolver_ns={} scopes={} reused={} resolver_allocs={} bloom={} candidates={} comparisons={} mismatches={} validation_ns={} allocations={}",
            self.loaded,
            self.unloaded,
            self.ordinary,
            self.eager + self.deferred,
            self.eager,
            self.deferred,
            self.published,
            self.repeated,
            self.promoted,
            self.entries,
            self.lookups.get(),
            self.failed.get(),
            self.startup_ns,
            self.resolver_ns,
            self.scopes,
            self.reused,
            self.resolver_allocs,
            self.bloom.get(),
            self.candidates.get(),
            self.comparisons.get(),
            self.mismatches.get(),
            self.validation_ns,
            TOTAL.load(Ordering::Relaxed)
        ));
    }
}
