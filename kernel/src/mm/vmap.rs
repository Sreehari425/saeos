//! Contiguous kernel virtual mappings for non-contiguous physical frames
//! (scatter-gather DMA buffers).
//!
//! Uses the fixed `layout::DMA_VMAP_BASE .. +DMA_VMAP_SIZE` window inside
//! shared kernel PML4 slot 384 so mapped slices are visible in every address
//! space. The interval allocator (`VmapAllocator`) is pure and host-tested.

use alloc::vec::Vec;

const PAGE_SIZE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: u64,
    end: u64,
}

/// Coalescing page-granularity virtual-address allocator for `DMA_VMAP`.
#[derive(Debug, Clone)]
pub struct VmapAllocator {
    base: u64,
    limit: u64,
    free: Vec<Span>,
}

impl VmapAllocator {
    pub fn new(base: u64, size: u64) -> Self {
        let mut free = Vec::new();
        let aligned_base = base.next_multiple_of(PAGE_SIZE);
        let aligned_end = base.saturating_add(size) & !(PAGE_SIZE - 1);
        if aligned_end > aligned_base {
            free.push(Span {
                start: aligned_base,
                end: aligned_end,
            });
        }
        Self {
            base: aligned_base,
            limit: aligned_end,
            free,
        }
    }

    /// Allocate `pages` contiguous 4 KiB virtual pages.
    pub fn alloc(&mut self, pages: usize) -> Option<u64> {
        if pages == 0 {
            return None;
        }
        let bytes = (pages as u64).checked_mul(PAGE_SIZE)?;
        for idx in 0..self.free.len() {
            let span = self.free[idx];
            if span.end - span.start >= bytes {
                let start = span.start;
                if span.start + bytes == span.end {
                    self.free.remove(idx);
                } else {
                    self.free[idx].start = span.start + bytes;
                }
                return Some(start);
            }
        }
        None
    }

    /// Return `pages` contiguous pages starting at `start`, coalescing with
    /// adjacent free spans.
    pub fn free(&mut self, start: u64, pages: usize) {
        if pages == 0 {
            return;
        }
        let Some(bytes) = (pages as u64).checked_mul(PAGE_SIZE) else {
            return;
        };
        let end = start.saturating_add(bytes);
        debug_assert!(start >= self.base && end <= self.limit);
        debug_assert!(start.is_multiple_of(PAGE_SIZE));

        let pos = self.free.partition_point(|span| span.start < start);
        self.free.insert(pos, Span { start, end });

        // Merge with next span if contiguous.
        if pos + 1 < self.free.len() && self.free[pos].end == self.free[pos + 1].start {
            self.free[pos].end = self.free[pos + 1].end;
            self.free.remove(pos + 1);
        }
        // Merge with previous span if contiguous.
        if pos > 0 && self.free[pos - 1].end == self.free[pos].start {
            self.free[pos - 1].end = self.free[pos].end;
            self.free.remove(pos);
        }
    }

    pub fn free_pages(&self) -> usize {
        self.free
            .iter()
            .map(|span| ((span.end - span.start) / PAGE_SIZE) as usize)
            .sum()
    }
}

#[cfg(not(host_model))]
mod kernel {
    use super::{PAGE_SIZE, VmapAllocator};
    use crate::mm::frame::{PhysAddr, PhysFrame, VirtAddr};
    use crate::mm::{layout, paging};
    use crate::sync::IrqSpinMutex;

    static ALLOCATOR: IrqSpinMutex<Option<VmapAllocator>> = IrqSpinMutex::new(None);

    fn with_allocator<R>(f: impl FnOnce(&mut VmapAllocator) -> R) -> R {
        let mut guard = ALLOCATOR.lock();
        let alloc = guard.get_or_insert_with(|| {
            VmapAllocator::new(layout::DMA_VMAP_BASE, layout::DMA_VMAP_SIZE)
        });
        f(alloc)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum VmapError {
        Empty,
        OutOfVirtualSpace,
        MapFailed,
    }

    /// Map an arbitrary slice of physical frames contiguously into `DMA_VMAP`.
    pub fn map_frames(frames: &[PhysFrame]) -> Result<VirtAddr, VmapError> {
        if frames.is_empty() {
            return Err(VmapError::Empty);
        }
        let pages = frames.len();
        let base =
            with_allocator(|alloc| alloc.alloc(pages)).ok_or(VmapError::OutOfVirtualSpace)?;

        for (index, &frame) in frames.iter().enumerate() {
            let va = VirtAddr(base + (index as u64) * PAGE_SIZE);
            if paging::map_page(va, PhysAddr(frame.0), paging::PageFlags::WRITABLE).is_err() {
                for rollback in 0..index {
                    let _ = paging::unmap_page(VirtAddr(base + (rollback as u64) * PAGE_SIZE));
                }
                with_allocator(|alloc| alloc.free(base, pages));
                return Err(VmapError::MapFailed);
            }
        }
        Ok(VirtAddr(base))
    }

    /// Unmap `pages` previously mapped at `base` and release the virtual span.
    /// Does NOT free the underlying physical frames.
    pub fn unmap_frames(base: VirtAddr, pages: usize) {
        for index in 0..pages {
            let va = VirtAddr(base.0 + (index as u64) * PAGE_SIZE);
            let _ = paging::unmap_page(va);
        }
        with_allocator(|alloc| alloc.free(base.0, pages));
    }
}

#[cfg(not(host_model))]
pub use kernel::*;
