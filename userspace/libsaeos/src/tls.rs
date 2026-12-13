//! Thread-local storage (x86_64 "variant II"):
//!
//! ```text
//! [ .tdata copy | .tbss zeroed ][ TCB: self pointer ]
//!                               ^ thread pointer = FS base
//! ```
//!
//! The linker resolves thread-locals as negative offsets from the thread
//! pointer (local-exec), so the block sits just below it, sized and aligned
//! as the program's `PT_TLS` header says. `%fs:0` holds the thread pointer
//! itself, as the ABI requires.

use crate::raw;
/// An allocated Variant II TLS region owned by a spawned thread.
#[derive(Clone, Copy)]
pub(crate) struct TlsBlock {
    pub base: u64,
    pub length: u64,
    pub thread_pointer: u64,
}

#[cfg(feature = "shared-libc")]
pub(crate) fn alloc_block() -> Option<TlsBlock> {
    let mut mapping = [0u64; 2];
    let thread_pointer = (crate::dynamic::api().alloc_tls)(mapping.as_mut_ptr()) as u64;
    (thread_pointer != 0).then_some(TlsBlock {
        base: mapping[0],
        length: mapping[1],
        thread_pointer,
    })
}

/// Release a TLS block previously returned by [`alloc_block`] after its thread
/// has exited.
pub(crate) fn free_block(block: TlsBlock) {
    #[cfg(feature = "runtime-test-hooks")]
    crate::test_hooks::mapping(-1);
    #[cfg(feature = "shared-libc")]
    (crate::dynamic::api().release_tls)(block.thread_pointer as usize);
    let _ = raw::munmap(block.base, block.length);
}

#[cfg(not(feature = "shared-libc"))]
pub(crate) use local::{alloc_block, init};

#[cfg(not(feature = "shared-libc"))]
mod local {
    use super::{TlsBlock, raw};
    use crate::startinfo::{AT_PHDR, AT_PHNUM, StartInfo};
    use crate::tls_layout::TlsLayout;
    use core::sync::atomic::{AtomicU64, Ordering};

    const PT_TLS: u32 = 7;
    const PROGRAM_HEADER_SIZE: u64 = 56;

    static TLS_TEMPLATE: AtomicU64 = AtomicU64::new(0);
    static TLS_FILE_SIZE: AtomicU64 = AtomicU64::new(0);
    static TLS_MEMORY_SIZE: AtomicU64 = AtomicU64::new(0);
    static TLS_ALIGN: AtomicU64 = AtomicU64::new(8);

    pub(crate) fn init(info: &StartInfo) {
        // The TLS template (address, file bytes, memory size, alignment).
        let (mut template, mut file_size, mut memory_size, mut align) = (0u64, 0u64, 0u64, 8u64);
        if let (Some(headers), Some(count)) = (info.aux(AT_PHDR), info.aux(AT_PHNUM)) {
            for index in 0..count {
                let header = (headers + index * PROGRAM_HEADER_SIZE) as *const u8;
                let field =
                    |offset: usize| unsafe { (header.add(offset) as *const u64).read_unaligned() };
                if unsafe { (header as *const u32).read_unaligned() } == PT_TLS {
                    template = field(16);
                    file_size = field(32);
                    memory_size = field(40);
                    align = field(48);
                }
            }
        }
        TLS_TEMPLATE.store(template, Ordering::Relaxed);
        TLS_FILE_SIZE.store(file_size, Ordering::Relaxed);
        TLS_MEMORY_SIZE.store(memory_size, Ordering::Relaxed);
        TLS_ALIGN.store(align, Ordering::Relaxed);

        let Some(block) = alloc_block() else {
            raw::write(2, b"libsaeos: cannot allocate thread-local storage\n");
            raw::exit_now(127);
        };
        raw::arch_prctl(raw::ARCH_SET_FS, block.thread_pointer);
    }

    /// Allocate and initialize a fresh Variant II TLS block from the saved `PT_TLS`
    /// template.
    pub(crate) fn alloc_block() -> Option<TlsBlock> {
        let template = TLS_TEMPLATE.load(Ordering::Relaxed);
        let file_size = TLS_FILE_SIZE.load(Ordering::Relaxed);
        let memory_size = TLS_MEMORY_SIZE.load(Ordering::Relaxed);
        let align = TLS_ALIGN.load(Ordering::Relaxed);

        let layout = TlsLayout::compute(file_size, memory_size, align)?;
        let mapped = raw::mmap_anonymous(
            0,
            layout.total_map_size,
            raw::PROT_READ | raw::PROT_WRITE,
            0,
        );
        if mapped <= 0 {
            return None;
        }
        let base = mapped as u64;
        let Some(thread_pointer) = layout.thread_pointer_for_base(base) else {
            let _ = raw::munmap(base, layout.total_map_size);
            return None;
        };
        unsafe {
            // The rest of the block is already zero (.tbss).
            if layout.file_size != 0 {
                core::ptr::copy_nonoverlapping(
                    template as *const u8,
                    (thread_pointer - layout.block_size) as *mut u8,
                    layout.file_size as usize,
                );
            }
            (thread_pointer as *mut u64).write(thread_pointer);
        }
        #[cfg(feature = "runtime-test-hooks")]
        crate::test_hooks::mapping(1);
        Some(TlsBlock {
            base,
            length: layout.total_map_size,
            thread_pointer,
        })
    }
}
