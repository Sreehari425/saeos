//! Per-domain IOVA (I/O Virtual Address) interval allocator.
//!
//! Allocates top-down below each device's `DmaConstraints::limit`, skipping:
//! - `[0, 1 MiB)` (null & low legacy guard window)
//! - `[0xFEE0_0000, 0xFEF0_0000)` (x86 Local APIC MSI aperture)
//! - Any firmware-reserved RMRR / IVMD unity regions.
//!
//! Top-down allocation guarantees `IOVA != physical_address` on normal RAM
//! layouts while satisfying device address limits, alignments, and boundaries.

use alloc::vec::Vec;

#[cfg(host_model)]
use crate::dma::{DmaConstraints, within_boundary};
#[cfg(not(host_model))]
use crate::mm::dma::{DmaConstraints, within_boundary};

pub const PAGE_SIZE: u64 = 4096;

/// Lowest IOVA ever handed out (keeps address 0 and legacy low RAM unmapped).
pub const MIN_IOVA: u64 = 0x0010_0000;

/// x86 Local APIC MSI interrupt window: must never be assigned as a DMA IOVA.
pub const MSI_WINDOW_START: u64 = 0xfee0_0000;
pub const MSI_WINDOW_END: u64 = 0xfef0_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreeRange {
    start: u64,
    end: u64,
}

/// Free-list interval allocator for a single IOMMU domain.
#[derive(Debug, Clone)]
pub struct IovaAllocator {
    /// Sorted, non-overlapping, non-adjacent free ranges `[start, end)`.
    free: Vec<FreeRange>,
    /// Maximum exclusive IOVA supported by this domain's address width.
    max_iova: u64,
}

impl IovaAllocator {
    /// Build an allocator for an IOMMU domain supporting `address_width` bits
    /// (typically 39 or 48).
    pub fn new(address_width: u8) -> Self {
        let clamped_bits = address_width.clamp(21, 57);
        let max_iova = 1u64 << clamped_bits;
        let mut allocator = Self {
            free: alloc::vec![FreeRange {
                start: MIN_IOVA,
                end: max_iova,
            }],
            max_iova,
        };
        allocator.reserve(MSI_WINDOW_START, MSI_WINDOW_END);
        allocator
    }

    pub fn max_iova(&self) -> u64 {
        self.max_iova
    }

    /// Remove `[start, end)` (page-rounded outward) from the free pool so it is
    /// never handed out by [`Self::alloc`].
    pub fn reserve(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let r_start = start & !(PAGE_SIZE - 1);
        let r_end = end.checked_next_multiple_of(PAGE_SIZE).unwrap_or(u64::MAX);
        if r_start >= r_end {
            return;
        }

        let mut next = Vec::with_capacity(self.free.len() + 1);
        for range in self.free.iter().copied() {
            if range.end <= r_start || range.start >= r_end {
                next.push(range);
            } else {
                if range.start < r_start {
                    next.push(FreeRange {
                        start: range.start,
                        end: r_start,
                    });
                }
                if r_end < range.end {
                    next.push(FreeRange {
                        start: r_end,
                        end: range.end,
                    });
                }
            }
        }
        self.free = next;
    }

    /// Allocate `pages` contiguous 4 KiB IOVA pages honoring `constraints`.
    /// Returns the page-aligned IOVA start address, or `None` if exhausted.
    pub fn alloc(&mut self, pages: usize, constraints: DmaConstraints) -> Option<u64> {
        if pages == 0
            || constraints.limit == 0
            || !constraints.alignment.is_power_of_two()
            || constraints.boundary.is_some_and(|b| !b.is_power_of_two())
        {
            return None;
        }
        let size = (pages as u64).checked_mul(PAGE_SIZE)?;
        if constraints.boundary.is_some_and(|b| size > b) {
            return None;
        }
        let align = constraints.alignment.max(PAGE_SIZE);
        let align_mask = align - 1;
        let limit = constraints.limit.min(self.max_iova);

        // Scan free ranges top-down so allocations land near the top of the
        // permitted window (never matching low physical RAM by accident).
        for index in (0..self.free.len()).rev() {
            let range = self.free[index];
            if range.start >= limit {
                continue;
            }
            let effective_end = range.end.min(limit);
            if effective_end < range.start.saturating_add(size) {
                continue;
            }

            let mut candidate = (effective_end - size) & !align_mask;
            // If `candidate..candidate + size` crosses a boundary window, step
            // down into the highest boundary window that fits below it.
            if let Some(boundary) = constraints.boundary
                && !within_boundary(candidate, size, boundary)
            {
                let window_end = (candidate + size) & !(boundary - 1);
                if window_end < size {
                    continue;
                }
                candidate = (window_end - size) & !align_mask;
                if !within_boundary(candidate, size, boundary) {
                    continue;
                }
            }

            if candidate < range.start {
                continue;
            }
            let alloc_end = candidate + size;

            // Split the selected free range around `[candidate, alloc_end)`.
            match (candidate > range.start, alloc_end < range.end) {
                (false, false) => {
                    self.free.remove(index);
                }
                (true, false) => {
                    self.free[index].end = candidate;
                }
                (false, true) => {
                    self.free[index].start = alloc_end;
                }
                (true, true) => {
                    self.free[index].end = candidate;
                    self.free.insert(
                        index + 1,
                        FreeRange {
                            start: alloc_end,
                            end: range.end,
                        },
                    );
                }
            }
            return Some(candidate);
        }

        None
    }

    /// Return `[start, start + pages * PAGE_SIZE)` to the free pool and coalesce
    /// with adjacent free ranges.
    pub fn free(&mut self, start: u64, pages: usize) {
        if pages == 0 {
            return;
        }
        let Some(size) = (pages as u64).checked_mul(PAGE_SIZE) else {
            return;
        };
        let Some(end) = start.checked_add(size) else {
            return;
        };
        debug_assert!(start.is_multiple_of(PAGE_SIZE));
        debug_assert!(start >= MIN_IOVA && end <= self.max_iova);

        let pos = self.free.partition_point(|range| range.start < start);
        let merge_prev = pos > 0 && self.free[pos - 1].end == start;
        let merge_next = pos < self.free.len() && end == self.free[pos].start;

        match (merge_prev, merge_next) {
            (true, true) => {
                self.free[pos - 1].end = self.free[pos].end;
                self.free.remove(pos);
            }
            (true, false) => {
                self.free[pos - 1].end = end;
            }
            (false, true) => {
                self.free[pos].start = start;
            }
            (false, false) => {
                self.free.insert(pos, FreeRange { start, end });
            }
        }
    }
}
