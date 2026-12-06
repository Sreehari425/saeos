//! DMA buffers: memory a device reads and writes by itself.
//!
//! ```text
//! DmaBuffer::new(len, constraints)
//!   plan:   the smallest buddy block that holds `len`, meets the alignment
//!           and does not cross the boundary          (pure, host-tested)
//!   frames: frame::alloc_contiguous_in_range(order, below the limit), zeroed
//!   CPU:    as_slice / as_mut_slice    (the direct map)
//!   device: device_address()           (a DmaAddress, never a VirtAddr)
//! ```
//!
//! A device does not use the CPU's page tables, so it must be given the
//! *physical* address. Handing it a virtual address is the classic DMA bug:
//! the device writes into whatever RAM happens to sit there. The device
//! side is therefore its own type, [`DmaAddress`], with no conversion from
//! a virtual address. Without an IOMMU it is the physical address.
//!
//! Devices limit what they can reach (a 32-bit device: below 4 GiB) and
//! some cannot cross certain boundaries in one transfer (64 KiB for ISA
//! DMA). Buddy blocks are naturally aligned to their size, so a block no
//! larger than a power-of-two boundary can never cross it, and alignment
//! up to the block size comes for free.
//!
//! x86 DMA is cache-coherent: devices snoop the CPU caches, so buffers stay
//! in the ordinary write-back direct map (uncached would be slower and
//! would hide ordering bugs rather than fix them). [`DmaBuffer::sync_for_device`]
//! and [`DmaBuffer::sync_for_cpu`] are fences that mark who owns the buffer.
//! Before dropping a buffer, its driver must stop the device or wait for
//! completion so the device cannot access frames returned to the allocator.
//! The rule: the CPU leaves a buffer alone while the device owns it, and a
//! buffer is only dropped once the device has stopped using it.

const PAGE_SIZE: u64 = 4096;
/// The buddy allocator's largest block (`2^MAX_ORDER` pages).
const MAX_ORDER: usize = 18;

/// What a device can reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaConstraints {
    /// The buffer must end at or below this physical address.
    pub limit: u64,
    /// Required alignment of the start (a power of two).
    pub alignment: u64,
    /// The buffer must not cross a multiple of this (a power of two).
    pub boundary: Option<u64>,
}

impl DmaConstraints {
    /// A 32-bit device.
    pub const BELOW_4G: Self = Self::below(1 << 32);

    /// A device that reaches addresses below `limit`.
    pub const fn below(limit: u64) -> Self {
        Self {
            limit,
            alignment: PAGE_SIZE,
            boundary: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaError {
    /// Zero length, or more than the largest block.
    TooLarge,
    /// The buffer is larger than the boundary it must not cross.
    CrossesBoundary,
    /// A limit of 0, or an alignment or boundary that is not a power of two.
    BadConstraints,
    /// Caller buffer is not physically contiguous and no IOMMU is translating
    /// this device.
    NonContiguous,
    OutOfMemory,
}

/// The buddy order (block of `2^order` pages) for a buffer.
pub fn plan(len: usize, constraints: DmaConstraints) -> Result<usize, DmaError> {
    let DmaConstraints {
        limit,
        alignment,
        boundary,
    } = constraints;
    if limit == 0
        || !alignment.is_power_of_two()
        || boundary.is_some_and(|boundary| !boundary.is_power_of_two())
    {
        return Err(DmaError::BadConstraints);
    }
    if len == 0 {
        return Err(DmaError::TooLarge);
    }
    // A block's start is aligned to its size.
    let bytes = (len as u64).max(alignment).max(PAGE_SIZE);
    let pages = bytes.div_ceil(PAGE_SIZE).next_power_of_two();
    let order = pages.trailing_zeros() as usize;
    if order > MAX_ORDER {
        return Err(DmaError::TooLarge);
    }
    // The block starts at a multiple of its size, so at a multiple of any
    // smaller power-of-two boundary too: the buffer stays in one boundary
    // window exactly when it is no longer than the boundary.
    if boundary.is_some_and(|boundary| len as u64 > boundary) {
        return Err(DmaError::CrossesBoundary);
    }
    Ok(order)
}

/// Whether `start..start + len` stays within one `boundary` window.
pub fn within_boundary(start: u64, len: u64, boundary: u64) -> bool {
    len == 0 || start / boundary == (start + len - 1) / boundary
}

/// An address as a device sees it: an IOVA when mapped through an IOMMU,
/// or the physical address otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DmaAddress(pub u64);

/// Device read/write permissions for an IOMMU-mapped DMA buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaAccess {
    pub read: bool,
    pub write: bool,
}

impl DmaAccess {
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
    };
    pub const READ_ONLY: Self = Self {
        read: true,
        write: false,
    };
    pub const WRITE_ONLY: Self = Self {
        read: false,
        write: true,
    };
}

#[cfg(not(host_model))]
mod kernel {
    use super::{
        DmaAccess, DmaAddress, DmaConstraints, DmaError, PAGE_SIZE, plan, within_boundary,
    };
    #[cfg(feature = "iommu")]
    use crate::arch::x86_64::iommu::{self, DmaMapping};
    use crate::drivers::pci::config::Address as PciAddress;
    use crate::mm::frame::{
        self, AllocationConstraints, AllocationOrder, PhysAddr, PhysFrame, VirtAddr,
    };
    use crate::mm::vmap;
    use alloc::vec::Vec;
    use core::sync::atomic::{Ordering, fence};

    enum DmaBacking {
        Contiguous {
            frame: PhysFrame,
            order: AllocationOrder,
        },
        Scattered {
            frames: Vec<PhysFrame>,
            vmap_base: VirtAddr,
        },
    }

    /// DMA-reachable memory buffer. Backed either by physically contiguous
    /// buddy frames or (when allocated via [`Self::new_scatter_for_device`]
    /// under a strict IOMMU) by non-contiguous 4 KiB frames mapped into one
    /// contiguous IOVA window and a contiguous `DMA_VMAP` virtual view.
    /// Unmapped from the IOMMU and freed on drop: stop the device first.
    pub struct DmaBuffer {
        backing: DmaBacking,
        len: usize,
        device_addr: DmaAddress,
        #[cfg(feature = "iommu")]
        iommu_mapping: Option<DmaMapping>,
    }

    impl DmaBuffer {
        /// A zeroed physically contiguous buffer of `len` bytes with no IOMMU
        /// mapping (device address equals physical address).
        pub fn new(len: usize, constraints: DmaConstraints) -> Result<Self, DmaError> {
            let order = AllocationOrder(plan(len, constraints)?);
            let frame = frame::alloc_contiguous_in_range(
                order,
                AllocationConstraints {
                    minimum: None,
                    maximum: Some(PhysAddr(constraints.limit)),
                },
            )
            .map_err(|_| DmaError::OutOfMemory)?;
            let buffer = Self {
                backing: DmaBacking::Contiguous { frame, order },
                len,
                device_addr: DmaAddress(frame.0),
                #[cfg(feature = "iommu")]
                iommu_mapping: None,
            };
            unsafe { core::ptr::write_bytes(buffer.pointer(), 0, order.bytes() as usize) };
            Ok(buffer)
        }

        /// A zeroed DMA buffer mapped read-write for PCI `device` (through its
        /// IOMMU domain when strict DMA remapping is active, or direct physical
        /// memory otherwise).
        pub fn new_for_device(
            device: PciAddress,
            len: usize,
            constraints: DmaConstraints,
        ) -> Result<Self, DmaError> {
            Self::new_for_device_with_access(device, len, constraints, DmaAccess::READ_WRITE)
        }

        /// A zeroed DMA buffer mapped with explicit read/write permissions for
        /// PCI `device`.
        pub fn new_for_device_with_access(
            device: PciAddress,
            len: usize,
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            #[cfg(feature = "iommu")]
            if iommu::translates_device(device) {
                let order = AllocationOrder(plan(len, constraints)?);
                // Backing physical frames can live anywhere in RAM; the IOMMU
                // maps them at an IOVA that satisfies `constraints`.
                let frame =
                    frame::alloc_contiguous_in_range(order, AllocationConstraints::default())
                        .map_err(|_| DmaError::OutOfMemory)?;
                let ptr = crate::mm::paging::phys_to_virt(PhysAddr(frame.0)).0 as *mut u8;
                unsafe { core::ptr::write_bytes(ptr, 0, order.bytes() as usize) };

                let pages = order.pages() as usize;
                match iommu::map_dma(device, PhysAddr(frame.0), pages, constraints, access) {
                    Ok(Some(mapping)) => {
                        return Ok(Self {
                            backing: DmaBacking::Contiguous { frame, order },
                            len,
                            device_addr: DmaAddress(mapping.iova),
                            iommu_mapping: Some(mapping),
                        });
                    }
                    Ok(None) => {
                        // Device unexpectedly fell out of strict mode: release
                        // and retry via direct constrained physical allocation.
                        frame::release_contiguous(frame, order);
                    }
                    Err(error) => {
                        frame::release_contiguous(frame, order);
                        return Err(error);
                    }
                }
            }
            #[cfg(not(feature = "iommu"))]
            let _ = (device, access);
            Self::new(len, constraints)
        }

        /// A zeroed CPU-side scatter-gather buffer of `len` bytes backed by
        /// individual 4 KiB physical frames mapped contiguously in `DMA_VMAP`.
        ///
        /// Intended for CPU-only staging or userspace-`mmap`ped buffers (such
        /// as scanout framebuffers) that never hand a single raw physical
        /// address to hardware; devices that perform DMA should use
        /// [`Self::new_scatter_for_device`].
        pub fn new_scatter(len: usize, constraints: DmaConstraints) -> Result<Self, DmaError> {
            if constraints.limit == 0
                || !constraints.alignment.is_power_of_two()
                || constraints.boundary.is_some_and(|b| !b.is_power_of_two())
            {
                return Err(DmaError::BadConstraints);
            }
            if len == 0 {
                return Err(DmaError::TooLarge);
            }
            let pages = len.div_ceil(PAGE_SIZE as usize);
            let mut frames = Vec::with_capacity(pages);
            for _ in 0..pages {
                let Some(frame) = frame::alloc_frame_zeroed() else {
                    for f in frames {
                        frame::free_frame(f);
                    }
                    return Err(DmaError::OutOfMemory);
                };
                frames.push(frame);
            }
            let vmap_base = match vmap::map_frames(&frames) {
                Ok(base) => base,
                Err(_) => {
                    for f in frames {
                        frame::free_frame(f);
                    }
                    return Err(DmaError::OutOfMemory);
                }
            };
            let first = frames[0].0;
            Ok(Self {
                backing: DmaBacking::Scattered { frames, vmap_base },
                len,
                device_addr: DmaAddress(first),
                #[cfg(feature = "iommu")]
                iommu_mapping: None,
            })
        }

        /// A zeroed scatter-gather DMA buffer mapped read-write for PCI `device`.
        ///
        /// Under strict IOMMU translation, allocates individual 4 KiB physical
        /// frames (no contiguous buddy block required) and maps them into one
        /// contiguous IOVA window for the device and one contiguous `DMA_VMAP`
        /// virtual range for CPU access. Without strict IOMMU, falls back to
        /// [`Self::new`].
        pub fn new_scatter_for_device(
            device: PciAddress,
            len: usize,
            constraints: DmaConstraints,
        ) -> Result<Self, DmaError> {
            Self::new_scatter_for_device_with_access(
                device,
                len,
                constraints,
                DmaAccess::READ_WRITE,
            )
        }

        /// Scatter-gather DMA buffer with explicit read/write IOMMU permissions.
        pub fn new_scatter_for_device_with_access(
            device: PciAddress,
            len: usize,
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            if constraints.limit == 0
                || !constraints.alignment.is_power_of_two()
                || constraints.boundary.is_some_and(|b| !b.is_power_of_two())
            {
                return Err(DmaError::BadConstraints);
            }
            if len == 0 {
                return Err(DmaError::TooLarge);
            }
            if constraints.boundary.is_some_and(|b| len as u64 > b) {
                return Err(DmaError::CrossesBoundary);
            }

            #[cfg(feature = "iommu")]
            if iommu::translates_device(device) {
                let pages = len.div_ceil(PAGE_SIZE as usize);
                let mut frames = Vec::with_capacity(pages);
                for _ in 0..pages {
                    let Some(frame) = frame::alloc_frame_zeroed() else {
                        for f in frames {
                            frame::free_frame(f);
                        }
                        return Err(DmaError::OutOfMemory);
                    };
                    frames.push(frame);
                }

                let vmap_base = match vmap::map_frames(&frames) {
                    Ok(base) => base,
                    Err(_) => {
                        for f in frames {
                            frame::free_frame(f);
                        }
                        return Err(DmaError::OutOfMemory);
                    }
                };

                match iommu::map_dma_scatter(device, &frames, constraints, access) {
                    Ok(Some(mapping)) => {
                        return Ok(Self {
                            backing: DmaBacking::Scattered { frames, vmap_base },
                            len,
                            device_addr: DmaAddress(mapping.iova),
                            iommu_mapping: Some(mapping),
                        });
                    }
                    Ok(None) => {
                        vmap::unmap_frames(vmap_base, frames.len());
                        for f in frames {
                            frame::free_frame(f);
                        }
                    }
                    Err(error) => {
                        vmap::unmap_frames(vmap_base, frames.len());
                        for f in frames {
                            frame::free_frame(f);
                        }
                        return Err(error);
                    }
                }
            }

            #[cfg(not(feature = "iommu"))]
            let _ = (device, access);
            Self::new(len, constraints)
        }

        fn pointer(&self) -> *mut u8 {
            match &self.backing {
                DmaBacking::Contiguous { frame, .. } => {
                    crate::mm::paging::phys_to_virt(PhysAddr(frame.0)).0 as *mut u8
                }
                DmaBacking::Scattered { vmap_base, .. } => vmap_base.0 as *mut u8,
            }
        }

        /// Whether this buffer is backed by scattered 4 KiB physical frames
        /// rather than a single contiguous buddy block.
        pub fn is_scattered(&self) -> bool {
            match &self.backing {
                DmaBacking::Contiguous { .. } => false,
                DmaBacking::Scattered { .. } => true,
            }
        }

        /// Backing physical frames when this buffer is scatter-gather backed.
        pub fn scattered_frames(&self) -> Option<&[PhysFrame]> {
            match &self.backing {
                DmaBacking::Contiguous { .. } => None,
                DmaBacking::Scattered { frames, .. } => Some(frames.as_slice()),
            }
        }

        /// Underlying physical address of the backing frames (first frame for
        /// scattered buffers).
        pub fn physical_address(&self) -> PhysAddr {
            match &self.backing {
                DmaBacking::Contiguous { frame, .. } => PhysAddr(frame.0),
                DmaBacking::Scattered { frames, .. } => PhysAddr(frames[0].0),
            }
        }

        /// Where the device reads or writes it (IOVA under strict IOMMU, else physical).
        pub fn device_address(&self) -> DmaAddress {
            self.device_addr
        }

        pub fn len(&self) -> usize {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }

        /// Raw CPU address for volatile access to device-shared fields.
        /// The caller is responsible for synchronization and descriptor ownership.
        pub fn as_ptr(&self) -> *mut u8 {
            self.pointer()
        }

        pub fn as_slice(&self) -> &[u8] {
            unsafe { core::slice::from_raw_parts(self.pointer(), self.len) }
        }

        pub fn as_mut_slice(&mut self) -> &mut [u8] {
            unsafe { core::slice::from_raw_parts_mut(self.pointer(), self.len) }
        }

        /// Before handing the buffer to the device: the CPU's writes are
        /// done before the device is told to start.
        pub fn sync_for_device(&self) {
            fence(Ordering::SeqCst);
        }

        /// After the device signalled completion: read what it wrote, not
        /// a value from before.
        pub fn sync_for_cpu(&self) {
            fence(Ordering::SeqCst);
        }
    }

    impl Drop for DmaBuffer {
        fn drop(&mut self) {
            // Unmap and flush the IOTLB BEFORE returning backing frames to the
            // buddy allocator, so a device can never access recycled RAM.
            #[cfg(feature = "iommu")]
            if let Some(mapping) = self.iommu_mapping.take() {
                iommu::unmap_dma(mapping);
            }
            match &self.backing {
                DmaBacking::Contiguous { frame, order } => {
                    frame::release_contiguous(*frame, *order);
                }
                DmaBacking::Scattered { frames, vmap_base } => {
                    vmap::unmap_frames(*vmap_base, frames.len());
                    for &frame in frames {
                        frame::free_frame(frame);
                    }
                }
            }
        }
    }

    /// Zero-copy RAII streaming DMA mapping of caller-owned physical frames or
    /// a kernel virtual slice.
    ///
    /// Under strict IOMMU translation, arbitrary non-contiguous frames are
    /// mapped into a single contiguous IOVA window with `access` permissions
    /// and unmapped + IOTLB-flushed on drop (the caller's frames are never
    /// freed). Without a strict IOMMU, verifies that the frames are physically
    /// contiguous and satisfy `constraints`, returning
    /// [`DmaError::NonContiguous`] otherwise.
    pub struct StreamingDma {
        device_addr: DmaAddress,
        len: usize,
        #[cfg(feature = "iommu")]
        iommu_mapping: Option<DmaMapping>,
    }

    impl StreamingDma {
        /// Map caller-owned `frames` (`len` bytes starting at `offset_in_first`
        /// within `frames[0]`) for DMA by PCI `device`.
        pub fn map_frames(
            device: PciAddress,
            frames: &[PhysFrame],
            offset_in_first: usize,
            len: usize,
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            if constraints.limit == 0
                || !constraints.alignment.is_power_of_two()
                || constraints.boundary.is_some_and(|b| !b.is_power_of_two())
            {
                return Err(DmaError::BadConstraints);
            }
            if len == 0 || offset_in_first >= PAGE_SIZE as usize {
                return Err(DmaError::TooLarge);
            }
            let needed_pages = offset_in_first
                .checked_add(len)
                .ok_or(DmaError::TooLarge)?
                .div_ceil(PAGE_SIZE as usize);
            if frames.len() < needed_pages {
                return Err(DmaError::TooLarge);
            }
            if constraints.boundary.is_some_and(|b| len as u64 > b) {
                return Err(DmaError::CrossesBoundary);
            }
            let slice = &frames[..needed_pages];

            #[cfg(feature = "iommu")]
            if iommu::translates_device(device) {
                fence(Ordering::SeqCst);
                if let Some(mapping) = iommu::map_dma_scatter(device, slice, constraints, access)? {
                    return Ok(Self {
                        device_addr: DmaAddress(mapping.iova + offset_in_first as u64),
                        len,
                        iommu_mapping: Some(mapping),
                    });
                }
            }

            #[cfg(not(feature = "iommu"))]
            let _ = (device, access);

            // Direct physical fallback: frames must be contiguous and satisfy constraints.
            if !slice.windows(2).all(|w| w[1].0 == w[0].0 + PAGE_SIZE) {
                return Err(DmaError::NonContiguous);
            }
            let start = slice[0].0 + offset_in_first as u64;
            let end = start.checked_add(len as u64).ok_or(DmaError::TooLarge)?;
            if !start.is_multiple_of(constraints.alignment) || end > constraints.limit {
                return Err(DmaError::BadConstraints);
            }
            if constraints
                .boundary
                .is_some_and(|b| !within_boundary(start, len as u64, b))
            {
                return Err(DmaError::CrossesBoundary);
            }
            fence(Ordering::SeqCst);
            Ok(Self {
                device_addr: DmaAddress(start),
                len,
                #[cfg(feature = "iommu")]
                iommu_mapping: None,
            })
        }

        /// Zero-copy map an existing immutable kernel slice (e.g., page-heap
        /// `Vec<u8>` or static buffer) for device DMA.
        pub fn map_kernel_slice(
            device: PciAddress,
            slice: &[u8],
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            Self::map_kernel_ptr(device, slice.as_ptr(), slice.len(), constraints, access)
        }

        /// Zero-copy map an existing mutable kernel slice for device DMA.
        pub fn map_kernel_mut_slice(
            device: PciAddress,
            slice: &mut [u8],
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            Self::map_kernel_ptr(device, slice.as_ptr(), slice.len(), constraints, access)
        }

        fn map_kernel_ptr(
            device: PciAddress,
            ptr: *const u8,
            len: usize,
            constraints: DmaConstraints,
            access: DmaAccess,
        ) -> Result<Self, DmaError> {
            if len == 0 {
                return Err(DmaError::TooLarge);
            }
            let start_va = ptr as u64;
            let offset_in_first = (start_va & (PAGE_SIZE - 1)) as usize;
            let first_page_va = start_va & !(PAGE_SIZE - 1);
            let page_count = offset_in_first
                .checked_add(len)
                .ok_or(DmaError::TooLarge)?
                .div_ceil(PAGE_SIZE as usize);
            let mut frames = Vec::with_capacity(page_count);
            for i in 0..page_count {
                let va = first_page_va + (i as u64) * PAGE_SIZE;
                let phys = crate::mm::paging::translate_kernel(VirtAddr(va))
                    .ok_or(DmaError::BadConstraints)?;
                frames.push(PhysFrame(phys.0 & !(PAGE_SIZE - 1)));
            }
            Self::map_frames(device, &frames, offset_in_first, len, constraints, access)
        }

        pub fn device_address(&self) -> DmaAddress {
            self.device_addr
        }

        pub fn len(&self) -> usize {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }

        pub fn sync_for_device(&self) {
            fence(Ordering::SeqCst);
        }

        pub fn sync_for_cpu(&self) {
            fence(Ordering::SeqCst);
        }
    }

    impl Drop for StreamingDma {
        fn drop(&mut self) {
            fence(Ordering::SeqCst);
            #[cfg(feature = "iommu")]
            if let Some(mapping) = self.iommu_mapping.take() {
                iommu::unmap_dma(mapping);
            }
        }
    }
}

#[cfg(not(host_model))]
pub use kernel::{DmaBuffer, StreamingDma};
