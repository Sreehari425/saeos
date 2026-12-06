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

use crate::mm::frame::PhysFrame;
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

/// A write fault at `address` in the active address space: if it hit a
/// copy-on-write page, give this process its own copy.
///
/// When `blocking` is true (user-mode `#PF` or `copy_to_user` fixupable `#PF`),
/// this CPU cannot hold `OWNED`, so taking `OWNED.lock()` prevents spurious
/// `SIGSEGV` under SMP contention. For unexpected kernel faults (`blocking ==
/// false`), `try_lock()` avoids self-deadlocking if this CPU already holds it.
pub fn resolve_cow(address: u64, blocking: bool) -> crate::mm::paging::CowResolution {
    use crate::mm::paging::CowResolution;
    let Some(id) = active() else {
        return CowResolution::NotCow;
    };
    let owned = if blocking {
        OWNED.lock()
    } else {
        let Some(guard) = OWNED.try_lock() else {
            return CowResolution::NotCow;
        };
        guard
    };
    owned
        .iter()
        .find(|(owned_id, _)| *owned_id == id)
        .map_or(CowResolution::NotCow, |(_, owned)| {
            owned.space.resolve_cow(crate::mm::VirtAddr(address))
        })
}
