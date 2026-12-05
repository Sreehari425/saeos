//! Shared range planner for boot validation and page-table installation.
//!
//! This module does not touch page tables or CPU state.

use crate::boot::boot_info::{PhysicalMemoryKind, PhysicalMemoryMap};

include!("mapping_step.rs");

pub const PAGE_SIZE: u64 = 4096;
pub const TWO_MIB: u64 = 1 << 21;
pub const GIGABYTE: u64 = 1 << 30;
pub const FOUR_LEVEL_LIMIT: u64 = 1 << 47;
pub const KERNEL_VIRT_BASE: u64 = 0xffff_8000_0000_0000;
pub const MAX_CHUNKS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingError {
    EmptyRange,
    NonCanonicalRange,
    TooManyChunks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSize {
    OneGiB,
    TwoMiB,
    FourKiB,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappingChunk {
    pub physical_start: u64,
    pub virtual_start: u64,
    pub size: u64,
    pub page_size: PageSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappingPlan {
    pub chunks: [MappingChunk; MAX_CHUNKS],
    pub count: usize,
}

impl MappingPlan {
    pub const fn empty() -> Self {
        Self {
            chunks: [MappingChunk {
                physical_start: 0,
                virtual_start: 0,
                size: 0,
                page_size: PageSize::FourKiB,
            }; MAX_CHUNKS],
            count: 0,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &MappingChunk> {
        self.chunks[..self.count].iter()
    }
}

// The caller has established that physical < FOUR_LEVEL_LIMIT.
fn virtual_start(physical: u64, direct: bool) -> u64 {
    mapping_address!(physical, direct)
}

pub fn direct_virtual_address(physical: u64) -> Option<u64> {
    (physical < FOUR_LEVEL_LIMIT).then(|| virtual_start(physical, true))
}

pub fn identity_virtual_address(physical: u64) -> Option<u64> {
    (physical < FOUR_LEVEL_LIMIT).then(|| virtual_start(physical, false))
}

/// Stream chunks without allocating or applying the diagnostic plan's size cap.
pub(crate) fn range_chunks(
    start: u64,
    end: u64,
    direct: bool,
    kind: PhysicalMemoryKind,
    gigabyte_pages: bool,
) -> Result<impl Iterator<Item = MappingChunk>, MappingError> {
    if start >= end {
        return Err(MappingError::EmptyRange);
    }
    if end > FOUR_LEVEL_LIMIT {
        return Err(MappingError::NonCanonicalRange);
    }

    let mut physical = start;
    Ok(core::iter::from_fn(move || {
        if physical >= end {
            return None;
        }
        let (next, virtual_start, size, page_size) = mapping_step!(
            physical,
            end,
            direct,
            (kind == PhysicalMemoryKind::Mmio),
            gigabyte_pages,
            PageSize::OneGiB,
            PageSize::TwoMiB,
            PageSize::FourKiB
        );
        let chunk = MappingChunk {
            physical_start: physical,
            virtual_start,
            size,
            page_size,
        };
        physical = next;
        Some(chunk)
    }))
}

pub fn plan_range(
    start: u64,
    end: u64,
    direct: bool,
    kind: PhysicalMemoryKind,
    gigabyte_pages: bool,
) -> Result<MappingPlan, MappingError> {
    let mut plan = MappingPlan::empty();
    for chunk in range_chunks(start, end, direct, kind, gigabyte_pages)? {
        if plan.count == MAX_CHUNKS {
            return Err(MappingError::TooManyChunks);
        }
        plan.chunks[plan.count] = chunk;
        plan.count += 1;
    }
    Ok(plan)
}

/// Policy check that does not materialize a 128 KiB chunk table on the stack.
pub fn check_memory_map(
    map: &PhysicalMemoryMap,
    direct: bool,
    gigabyte_pages: bool,
) -> Result<(), MappingError> {
    let mut count = 0usize;
    for region in map.regions[..map.count].iter().filter(|region| {
        matches!(
            region.kind,
            PhysicalMemoryKind::Usable
                | PhysicalMemoryKind::AcpiReclaimable
                | PhysicalMemoryKind::AcpiNvs
                | PhysicalMemoryKind::Runtime
                | PhysicalMemoryKind::Mmio
        )
    }) {
        for _ in range_chunks(
            region.start,
            region.end(),
            direct,
            region.kind,
            gigabyte_pages,
        )? {
            count += 1;
            if count > MAX_CHUNKS {
                return Err(MappingError::TooManyChunks);
            }
        }
    }
    Ok(())
}

pub fn plan_memory_map(
    map: &PhysicalMemoryMap,
    direct: bool,
    gigabyte_pages: bool,
) -> Result<MappingPlan, MappingError> {
    let mut combined = MappingPlan::empty();
    for region in map.regions[..map.count].iter().filter(|region| {
        matches!(
            region.kind,
            PhysicalMemoryKind::Usable
                | PhysicalMemoryKind::AcpiReclaimable
                | PhysicalMemoryKind::AcpiNvs
                | PhysicalMemoryKind::Runtime
                | PhysicalMemoryKind::Mmio
        )
    }) {
        for chunk in range_chunks(
            region.start,
            region.end(),
            direct,
            region.kind,
            gigabyte_pages,
        )? {
            if combined.count == MAX_CHUNKS {
                return Err(MappingError::TooManyChunks);
            }
            combined.chunks[combined.count] = chunk;
            combined.count += 1;
        }
    }
    Ok(combined)
}

/// Complete, nonzero frames in a usable boot descriptor, clipped to tracked RAM.
pub(crate) fn boot_usable_frames(start: u64, end: u64, frame_count: u64) -> core::ops::Range<u64> {
    start.max(PAGE_SIZE).div_ceil(PAGE_SIZE)..(end / PAGE_SIZE).min(frame_count)
}

pub fn usable_region_contains(map: &PhysicalMemoryMap, frame: u64) -> bool {
    map.usable()
        .any(|region| frame >= region.start && frame.saturating_add(PAGE_SIZE) <= region.end())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::boot::boot_info::{PhysicalMemoryKind, PhysicalMemoryRegion};

    fn region(start: u64, length: u64, kind: PhysicalMemoryKind) -> PhysicalMemoryRegion {
        PhysicalMemoryRegion {
            start,
            length,
            kind,
        }
    }

    #[test]
    fn streaming_mmio_ranges_have_no_diagnostic_chunk_cap() {
        let end = (MAX_CHUNKS as u64 + 1) * PAGE_SIZE;
        let kind = PhysicalMemoryKind::Mmio;
        let chunks = range_chunks(0, end, true, kind, true).unwrap();
        assert_eq!(chunks.count(), MAX_CHUNKS + 1);
        assert!(matches!(
            plan_range(0, end, true, kind, true),
            Err(MappingError::TooManyChunks)
        ));
    }

    #[test]
    fn direct_map_and_canonical_limits() {
        assert_eq!(
            direct_virtual_address(0x1234),
            Some(KERNEL_VIRT_BASE + 0x1234)
        );
        assert_eq!(direct_virtual_address(1 << 47), None);
        assert_eq!(identity_virtual_address(1 << 47), None);
    }

    #[test]
    fn large_pages_split_at_alignment_and_holes() {
        let mut map = PhysicalMemoryMap::empty();
        map.push(region(0, 512 * GIGABYTE, PhysicalMemoryKind::Usable));
        map.push(region(
            512 * GIGABYTE,
            GIGABYTE,
            PhysicalMemoryKind::Reserved,
        ));
        map.push(region(513 * GIGABYTE, GIGABYTE, PhysicalMemoryKind::Usable));
        let plan = plan_memory_map(&map, true, true).unwrap();
        assert!(plan.iter().any(|chunk| chunk.page_size == PageSize::OneGiB));
        assert!(
            plan.iter()
                .all(|chunk| chunk.physical_start < 512 * GIGABYTE
                    || chunk.physical_start >= 513 * GIGABYTE)
        );
    }

    #[test]
    fn mmio_is_always_four_kib() {
        let plan = plan_range(
            0x1_0000,
            0x1_0000 + TWO_MIB,
            true,
            PhysicalMemoryKind::Mmio,
            true,
        )
        .unwrap();
        assert_eq!(plan.count, 512);
        assert!(
            plan.iter()
                .all(|chunk| chunk.page_size == PageSize::FourKiB)
        );
    }

    #[test]
    fn rejects_ranges_above_four_level_coverage() {
        assert_eq!(
            plan_range(
                FOUR_LEVEL_LIMIT - PAGE_SIZE,
                FOUR_LEVEL_LIMIT + PAGE_SIZE,
                true,
                PhysicalMemoryKind::Usable,
                true
            ),
            Err(MappingError::NonCanonicalRange)
        );
    }

    #[test]
    fn high_memory_and_firmware_identity_cases_remain_supported() {
        let relocated_image = plan_range(
            4 * GIGABYTE,
            4 * GIGABYTE + TWO_MIB,
            true,
            PhysicalMemoryKind::Reserved,
            true,
        )
        .unwrap();
        assert_eq!(
            relocated_image.chunks[0].virtual_start,
            KERNEL_VIRT_BASE + 4 * GIGABYTE
        );

        let firmware = plan_range(
            1 * GIGABYTE,
            1 * GIGABYTE + PAGE_SIZE,
            false,
            PhysicalMemoryKind::Mmio,
            true,
        )
        .unwrap();
        assert_eq!(firmware.chunks[0].virtual_start, 1 * GIGABYTE);
    }

    #[test]
    fn allocator_usable_frame_check_excludes_reserved_holes() {
        let mut map = PhysicalMemoryMap::empty();
        map.push(region(0, GIGABYTE, PhysicalMemoryKind::Usable));
        map.push(region(GIGABYTE, PAGE_SIZE, PhysicalMemoryKind::Reserved));
        assert!(usable_region_contains(&map, 0x2000));
        assert!(!usable_region_contains(&map, GIGABYTE));
    }
}
