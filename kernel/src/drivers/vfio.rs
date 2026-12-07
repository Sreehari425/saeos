//! `/dev/vfio`: VFIO-lite userspace PCI passthrough device.
//!
//! Each `open("/dev/vfio", O_RDWR)` (root-only `0o600`) creates an isolated
//! session (`VfioContainer`) backed by an explicit-IOVA IOMMU domain bound to
//! an entire PCI IOMMU group. On close or process crash (`SIGKILL`), dropping
//! `VfioInner` (once both the fd and all BAR `mmap` VMAs are released — always
//! deferred outside `OWNED` and `AddressSpace.state`) stops MSI, resets every
//! endpoint in the group (PCIe FLR + Bus Master/MSI/MSI-X quiesce), rebinds
//! the group back to its default kernel IOMMU domain, destroys the VFIO page
//! tables, unpins all pinned user RAM frames, and releases PCI ownership.

use crate::arch::x86_64::iommu::{self, BackendKind, DmaAccess, VfioDomainHandle};
use crate::arch::x86_64::vectors;
use crate::drivers::pci::config::{Address, CAPABILITY_MSI};
use crate::drivers::pci::device::{Bar, PciDevice};
use crate::drivers::pci::{self, Enable, Msi, MsiError};
use crate::fs::credentials::Credentials;
use crate::fs::errno::{Errno, FsResult};
use crate::fs::inode::{DeviceMapping, Inode, InodeKind, Stat};
use crate::fs::lock::Mutex;
use crate::fs::readiness::{POLLERR, POLLIN};
use crate::mm::user_memory::{self, PinnedPages};
use crate::sync::IrqSpinMutex;
use crate::syscall::abi::vfio as abi;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct VfioIrqSlot {
    /// Owning VFIO `session_id` (`0` = unassigned). Prevents ABA IRQ theft and
    /// stale clear-after-free races when an IDT vector is recycled across
    /// containers.
    session_id: u64,
    count: u64,
}

impl VfioIrqSlot {
    const EMPTY: Self = Self {
        session_id: 0,
        count: 0,
    };
}

/// Per-vector MSI delivery slots indexed by dynamic vector offset (`0..32`).
static VFIO_IRQ_SLOTS: [IrqSpinMutex<VfioIrqSlot>; vectors::COUNT] =
    [const { IrqSpinMutex::new(VfioIrqSlot::EMPTY) }; vectors::COUNT];

fn vfio_msi_handler(vector: u8) {
    let Some(slot) = vector.checked_sub(vectors::FIRST).map(usize::from) else {
        return;
    };
    if slot >= vectors::COUNT {
        return;
    }
    let fired = {
        let mut entry = VFIO_IRQ_SLOTS[slot].lock();
        if entry.session_id != 0 {
            entry.count = entry.count.saturating_add(1);
            true
        } else {
            false
        }
    };
    if fired {
        crate::scheduler::wake_io();
    }
}

fn map_msi_error(err: MsiError) -> Errno {
    match err {
        MsiError::NoCapability => Errno::ENODEV,
        MsiError::NotApicMode => Errno::EINVAL,
        MsiError::NoFreeVector => Errno::ENOSPC,
    }
}

struct MappedRegion {
    iova: u64,
    size: u64,
    _pinned: PinnedPages,
}

struct BoundState {
    device: PciDevice,
    domain: VfioDomainHandle,
    mappings: Vec<MappedRegion>,
    msi: Option<Msi>,
    irq_slot: Option<usize>,
    irq_target_cpu: usize,
}

enum ContainerPhase {
    Unbound,
    /// A `bind_device` or `reset_device` is running hardware FLR without holding
    /// `VfioInner.state`. Concurrent mutating ioctls / `mmap` fail with `EBUSY`.
    Busy,
    Bound(Box<BoundState>),
}

struct VfioInner {
    session_id: u64,
    irq_slot: AtomicUsize,
    /// Lock-free mirror of whether this container is currently bound to a
    /// domain (and whether that domain is quarantined) for `poll_events` /
    /// `read_stream` under `wait_io` (`IF=0`).
    bound_flag: AtomicBool,
    state: Mutex<ContainerPhase>,
}

impl VfioInner {
    fn arm_irq_slot(&self, vector: u8) {
        if let Some(slot) = vector.checked_sub(vectors::FIRST).map(usize::from)
            && slot < vectors::COUNT
        {
            let mut entry = VFIO_IRQ_SLOTS[slot].lock();
            entry.session_id = self.session_id;
            entry.count = 0;
            drop(entry);
            self.irq_slot.store(slot, Ordering::Release);
        }
    }

    /// Quiesce device MSI + IRTE, disarm our tagged slot BEFORE `vectors::free`
    /// can recycle the vector to another container, then drop `Msi` and wake
    /// any thread blocked in `read_stream`.
    fn disarm_msi(&self, msi: Option<Msi>, irq_slot: Option<usize>) {
        let mut msi = msi;
        if let Some(ref mut active) = msi {
            active.quiesce();
        }
        self.irq_slot.store(usize::MAX, Ordering::Release);
        if let Some(slot) = irq_slot
            && slot < vectors::COUNT
        {
            let mut entry = VFIO_IRQ_SLOTS[slot].lock();
            if entry.session_id == self.session_id {
                *entry = VfioIrqSlot::EMPTY;
            }
        }
        drop(msi);
        crate::scheduler::wake_io();
    }

    fn peek_irq_count(&self) -> u64 {
        let slot = self.irq_slot.load(Ordering::Acquire);
        if slot >= vectors::COUNT {
            return 0;
        }
        let entry = VFIO_IRQ_SLOTS[slot].lock();
        if entry.session_id == self.session_id {
            entry.count
        } else {
            0
        }
    }

    fn take_irq_count(&self) -> u64 {
        let slot = self.irq_slot.load(Ordering::Acquire);
        if slot >= vectors::COUNT {
            return 0;
        }
        let mut entry = VFIO_IRQ_SLOTS[slot].lock();
        if entry.session_id == self.session_id {
            let count = entry.count;
            entry.count = 0;
            count
        } else {
            0
        }
    }
}

impl Drop for VfioInner {
    fn drop(&mut self) {
        let phase = core::mem::replace(&mut *self.state.lock(), ContainerPhase::Unbound);
        let ContainerPhase::Bound(mut bound) = phase else {
            return;
        };
        self.bound_flag.store(false, Ordering::Release);

        // 1. Stop MSI interrupts and disarm our slot before releasing the vector.
        self.disarm_msi(bound.msi.take(), bound.irq_slot.take());

        let members: Vec<Address> = bound.domain.members().to_vec();
        // 2. Quiesce and reset every endpoint in the group so zero DMA is in flight.
        for &addr in &members {
            let _ = pci::reset_device_flr(addr);
        }

        // 3. Rebind group back to default kernel IOMMU domain, flush caches,
        //    and destroy VFIO page tables BEFORE dropping pinned user RAM frames.
        let safe_to_unpin = iommu::destroy_vfio_domain(bound.domain);

        // 4. Release pinned user frames only if hardware rebind succeeded.
        if safe_to_unpin {
            drop(bound.mappings);
        } else {
            crate::kerror!(
                "vfio: session {} leaking {} pinned region(s) after IOMMU teardown failure to prevent DMA UAF",
                self.session_id,
                bound.mappings.len()
            );
            core::mem::forget(bound.mappings);
        }

        // 5. Release PCI group ownership so it can be cleanly re-bound later.
        pci::release_group_from_vfio(&members, self.session_id);
    }
}

/// Open `/dev/vfio` file handle.
pub struct VfioContainer {
    stat: Stat,
    inner: Arc<VfioInner>,
}

/// Open a fresh `/dev/vfio` container (root-only `uid == 0`).
pub fn open(stat: Stat, credentials: &Credentials) -> FsResult<Arc<dyn Inode>> {
    if credentials.uid != 0 {
        return Err(Errno::EACCES);
    }
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    Ok(Arc::new(VfioContainer {
        stat,
        inner: Arc::new(VfioInner {
            session_id,
            irq_slot: AtomicUsize::new(usize::MAX),
            bound_flag: AtomicBool::new(false),
            state: Mutex::new(ContainerPhase::Unbound),
        }),
    }))
}

impl VfioContainer {
    fn get_info(&self, out: &mut [u8]) -> FsResult<u64> {
        if out.len() < abi::GET_INFO_OUT_SIZE {
            return Err(Errno::EINVAL);
        }
        out[..abi::GET_INFO_OUT_SIZE].fill(0);

        let (backend, mut flags, default_aw) = match iommu::vfio_info() {
            Some(info) => {
                let backend = match info.backend {
                    BackendKind::None => abi::BACKEND_NONE,
                    BackendKind::IntelVtd => abi::BACKEND_INTEL_VTD,
                    BackendKind::AmdVi => abi::BACKEND_AMD_VI,
                };
                let mut flags = 0u32;
                if info.ir_enabled {
                    flags |= abi::INFO_FLAG_IR;
                }
                if info.ats_enabled {
                    flags |= abi::INFO_FLAG_ATS;
                }
                if info.allow_2m {
                    flags |= abi::INFO_FLAG_2M;
                }
                if info.allow_1g {
                    flags |= abi::INFO_FLAG_1G;
                }
                (backend, flags, u32::from(info.aw_bits))
            }
            None => (abi::BACKEND_NONE, 0, 0),
        };

        let (aw_bits, group_id, domain_id, fault_count, mapped_pages) = {
            let guard = self.inner.state.lock();
            if let ContainerPhase::Bound(ref bound) = *guard {
                let fs = iommu::vfio_fault_status(&bound.domain);
                if fs.quarantined {
                    flags |= abi::INFO_FLAG_QUARANTINED;
                }
                let pages: u64 = bound.mappings.iter().map(|m| m.size / 4096).sum();
                (
                    u32::from(bound.domain.aw_bits()),
                    u32::from(bound.domain.group_id()),
                    u32::from(bound.domain.domain_id()),
                    fs.fault_count,
                    pages,
                )
            } else {
                (default_aw, 0, 0, 0, 0)
            }
        };

        out[0..4].copy_from_slice(&backend.to_le_bytes());
        out[4..8].copy_from_slice(&flags.to_le_bytes());
        out[8..12].copy_from_slice(&aw_bits.to_le_bytes());
        out[12..16].copy_from_slice(&group_id.to_le_bytes());
        out[16..20].copy_from_slice(&domain_id.to_le_bytes());
        out[24..32].copy_from_slice(&fault_count.to_le_bytes());
        out[32..40].copy_from_slice(&mapped_pages.to_le_bytes());
        Ok(0)
    }

    fn bind_device(&self, record: &mut [u8]) -> FsResult<u64> {
        if record.len() < abi::BIND_DEVICE_OUT_SIZE {
            return Err(Errno::EINVAL);
        }
        let segment = u16::from_le_bytes([record[0], record[1]]);
        let bus = record[2];
        let dev = record[3];
        let func = record[4];
        // Reserved padding bytes must be zero for forward ABI compatibility.
        if dev >= 32 || func >= 8 || record[5..8] != [0, 0, 0] {
            return Err(Errno::EINVAL);
        }
        let address = Address::new_in_segment(segment, bus, dev, func);

        // Transition Unbound -> Busy so we NEVER hold `self.inner.state` across
        // `pci::reset_device_flr` (`sleep_ms`).
        {
            let mut guard = self.inner.state.lock();
            if !matches!(*guard, ContainerPhase::Unbound) {
                return Err(Errno::EBUSY);
            }
            *guard = ContainerPhase::Busy;
        }

        let bind_res = (|| -> FsResult<(BoundState, bool)> {
            let device = pci::by_address(address).ok_or(Errno::ENODEV)?;
            if !pci::is_vfio_assignable(&device) {
                return Err(Errno::EINVAL);
            }

            // Verify strict IOMMU + Interrupt Remapping cover this device and
            // obtain all group members.
            let members = iommu::vfio_group_members(address)?;

            // Claim the entire IOMMU group atomically (fails EBUSY if any member is
            // owned by a kernel driver or another VFIO container).
            pci::claim_group_for_vfio(&members, self.inner.session_id)?;

            // Quiesce/reset all endpoints in the group before rebinding IOMMU tables.
            let mut flr_supported = false;
            for &member in &members {
                if pci::reset_device_flr(member) && member == address {
                    flr_supported = true;
                }
            }

            let domain = match iommu::create_vfio_domain(address) {
                Ok(domain) => domain,
                Err(err) => {
                    pci::release_group_from_vfio(&members, self.inner.session_id);
                    return Err(err);
                }
            };

            // Enable Memory decoding and Bus Mastering on the bound endpoint so the
            // userspace driver can access BARs and issue IOMMU-translated DMA.
            pci::enable(
                &device,
                Enable {
                    io: false,
                    memory: true,
                    bus_master: true,
                },
            );

            Ok((
                BoundState {
                    device,
                    domain,
                    mappings: Vec::new(),
                    msi: None,
                    irq_slot: None,
                    irq_target_cpu: 0,
                },
                flr_supported,
            ))
        })();

        let (bound, flr_supported) = match bind_res {
            Ok(pair) => pair,
            Err(err) => {
                *self.inner.state.lock() = ContainerPhase::Unbound;
                return Err(err);
            }
        };

        let group_id = u32::from(bound.domain.group_id());
        let domain_id = u32::from(bound.domain.domain_id());
        let has_msi = u32::from(bound.device.has_capability(CAPABILITY_MSI).is_some());
        let member_count = bound.domain.members().len() as u64;

        record[..abi::BIND_DEVICE_OUT_SIZE].fill(0);
        record[0..4].copy_from_slice(&group_id.to_le_bytes());
        record[4..8].copy_from_slice(&domain_id.to_le_bytes());
        record[8..12].copy_from_slice(&has_msi.to_le_bytes());
        record[12..16].copy_from_slice(&u32::from(flr_supported).to_le_bytes());
        record[16..24].copy_from_slice(&member_count.to_le_bytes());

        for (i, bar) in bound.device.bars.iter().enumerate() {
            let base = 24 + i * 16;
            let (kind, flags, size) = match *bar {
                None => (abi::BAR_KIND_NONE, 0u32, 0u64),
                Some(Bar::Memory {
                    size,
                    prefetchable,
                    wide,
                    ..
                }) => {
                    let mut f = 0u32;
                    if prefetchable {
                        f |= abi::BAR_FLAG_PREFETCHABLE;
                    }
                    if wide {
                        f |= abi::BAR_FLAG_64BIT;
                    }
                    (abi::BAR_KIND_MEM, f, size)
                }
                Some(Bar::Io { size, .. }) => (abi::BAR_KIND_IO, 0u32, u64::from(size)),
            };
            record[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            record[base + 4..base + 8].copy_from_slice(&flags.to_le_bytes());
            record[base + 8..base + 16].copy_from_slice(&size.to_le_bytes());
        }

        *self.inner.state.lock() = ContainerPhase::Bound(Box::new(bound));
        self.inner.bound_flag.store(true, Ordering::Release);
        Ok(0)
    }

    fn dma_map(&self, input: &[u8]) -> FsResult<u64> {
        if input.len() < abi::DMA_MAP_IN_SIZE {
            return Err(Errno::EINVAL);
        }
        let iova = u64::from_le_bytes(input[0..8].try_into().unwrap());
        let user_vaddr = u64::from_le_bytes(input[8..16].try_into().unwrap());
        let size = u64::from_le_bytes(input[16..24].try_into().unwrap());
        let flags = u64::from_le_bytes(input[24..32].try_into().unwrap());

        if size == 0 || (iova & 0xfff) != 0 || (user_vaddr & 0xfff) != 0 || (size & 0xfff) != 0 {
            return Err(Errno::EINVAL);
        }
        if flags == 0 || (flags & !(abi::DMA_READ | abi::DMA_WRITE)) != 0 {
            return Err(Errno::EINVAL);
        }
        let access = DmaAccess {
            read: flags & abi::DMA_READ != 0,
            write: flags & abi::DMA_WRITE != 0,
        };
        let pages = usize::try_from(size / 4096).map_err(|_| Errno::EINVAL)?;
        let space = crate::scheduler::current_address_space().ok_or(Errno::EINVAL)?;

        // Drain any un-polled hardware faults so quarantine cannot be bypassed.
        iommu::poll_faults();

        let mut guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref mut b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };

        // Pre-validate quarantine, alignment, AW bounds, reserved apertures,
        // overlaps, and tracking Vec capacity BEFORE pinning/CoW-resolving RAM.
        iommu::vfio_validate_map(&bound.domain, iova, user_vaddr, size, access)?;
        bound.mappings.try_reserve(1).map_err(|_| Errno::ENOMEM)?;

        // Device writes into host RAM require the user pages to be writable
        // (and CoW-resolved so DMA never mutates a shared CoW frame).
        let need_write = flags & abi::DMA_WRITE != 0;
        let pinned = user_memory::pin_user_pages(space, user_vaddr, pages, need_write)?;

        iommu::vfio_map_frames(&bound.domain, iova, user_vaddr, pinned.frames(), access)?;
        bound.mappings.push(MappedRegion {
            iova,
            size,
            _pinned: pinned,
        });
        Ok(0)
    }

    fn dma_unmap(&self, input: &[u8]) -> FsResult<u64> {
        if input.len() < abi::DMA_UNMAP_IN_SIZE {
            return Err(Errno::EINVAL);
        }
        let iova = u64::from_le_bytes(input[0..8].try_into().unwrap());
        let size = u64::from_le_bytes(input[8..16].try_into().unwrap());

        let mut guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref mut b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };

        let pos = bound
            .mappings
            .iter()
            .position(|m| m.iova == iova && m.size == size)
            .ok_or(Errno::ENOENT)?;

        // Unmap from IOMMU tables and flush IOTLB/ATS BEFORE dropping PinnedPages.
        // If invalidation fails, `vfio_unmap_range` returns Err(EIO) and we keep
        // `PinnedPages` alive in `bound.mappings` to prevent DMA UAF.
        iommu::vfio_unmap_range(&bound.domain, iova, size)?;
        let removed = bound.mappings.remove(pos);
        drop(removed);
        Ok(0)
    }

    fn enable_irq(&self, record: &mut [u8]) -> FsResult<u64> {
        if record.len() < abi::ENABLE_IRQ_OUT_SIZE {
            return Err(Errno::EINVAL);
        }
        let target_cpu = u32::from_le_bytes(record[0..4].try_into().unwrap()) as usize;

        let mut guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref mut b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };
        if bound.msi.is_some() {
            return Err(Errno::EBUSY);
        }

        let msi = pci::enable_msi_on_cpu_with_setup(
            &bound.device,
            "vfio",
            vfio_msi_handler,
            target_cpu,
            |vector| self.inner.arm_irq_slot(vector),
        )
        .map_err(map_msi_error)?;
        let vector = msi.vector();
        let remapped = u32::from(msi.is_remapped());
        let slot = vector
            .checked_sub(vectors::FIRST)
            .map(usize::from)
            .ok_or(Errno::EINVAL)?;

        bound.msi = Some(msi);
        bound.irq_slot = Some(slot);
        bound.irq_target_cpu = target_cpu;

        record[0..4].copy_from_slice(&u32::from(vector).to_le_bytes());
        record[4..8].copy_from_slice(&remapped.to_le_bytes());
        Ok(0)
    }

    fn disable_irq(&self) -> FsResult<u64> {
        let mut guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref mut b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };
        self.inner
            .disarm_msi(bound.msi.take(), bound.irq_slot.take());
        Ok(0)
    }

    fn get_faults(&self, out: &mut [u8]) -> FsResult<u64> {
        if out.len() < abi::GET_FAULTS_OUT_SIZE {
            return Err(Errno::EINVAL);
        }
        // Drain hardware fault registers/event logs before snapshotting.
        iommu::poll_faults();

        out[..abi::GET_FAULTS_OUT_SIZE].fill(0);
        let guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };
        let status = iommu::vfio_fault_status(&bound.domain);

        out[0..4].copy_from_slice(&u32::from(status.quarantined).to_le_bytes());
        out[4..8].copy_from_slice(&u32::from(status.last_fault.is_some()).to_le_bytes());
        out[8..16].copy_from_slice(&status.fault_count.to_le_bytes());
        if let Some(last) = status.last_fault {
            out[16..24].copy_from_slice(&last.address.to_le_bytes());
            out[24..28].copy_from_slice(&u32::from(last.source_id).to_le_bytes());
            out[28..32].copy_from_slice(&u32::from(last.reason).to_le_bytes());
            out[32..36].copy_from_slice(&u32::from(last.is_write).to_le_bytes());
        }
        Ok(0)
    }

    fn reset_device(&self, input: &[u8]) -> FsResult<u64> {
        if input.len() < abi::RESET_DEVICE_IN_SIZE {
            return Err(Errno::EINVAL);
        }
        let clear_quarantine = u32::from_le_bytes(input[0..4].try_into().unwrap()) != 0;

        // Move BoundState out under lock and release `self.inner.state` before
        // running hardware FLR (`sleep_ms`).
        let mut bound = {
            let mut guard = self.inner.state.lock();
            match *guard {
                ContainerPhase::Bound(_) => {
                    let ContainerPhase::Bound(b) =
                        core::mem::replace(&mut *guard, ContainerPhase::Busy)
                    else {
                        unreachable!()
                    };
                    b
                }
                ContainerPhase::Busy => return Err(Errno::EBUSY),
                ContainerPhase::Unbound => return Err(Errno::ENODEV),
            }
        };

        // Disable active MSI across FLR so no stray vector fires during reset.
        let prev_msi = bound.msi.is_some();
        let prev_target_cpu = bound.irq_target_cpu;
        self.inner
            .disarm_msi(bound.msi.take(), bound.irq_slot.take());

        let members: Vec<Address> = bound.domain.members().to_vec();
        for &addr in &members {
            let _ = pci::reset_device_flr(addr);
        }
        iommu::poll_faults();

        if clear_quarantine {
            iommu::vfio_clear_quarantine(&bound.domain);
        }

        pci::enable(
            &bound.device,
            Enable {
                io: false,
                memory: true,
                bus_master: true,
            },
        );

        let reenable_res = if prev_msi {
            match pci::enable_msi_on_cpu_with_setup(
                &bound.device,
                "vfio",
                vfio_msi_handler,
                prev_target_cpu,
                |vector| self.inner.arm_irq_slot(vector),
            ) {
                Ok(msi) => {
                    let slot = msi.vector().checked_sub(vectors::FIRST).map(usize::from);
                    bound.msi = Some(msi);
                    bound.irq_slot = slot;
                    Ok(())
                }
                Err(err) => Err(map_msi_error(err)),
            }
        } else {
            Ok(())
        };

        *self.inner.state.lock() = ContainerPhase::Bound(bound);
        crate::scheduler::wake_io();
        reenable_res.map(|()| 0)
    }
}

impl Inode for VfioContainer {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn kind(&self) -> InodeKind {
        InodeKind::CharDevice
    }

    fn is_stream(&self) -> bool {
        true
    }

    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> FsResult<usize> {
        Err(Errno::EINVAL)
    }

    fn write_stream(&self, _buf: &[u8], _nonblocking: bool) -> FsResult<usize> {
        Err(Errno::EINVAL)
    }

    fn poll_events(&self) -> i16 {
        let mut events = 0i16;
        if self.inner.peek_irq_count() != 0 {
            events |= POLLIN;
        }
        if let Some(guard) = self.inner.state.try_lock()
            && let ContainerPhase::Bound(ref bound) = *guard
            && bound.domain.is_quarantined()
        {
            events |= POLLERR;
        }
        events
    }

    fn read_stream(&self, buffer: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if buffer.len() < 8 {
            return Err(Errno::EINVAL);
        }
        // Drain pending faults once with interrupts enabled before entering `wait_io`.
        iommu::poll_faults();

        let check_ready = || -> ControlFlow<FsResult<u64>, Option<u64>> {
            let count = self.inner.take_irq_count();
            if count != 0 {
                return ControlFlow::Break(Ok(count));
            }
            if !self.inner.bound_flag.load(Ordering::Acquire) {
                return ControlFlow::Break(Err(Errno::ENODEV));
            }
            if let Some(guard) = self.inner.state.try_lock() {
                match *guard {
                    ContainerPhase::Unbound => return ControlFlow::Break(Err(Errno::ENODEV)),
                    ContainerPhase::Busy => {
                        // Reset in flight: wait for `reset_device` completion wakeup.
                    }
                    ContainerPhase::Bound(ref bound) => {
                        if bound.irq_slot.is_none() {
                            return ControlFlow::Break(Err(Errno::EINVAL));
                        }
                        if bound.domain.is_quarantined() {
                            return ControlFlow::Break(Err(Errno::EIO));
                        }
                    }
                }
            }
            if nonblocking {
                return ControlFlow::Break(Err(Errno::EAGAIN));
            }
            if crate::scheduler::signal_pending() {
                return ControlFlow::Break(Err(Errno::EINTR));
            }
            ControlFlow::Continue(None)
        };

        let count = if nonblocking {
            match check_ready() {
                ControlFlow::Break(res) => res?,
                ControlFlow::Continue(_) => return Err(Errno::EAGAIN),
            }
        } else {
            crate::scheduler::wait_io(check_ready)?
        };
        buffer[0..8].copy_from_slice(&count.to_le_bytes());
        Ok(8)
    }

    fn ioctl_record(&self, request: u64, record: &mut [u8]) -> FsResult<u64> {
        match request {
            abi::GET_INFO => self.get_info(record),
            abi::BIND_DEVICE => self.bind_device(record),
            abi::DMA_MAP => self.dma_map(record),
            abi::DMA_UNMAP => self.dma_unmap(record),
            abi::ENABLE_IRQ => self.enable_irq(record),
            abi::DISABLE_IRQ => self.disable_irq(),
            abi::GET_FAULTS => self.get_faults(record),
            abi::RESET_DEVICE => self.reset_device(record),
            _ => Err(Errno::ENOTTY),
        }
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        if length == 0 || (offset & 0xfff) != 0 || (length & 0xfff) != 0 {
            return Err(Errno::EINVAL);
        }
        let bar_index = (offset >> 32) as usize;
        let intra = offset & 0xffff_ffff;
        if bar_index >= 6 {
            return Err(Errno::EINVAL);
        }

        let guard = self.inner.state.lock();
        let bound = match *guard {
            ContainerPhase::Bound(ref b) => b,
            ContainerPhase::Busy => return Err(Errno::EBUSY),
            ContainerPhase::Unbound => return Err(Errno::ENODEV),
        };
        let Some(Bar::Memory {
            address,
            size,
            prefetchable,
            ..
        }) = bound.device.bars[bar_index]
        else {
            return Err(Errno::EINVAL);
        };
        if address == 0 || (address & 0xfff) != 0 {
            return Err(Errno::EINVAL);
        }
        if intra.checked_add(length).is_none_or(|end| end > size) {
            return Err(Errno::EINVAL);
        }
        let physical = address.checked_add(intra).ok_or(Errno::EINVAL)?;

        Ok(DeviceMapping {
            physical,
            frames: None,
            write_combining: prefetchable,
            uncacheable: !prefetchable,
            dontfork: true,
            owner: Some(Arc::clone(&self.inner) as Arc<dyn Send + Sync>),
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
