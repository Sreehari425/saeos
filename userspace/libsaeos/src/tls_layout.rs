//! Pure Variant II TLS block layout math (host- and Miri-tested).

pub const PAGE_SIZE: u64 = 4096;
pub const TCB_SIZE: u64 = 64;

/// Validated sizing parameters for a Variant II TLS allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsLayout {
    pub file_size: u64,
    pub block_size: u64,
    pub align: u64,
    pub total_map_size: u64,
}

impl TlsLayout {
    /// Validate `PT_TLS` parameters and compute the anonymous mapping size.
    ///
    /// Rejects non-power-of-two alignments (after treating `0` as `1`),
    /// `file_size > memory_size`, and arithmetic overflows. When `align > 4096`,
    /// pads `total_map_size` by `align` so the thread pointer can be aligned
    /// up inside the page-aligned mapping returned by `mmap`.
    pub const fn compute(file_size: u64, memory_size: u64, raw_align: u64) -> Option<Self> {
        if file_size > memory_size {
            return None;
        }
        let align = if raw_align == 0 { 1 } else { raw_align };
        if !align.is_power_of_two() {
            return None;
        }
        let align = if align < 8 { 8 } else { align };
        let Some(block_size) = memory_size.checked_next_multiple_of(align) else {
            return None;
        };
        let extra = if align > PAGE_SIZE { align } else { 0 };
        let Some(needed) = block_size.checked_add(TCB_SIZE) else {
            return None;
        };
        let Some(with_pad) = needed.checked_add(extra) else {
            return None;
        };
        let Some(total_map_size) = with_pad.checked_next_multiple_of(PAGE_SIZE) else {
            return None;
        };
        Some(Self {
            file_size,
            block_size,
            align,
            total_map_size,
        })
    }

    /// Compute the aligned Variant II thread pointer (`%fs` base) inside a
    /// page-aligned mapping starting at `base`.
    ///
    /// Guarantees:
    /// - `tp % self.align == 0`
    /// - `tp - self.block_size >= base`
    /// - `tp + TCB_SIZE <= base + self.total_map_size`
    pub const fn thread_pointer_for_base(&self, base: u64) -> Option<u64> {
        let Some(min_tp) = base.checked_add(self.block_size) else {
            return None;
        };
        let Some(tp) = min_tp.checked_next_multiple_of(self.align) else {
            return None;
        };
        let Some(end) = tp.checked_add(TCB_SIZE) else {
            return None;
        };
        let Some(map_end) = base.checked_add(self.total_map_size) else {
            return None;
        };
        if end > map_end {
            return None;
        }
        Some(tp)
    }
}
