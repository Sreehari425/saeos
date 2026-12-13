//! Address-space registry used by task dispatch.
//!
//! The scheduler and process table refer to address spaces by
//! `AddressSpaceId`; this registry maps an id to its root frame for CR3
//! switches. Spaces registered with [`register_owned`] are also owned here:
//! the process that runs in one keeps its id, and when the process is
//! reaped [`release`] tears the page tables and owned frames down.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::fs::Errno;
use crate::mm::frame::{self, PAGE_SIZE, PhysFrame, VirtAddr};
use crate::mm::image::Image;
use crate::mm::paging;
use crate::mm::vma::{Protection, RegionKind};
use crate::sync::IrqSpinMutex;
use crate::task::AddressSpaceId;

pub static ADDRESS_SPACES: IrqSpinMutex<AddressSpaceRegistry> =
    IrqSpinMutex::new(AddressSpaceRegistry::new());
static ACTIVATION_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressSpaceError {
    Unknown,
    AlreadyBound,
}

pub struct AddressSpaceRegistry {
    entries: Vec<(AddressSpaceId, PhysFrame, Arc<AtomicU64>)>,
    next_id: u64,
}

impl Default for AddressSpaceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AddressSpaceRegistry {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_id: 1,
        }
    }

    pub fn register(&mut self, root: PhysFrame) -> AddressSpaceId {
        self.register_with_mask(root, Arc::new(AtomicU64::new(0)))
    }

    pub fn register_with_mask(
        &mut self,
        root: PhysFrame,
        active_cpus: Arc<AtomicU64>,
    ) -> AddressSpaceId {
        let id = AddressSpaceId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.entries.push((id, root, active_cpus));
        id
    }

    pub fn bind(&mut self, id: AddressSpaceId, root: PhysFrame) -> Result<(), AddressSpaceError> {
        if self.entries.iter().any(|(existing, _, _)| *existing == id) {
            return Err(AddressSpaceError::AlreadyBound);
        }
        self.entries.push((id, root, Arc::new(AtomicU64::new(0))));
        Ok(())
    }

    pub fn unregister(&mut self, id: AddressSpaceId) -> Result<PhysFrame, AddressSpaceError> {
        let index = self
            .entries
            .iter()
            .position(|(existing, _, _)| *existing == id)
            .ok_or(AddressSpaceError::Unknown)?;
        Ok(self.entries.swap_remove(index).1)
    }

    pub fn root(&self, id: AddressSpaceId) -> Result<PhysFrame, AddressSpaceError> {
        self.entries
            .iter()
            .find(|(existing, _, _)| *existing == id)
            .map(|(_, root, _)| *root)
            .ok_or(AddressSpaceError::Unknown)
    }

    fn entry(&self, id: AddressSpaceId) -> Result<(PhysFrame, Arc<AtomicU64>), AddressSpaceError> {
        self.entries
            .iter()
            .find(|(existing, _, _)| *existing == id)
            .map(|(_, root, mask)| (*root, Arc::clone(mask)))
            .ok_or(AddressSpaceError::Unknown)
    }

    /// Activate a registered root. The caller must invoke this after
    /// releasing scheduler and registry locks.
    pub fn activate(&self, id: AddressSpaceId) -> Result<(), AddressSpaceError> {
        let root = self.root(id)?;
        crate::mm::paging::activate_root(root);
        Ok(())
    }
}

pub fn register(root: PhysFrame) -> AddressSpaceId {
    ADDRESS_SPACES.lock().register(root)
}

/// A process's address space and the memory map that describes it.
pub struct OwnedSpace {
    pub space: crate::mm::paging::AddressSpace,
    pub map: crate::mm::vma::MemoryMap,
}

/// Owned spaces, by id. Separate from the root table so dispatch (which only
/// needs roots) never contends with teardown.
static OWNED: IrqSpinMutex<Vec<(AddressSpaceId, OwnedSpace)>> = IrqSpinMutex::new(Vec::new());

/// Guest regression fixture. Count actual shared DSO text frames, excluding
/// both the program and its interpreter and never exposing physical addresses.
#[cfg(all(feature = "user-test", feature = "procfs"))]
pub fn dynamic_stats() -> Vec<u8> {
    let current = crate::scheduler::current_address_space();
    let (regions, shared, aliases) = {
        let spaces = OWNED.lock();
        let mut frames = alloc::collections::BTreeSet::new();
        let mut aliases = 0;
        let mut regions = 0;
        for (id, owned) in spaces.iter() {
            if Some(*id) == current {
                regions = owned.map.regions().len();
            }
            for region in owned.map.regions() {
                if !region.protection.execute
                    || !matches!(region.kind,RegionKind::Image(index) if index>=2)
                {
                    continue;
                }
                for page in (region.start..region.end).step_by(PAGE_SIZE as usize) {
                    if let Ok(entry) = owned.space.query(VirtAddr(page)) {
                        let ours = Some(*id) == current;
                        if !frames.insert((entry & paging::ADDRESS_MASK, ours)) && ours {
                            aliases += 1;
                        }
                    }
                }
            }
        }
        (
            regions,
            frames
                .iter()
                .filter(|(frame, ours)| *ours && frames.contains(&(*frame, false)))
                .count(),
            aliases,
        )
    };
    let free = frame::stats().free_frames;
    let cached = crate::perf::RESIDENT.load(Ordering::Relaxed);
    alloc::format!("{regions} {shared} {free} {cached} {aliases}\n").into_bytes()
}

/// Register `space` (with an empty memory map) and keep it until [`release`].
pub fn register_owned(space: crate::mm::paging::AddressSpace) -> AddressSpaceId {
    register_owned_with_map(space, crate::mm::vma::MemoryMap::default())
}

/// Register a process's space and memory map (from `exec`).
pub fn register_owned_with_map(
    mut space: crate::mm::paging::AddressSpace,
    map: crate::mm::vma::MemoryMap,
) -> AddressSpaceId {
    let active_cpus = space.bind_active_cpus();
    let id = ADDRESS_SPACES
        .lock()
        .register_with_mask(space.root_frame(), active_cpus);
    OWNED.lock().push((id, OwnedSpace { space, map }));
    id
}

/// Run `operation` on an owned space (for example, to map more pages).
pub fn with_owned<R>(
    id: AddressSpaceId,
    operation: impl FnOnce(&crate::mm::paging::AddressSpace) -> R,
) -> Result<R, AddressSpaceError> {
    with_owned_mut(id, |owned| operation(&owned.space))
}

/// Run `operation` on an owned space and its memory map (`brk`, `mmap`,
/// ...). Runs with the registry locked and interrupts off.
pub fn with_owned_mut<R>(
    id: AddressSpaceId,
    operation: impl FnOnce(&mut OwnedSpace) -> R,
) -> Result<R, AddressSpaceError> {
    let mut owned = OWNED.lock();
    let (_, space) = owned
        .iter_mut()
        .find(|(owned_id, _)| *owned_id == id)
        .ok_or(AddressSpaceError::Unknown)?;
    Ok(operation(space))
}

/// Unregister an owned space and free its page tables and owned frames.
/// It must not be active on any CPU (its process has exited and switched off).
pub fn release(id: AddressSpaceId) -> Result<(), AddressSpaceError> {
    assert_ne!(active(), Some(id), "releasing the active address space");
    let space = {
        let mut owned = OWNED.lock();
        let index = owned
            .iter()
            .position(|(owned_id, _)| *owned_id == id)
            .ok_or(AddressSpaceError::Unknown)?;
        owned.swap_remove(index).1.space
    };
    assert_eq!(
        space.active_cpu_mask(),
        0,
        "releasing address space {:?} still active on CPUs {:#x}",
        id,
        space.active_cpu_mask()
    );
    unregister(id)?;
    // Teardown takes the frame lock; no registry lock is held here.
    drop(space);
    Ok(())
}

pub fn unregister(id: AddressSpaceId) -> Result<PhysFrame, AddressSpaceError> {
    ADDRESS_SPACES.lock().unregister(id)
}

/// Activate only when the selected identity differs from the current CPU
/// identity. `None` denotes the shared kernel address space.
pub fn activate_if_changed(id: Option<AddressSpaceId>) -> Result<bool, AddressSpaceError> {
    let encoded = id.map_or(u64::MAX, |value| value.0);
    let cpu = crate::arch::x86_64::percpu::current();
    let old_encoded = cpu.active_address_space.load(Ordering::Acquire);
    if old_encoded == encoded {
        return Ok(false);
    }

    let my_bit = 1u64 << cpu.cpu_index;
    let (new_target, old_mask) = {
        let spaces = ADDRESS_SPACES.lock();
        let new_target = match id {
            Some(new_id) => Some(spaces.entry(new_id)?),
            None => None,
        };
        let old_mask = if old_encoded != u64::MAX {
            spaces
                .entry(AddressSpaceId(old_encoded))
                .ok()
                .map(|(_, m)| m)
        } else {
            None
        };
        (new_target, old_mask)
    };

    // Mark our CPU bit in the incoming space BEFORE loading CR3 (`SeqCst`) so
    // any concurrent TLB shootdown cannot miss us.
    if let Some((root, new_mask)) = new_target {
        new_mask.fetch_or(my_bit, Ordering::SeqCst);
        crate::mm::paging::activate_root(root);
    } else {
        crate::mm::paging::activate_root(crate::mm::paging::page_table_frame());
    }
    cpu.active_address_space.store(encoded, Ordering::Release);

    // Clear our CPU bit in the outgoing space AFTER loading the new CR3 so it
    // stayed covered by shootdowns until our TLB switched away.
    if let Some(old_mask) = old_mask {
        old_mask.fetch_and(!my_bit, Ordering::SeqCst);
    }

    ACTIVATION_COUNT.fetch_add(1, Ordering::Relaxed);
    Ok(true)
}

pub fn active() -> Option<AddressSpaceId> {
    match crate::arch::x86_64::percpu::current()
        .active_address_space
        .load(Ordering::Acquire)
    {
        u64::MAX => None,
        value => Some(AddressSpaceId(value)),
    }
}

pub fn activation_count() -> u64 {
    ACTIVATION_COUNT.load(Ordering::Acquire)
}

#[derive(Clone, Copy)]
pub enum UserPageAccess {
    Read,
    Write,
    Execute,
}

impl UserPageAccess {
    fn allows(self, protection: Protection) -> bool {
        match self {
            Self::Read => protection.read,
            Self::Write => protection.write,
            Self::Execute => protection.execute,
        }
    }
}

pub(super) fn can_fault_in(kind: RegionKind) -> bool {
    matches!(
        kind,
        RegionKind::Stack | RegionKind::Anonymous | RegionKind::Image(_)
    )
}

enum LazyPage {
    Stack,
    Image(Arc<Image>),
}

impl LazyPage {
    fn prepare(&self, page: VirtAddr) -> Result<(PhysFrame, bool), Errno> {
        match self {
            Self::Stack => frame::alloc_frame_zeroed()
                .map(|frame| (frame, false))
                .ok_or(Errno::ENOMEM),
            Self::Image(image) => image.page(page.0),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Stack, Self::Stack) => true,
            (Self::Image(a), Self::Image(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Find the current permissions of an absent lazy page. A mapped page can
/// appear between two faults or while a caller prepares a candidate frame.
fn missing_lazy_page(
    owned: &OwnedSpace,
    page: VirtAddr,
    access: UserPageAccess,
) -> Result<Option<(LazyPage, Protection)>, Errno> {
    let region = owned.map.region_at(page.0).ok_or(Errno::EFAULT)?;
    if !access.allows(region.protection) {
        return Err(Errno::EFAULT);
    }
    match owned.space.query(page) {
        Ok(_) => Ok(None),
        Err(paging::AddressSpaceError::NotMapped) => {
            let source = match region.kind {
                RegionKind::Stack | RegionKind::Anonymous => LazyPage::Stack,
                RegionKind::Image(index) => {
                    LazyPage::Image(owned.space.image(index).ok_or(Errno::EFAULT)?)
                }
                _ => return Err(Errno::EFAULT),
            };
            Ok(Some((source, region.protection)))
        }
        Err(_) => Err(Errno::EFAULT),
    }
}

/// Materialize a valid stack or image page, or confirm a racing install.
/// Prepare outside the registry lock and recheck backing and permissions
/// under it before installing.
pub fn fault_in_user_page(
    id: AddressSpaceId,
    address: u64,
    access: UserPageAccess,
) -> Result<(), Errno> {
    let page = VirtAddr(address & !(PAGE_SIZE - 1));
    let Some((source, _)) = with_owned_mut(id, |owned| missing_lazy_page(owned, page, access))
        .map_err(|_| Errno::EFAULT)??
    else {
        return Ok(());
    };

    let candidate = source.prepare(page);
    let result = with_owned_mut(id, |owned| {
        let Some((current_source, protection)) = missing_lazy_page(owned, page, access)? else {
            return Ok(false);
        };
        if !source.matches(&current_source) {
            return Err(Errno::EFAULT);
        }
        let (frame, cached) = candidate?;
        let flags = super::user_memory::page_flags(protection);
        if cached && flags.is_writable() {
            owned.space.map_owned_cow(page, frame, flags)
        } else {
            owned.space.map_owned_absent(page, frame, flags)
        }
        .map_err(|error| match error {
            paging::AddressSpaceError::OutOfFrames => Errno::ENOMEM,
            _ => Errno::EFAULT,
        })?;
        Ok(true)
    })
    .unwrap_or(Err(Errno::EFAULT));

    if result == Ok(true) {
        if matches!(source, LazyPage::Stack) {
            crate::perf::EXEC_FRAMES.add(1);
        }
    } else if let Ok((frame, _)) = candidate {
        frame::free_frame(frame);
    }
    result.map(|_| ())
}

/// Resolve a write fault from user mode or the user copy routine. These
/// instructions run outside `OWNED`, so the handler can serialize with
/// concurrent writers and mapping changes.
pub fn resolve_write_fault(address: u64) -> crate::mm::paging::CowResolution {
    use crate::mm::paging::CowResolution;
    let Some(id) = active() else {
        return CowResolution::NotCow;
    };
    let owned = OWNED.lock();
    owned
        .iter()
        .find(|(owned_id, _)| *owned_id == id)
        .map_or(CowResolution::NotCow, |(_, owned)| {
            owned.space.resolve_write_fault(VirtAddr(address))
        })
}
