//! Pure host-tested explicit-IOVA region table and quarantine state for
//! VFIO-lite IOMMU domains.
//!
//! Enforces:
//! - Page alignment, non-zero size, and overflow-free half-open intervals.
//! - Hardware IOMMU address-width bounds (`iova + size <= 1 << aw_bits`).
//! - Exclusion of the x86 Local APIC MSI aperture (`0xfee0_0000..0xfef0_0000`)
//!   and any firmware RMRR/IVMD reserved ranges.
//! - No overlapping user DMA mappings.
//! - Quarantine enforcement after a hardware DMA fault until explicitly cleared.

use super::iova::{MSI_WINDOW_END, MSI_WINDOW_START, PAGE_SIZE};
use alloc::vec::Vec;

#[cfg(host_model)]
use crate::dma::DmaAccess;
#[cfg(not(host_model))]
use crate::mm::dma::DmaAccess;

/// Errors returned by [`VfioRegionTable`] validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfioMapError {
    Unaligned,
    Empty,
    OutOfRange,
    ReservedOverlap,
    Overlap,
    NotFound,
    Quarantined,
}

/// One explicit-IOVA mapping installed in a VFIO domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfioRegion {
    pub iova: u64,
    pub size: u64,
    pub access: DmaAccess,
    pub user_vaddr: u64,
}

impl VfioRegion {
    pub const fn end(&self) -> u64 {
        self.iova.saturating_add(self.size)
    }

    pub const fn pages(&self) -> usize {
        (self.size / PAGE_SIZE) as usize
    }
}

/// Pure dynamic hardware Domain ID allocator for VFIO domains.
///
/// Tracks `next: u32` so exhausting `u16::MAX` cleanly returns `None` instead
/// of saturating and aliasing `65535`, and filters recycled IDs by `<= max_did`
/// so heterogeneous multi-unit systems never assign an out-of-range DID.
#[derive(Debug, Default)]
pub struct VfioDomainIdPool {
    next: u32,
    recycled: Vec<u16>,
}

impl VfioDomainIdPool {
    pub const fn new() -> Self {
        Self {
            next: 0,
            recycled: Vec::new(),
        }
    }

    /// Allocate a domain ID in `min_id..=max_did` (with `min_id >= 1`).
    pub fn alloc(&mut self, min_id: u16, max_did: u16) -> Option<u16> {
        if min_id == 0 || min_id > max_did {
            return None;
        }
        if let Some(pos) = self
            .recycled
            .iter()
            .position(|&id| id >= min_id && id <= max_did)
        {
            return Some(self.recycled.swap_remove(pos));
        }
        if self.next < u32::from(min_id) {
            self.next = u32::from(min_id);
        }
        if self.next > u32::from(max_did) {
            return None;
        }
        let id = self.next as u16;
        self.next += 1;
        Some(id)
    }

    /// Recycle a previously allocated domain ID (ignores `0` and duplicates).
    pub fn free(&mut self, domain_id: u16) {
        if domain_id != 0 && !self.recycled.contains(&domain_id) {
            self.recycled.push(domain_id);
        }
    }
}

/// Snapshot of a recorded DMA fault associated with a VFIO domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfioFaultRecord {
    pub address: u64,
    pub source_id: u16,
    pub reason: u8,
    pub is_write: bool,
}

fn ranges_overlap(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < b_end && b_start < a_end
}

/// Pure explicit-IOVA region tracker and fault/quarantine state for one VFIO domain.
#[derive(Debug)]
pub struct VfioRegionTable {
    aw_bits: u8,
    reserved: Vec<(u64, u64)>,
    regions: Vec<VfioRegion>,
    quarantined: bool,
    fault_count: u64,
    last_fault: Option<VfioFaultRecord>,
}

impl VfioRegionTable {
    pub fn new(aw_bits: u8, reserved_ranges: Vec<(u64, u64)>) -> Self {
        // Sanitize firmware reserved ranges: drop empty/inverted intervals and
        // align outward to 4 KiB page boundaries.
        let sanitized = reserved_ranges
            .into_iter()
            .filter_map(|(start, end)| {
                if start >= end {
                    return None;
                }
                let s = start & !(PAGE_SIZE - 1);
                let e = end.checked_next_multiple_of(PAGE_SIZE).unwrap_or(u64::MAX);
                (s < e).then_some((s, e))
            })
            .collect();
        Self {
            aw_bits: aw_bits.clamp(32, 57),
            reserved: sanitized,
            regions: Vec::new(),
            quarantined: false,
            fault_count: 0,
            last_fault: None,
        }
    }

    pub const fn aw_bits(&self) -> u8 {
        self.aw_bits
    }

    pub const fn iova_limit(&self) -> u64 {
        1u64 << self.aw_bits
    }

    pub const fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    pub const fn fault_count(&self) -> u64 {
        self.fault_count
    }

    pub const fn last_fault(&self) -> Option<VfioFaultRecord> {
        self.last_fault
    }

    pub fn regions(&self) -> &[VfioRegion] {
        &self.regions
    }

    pub fn total_mapped_pages(&self) -> usize {
        self.regions.iter().map(VfioRegion::pages).sum()
    }

    /// Record a hardware DMA fault and quarantine the domain against new mappings.
    pub fn record_fault(&mut self, fault: VfioFaultRecord) {
        self.fault_count = self.fault_count.saturating_add(1);
        self.last_fault = Some(fault);
        self.quarantined = true;
    }

    /// Clear quarantine after the device has been reset (`VFIO_RESET_DEVICE`).
    pub fn clear_quarantine(&mut self) {
        self.quarantined = false;
    }

    /// Validate that `region` can be inserted without actually inserting it.
    pub fn validate_insert(&self, region: VfioRegion) -> Result<(), VfioMapError> {
        if self.quarantined {
            return Err(VfioMapError::Quarantined);
        }
        if region.size == 0 || (!region.access.read && !region.access.write) {
            return Err(VfioMapError::Empty);
        }
        if (region.iova & (PAGE_SIZE - 1)) != 0
            || (region.size & (PAGE_SIZE - 1)) != 0
            || (region.user_vaddr & (PAGE_SIZE - 1)) != 0
        {
            return Err(VfioMapError::Unaligned);
        }
        let Some(end) = region.iova.checked_add(region.size) else {
            return Err(VfioMapError::OutOfRange);
        };
        if end > self.iova_limit() {
            return Err(VfioMapError::OutOfRange);
        }
        if ranges_overlap(region.iova, end, MSI_WINDOW_START, MSI_WINDOW_END) {
            return Err(VfioMapError::ReservedOverlap);
        }
        for &(res_start, res_end) in &self.reserved {
            if ranges_overlap(region.iova, end, res_start, res_end) {
                return Err(VfioMapError::ReservedOverlap);
            }
        }
        for existing in &self.regions {
            if ranges_overlap(region.iova, end, existing.iova, existing.end()) {
                return Err(VfioMapError::Overlap);
            }
        }
        Ok(())
    }

    /// Validate and insert `region` in sorted IOVA order.
    pub fn insert(&mut self, region: VfioRegion) -> Result<(), VfioMapError> {
        self.validate_insert(region)?;
        let pos = self
            .regions
            .partition_point(|existing| existing.iova < region.iova);
        self.regions.insert(pos, region);
        Ok(())
    }

    /// Remove an exact `(iova, size)` region previously inserted.
    pub fn remove(&mut self, iova: u64, size: u64) -> Result<VfioRegion, VfioMapError> {
        if size == 0 {
            return Err(VfioMapError::Empty);
        }
        if (iova & (PAGE_SIZE - 1)) != 0 || (size & (PAGE_SIZE - 1)) != 0 {
            return Err(VfioMapError::Unaligned);
        }
        let pos = self
            .regions
            .iter()
            .position(|existing| existing.iova == iova && existing.size == size)
            .ok_or(VfioMapError::NotFound)?;
        Ok(self.regions.remove(pos))
    }

    /// Remove and return every active mapping (used on domain teardown).
    pub fn drain_all(&mut self) -> Vec<VfioRegion> {
        core::mem::take(&mut self.regions)
    }
}
