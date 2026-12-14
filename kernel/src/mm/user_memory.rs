//! Applying `brk`/`mmap`/`munmap`/`mprotect` to a process's page tables.
//! The memory map (`vma.rs`, host-tested) decides which pages change; this
//! maps, unmaps, or re-protects them. File snapshots are faulted in lazily.
//!
//! Every operation takes a copy of the memory map first, so a failure part
//! way through (out of frames) puts the map and the pages back to a
//! consistent state instead of leaving half a mapping behind.
//!
//! Device memory uses the same cache type as the kernel mapping and is
//! shared with forked children. Reclaimable backing stays pinned by the
//! page-table entries until the mapped pages are removed.

use crate::fs::{Errno, inode::DeviceMapping};
use crate::mm::address_space::{self, OwnedSpace, UserPageAccess};
use crate::mm::paging::{AddressSpace, MappingOwnership, PageFlags};
use crate::mm::uaccess::check_range;
use crate::mm::vma::{BrkChange, PAGE_SIZE, Protection, RegionKind, Span};
use crate::mm::{PhysFrame, VirtAddr, frame};
use crate::task::AddressSpaceId;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Maximum pages pinned by a single `pin_user_pages` call (256 MiB).
pub const MAX_PIN_PAGES: usize = 65_536;

pub(super) fn page_flags(protection: Protection) -> PageFlags {
    if protection.execute {
        PageFlags::USER_READ_EXECUTE
    } else if protection.write {
        PageFlags::USER_READ_WRITE
    } else {
        PageFlags::USER_READ
    }
}

fn pages(span: &Span) -> impl Iterator<Item = u64> + Clone {
    (span.start..span.end).step_by(PAGE_SIZE as usize)
}

/// Unmap every mapped page of `span`, release owned RAM frames, and collect any
/// removed device-mapping owners so callers can drop them AFTER releasing the
/// `OWNED` and `AddressSpace.state` `IrqSpinMutex`es.
fn unmap_span(space: &AddressSpace, span: &Span, dropped: &mut Vec<Arc<dyn Send + Sync>>) {
    for page in pages(span) {
        if let Ok((mapping, owner)) = space.unmap_mapping_deferred(VirtAddr(page)) {
            if mapping.ownership == MappingOwnership::Owned {
                frame::free_frame(mapping.frame);
            }
            if let Some(owner) = owner {
                dropped.push(owner);
            }
        }
    }
}

/// Back `span` with zeroed frames. On failure, the pages it did map are
/// unmapped again.
fn map_span(
    space: &mut AddressSpace,
    span: &Span,
    dropped: &mut Vec<Arc<dyn Send + Sync>>,
) -> Result<(), Errno> {
    for page in pages(span) {
        let mapped = frame::alloc_frame_zeroed()
            .ok_or(Errno::ENOMEM)
            .and_then(|new| {
                space
                    .map_owned(VirtAddr(page), new, page_flags(span.protection))
                    .map_err(|_| {
                        frame::free_frame(new);
                        Errno::ENOMEM
                    })
            });
        let protected = mapped.and_then(|()| {
            if span.protection == Protection::NONE {
                space
                    .protect_inaccessible(VirtAddr(page))
                    .map_err(|_| Errno::ENOMEM)
            } else {
                Ok(())
            }
        });
        if let Err(error) = protected {
            unmap_span(
                space,
                &Span {
                    start: span.start,
                    end: page + PAGE_SIZE,
                    protection: span.protection,
                },
                dropped,
            );
            return Err(error);
        }
    }
    Ok(())
}

fn with_space<R>(
    id: AddressSpaceId,
    operation: impl FnOnce(&mut OwnedSpace) -> Result<R, Errno>,
) -> Result<R, Errno> {
    address_space::with_owned_mut(id, operation).map_err(|_| Errno::ENOMEM)?
}

/// `brk`: returns the new break, or the unchanged one if it cannot move.
pub fn brk(id: AddressSpaceId, address: u64) -> u64 {
    let mut dropped = Vec::new();
    let result = with_space(id, |owned| {
        let current = owned.map.brk();
        if address == 0 {
            return Ok(current);
        }
        let saved = owned.map.clone();
        let Ok(change) = owned.map.set_brk(address) else {
            return Ok(current);
        };
        match change {
            BrkChange::Unchanged => {}
            BrkChange::Unmap(span) => unmap_span(&owned.space, &span, &mut dropped),
            BrkChange::Map(span) => {
                if map_span(&mut owned.space, &span, &mut dropped).is_err() {
                    owned.map = saved;
                    return Ok(current);
                }
            }
        }
        Ok(owned.map.brk())
    })
    .unwrap_or(0);
    drop(dropped);
    result
}

pub fn mmap(
    id: AddressSpaceId,
    hint: u64,
    length: u64,
    protection: Protection,
    fixed: bool,
) -> Result<u64, Errno> {
    let mut dropped = Vec::new();
    let result = with_space(id, |owned| {
        let change = owned.map.mmap(hint, length, protection, fixed)?;
        for span in &change.replaced {
            unmap_span(&owned.space, span, &mut dropped);
        }
        if !change.replaced.is_empty() {
            owned.space.prune_images(&owned.map);
        }
        Ok(change.address)
    });
    drop(dropped);
    result
}

pub fn mmap_file(
    id: AddressSpaceId,
    hint: u64,
    length: u64,
    protection: Protection,
    fixed: bool,
    inode: Arc<dyn crate::fs::Inode>,
    offset: u64,
    shared: bool,
) -> Result<u64, Errno> {
    use crate::exec::elf::{LoadPlan, Segment, SegmentFlags};
    use crate::mm::image::{Image, ImageSource};
    let (source, file_len) =
        if let Some(ram) = inode.as_any().downcast_ref::<crate::fs::ramfs::RamFile>() {
            if shared {
                return Err(Errno::EINVAL);
            }
            let snap = ram.snapshot();
            let len = snap.bytes().len() as u64;
            (ImageSource::RamSnapshot(snap), len)
        } else {
            let len = inode.stat().size;
            (ImageSource::Inode(inode), len)
        };
    let available = file_len.checked_sub(offset).ok_or(Errno::EINVAL)?;
    let size = length
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(Errno::ENOMEM)?;
    if size > available.next_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let mut dropped = Vec::new();
    with_space(id, |owned| {
        let index = owned.space.vacant_image();
        let mut map = owned.map.clone();
        let change = map.place(hint, length, protection, fixed, RegionKind::Image(index))?;
        let start = change.address;
        let segment = Segment {
            start,
            end: change.new.end,
            vaddr: start,
            file_offset: offset,
            file_size: available.min(size),
            mem_size: size,
            flags: SegmentFlags {
                read: protection.read,
                write: protection.write,
                execute: protection.execute,
            },
        };
        let image = Arc::try_new(Image {
            source,
            plan: LoadPlan {
                entry: 0,
                phdr_vaddr: 0,
                phnum: 0,
                segments: alloc::vec![segment],
            },
            shared,
        })
        .map_err(|_| Errno::ENOMEM)?;
        for span in &change.replaced {
            unmap_span(&owned.space, span, &mut dropped);
        }
        owned.space.bind_image(index, image);
        owned.map = map;
        if !change.replaced.is_empty() {
            owned.space.prune_images(&owned.map);
        }
        Ok(start)
    })
}

/// Device memory at `physical` (page-aligned) into the process.
pub fn mmap_device(
    id: AddressSpaceId,
    hint: u64,
    length: u64,
    protection: Protection,
    mapping: DeviceMapping,
    fixed: bool,
) -> Result<u64, Errno> {
    let physical = mapping.physical;
    let mut dropped = Vec::new();
    let result = with_space(id, |owned| {
        let saved = owned.map.clone();
        let change = owned
            .map
            .mmap_device(hint, length, protection, physical, fixed)?;
        for span in &change.replaced {
            unmap_span(&owned.space, span, &mut dropped);
        }
        if !change.replaced.is_empty() {
            owned.space.prune_images(&owned.map);
        }
        // Under `PAT_LAYOUT`:
        // - `(PWT=1, PCD=1)` = PAT index 3 = Strong Uncacheable (`UC`, matches `PageFlags::MMIO`)
        // - `(PWT=1, PCD=0)` = PAT index 1 = Write-Combining (`WC`)
        // - `(PWT=0, PCD=0)` = PAT index 0 = Write-Back (`WB`)
        let (pwt, pcd) = if mapping.uncacheable {
            (true, true)
        } else {
            (mapping.write_combining, false)
        };
        let flags = page_flags(protection).with_cache(pwt, pcd);
        let mut mapped = change.new.start;
        let mut result = Ok(());
        for (page_idx, page) in pages(&change.new).enumerate() {
            let frame_addr = match mapping.frames.as_deref() {
                Some(frames) => {
                    let Some(&addr) = frames.get(page_idx) else {
                        result = Err(Errno::EINVAL);
                        break;
                    };
                    addr
                }
                None => physical + (page - change.new.start),
            };
            let frame = crate::mm::PhysFrame(frame_addr);
            if owned
                .space
                .map_device(
                    VirtAddr(page),
                    frame,
                    flags,
                    mapping.dontfork,
                    mapping.owner.clone(),
                )
                .is_err()
            {
                result = Err(Errno::ENOMEM);
                break;
            }
            mapped = page + PAGE_SIZE;
            if protection == Protection::NONE
                && owned.space.protect_inaccessible(VirtAddr(page)).is_err()
            {
                result = Err(Errno::ENOMEM);
                break;
            }
        }
        if let Err(error) = result {
            unmap_span(
                &owned.space,
                &Span {
                    start: change.new.start,
                    end: mapped,
                    protection,
                },
                &mut dropped,
            );
            owned.map = saved;
            owned.map.remove(change.new.start, change.new.end);
            return Err(error);
        }
        Ok(change.address)
    });
    drop(dropped);
    result
}

pub fn munmap(id: AddressSpaceId, start: u64, length: u64) -> Result<(), Errno> {
    let mut dropped = Vec::new();
    let result = with_space(id, |owned| {
        for span in owned.map.munmap(start, length)? {
            unmap_span(&owned.space, &span, &mut dropped);
        }
        owned.space.prune_images(&owned.map);
        Ok(())
    });
    drop(dropped);
    result
}

pub fn mprotect(
    id: AddressSpaceId,
    start: u64,
    length: u64,
    protection: Protection,
) -> Result<(), Errno> {
    with_space(id, |owned| {
        let saved = owned.map.clone();
        let changed = owned.map.mprotect(start, length, protection)?;
        let map = &owned.map;
        let updates = changed.iter().flat_map(|span| {
            let flags = (span.protection != Protection::NONE).then(|| page_flags(span.protection));
            let may_be_absent = map
                .region_at(span.start)
                .is_some_and(|region| address_space::can_fault_in(region.kind));
            pages(span).map(move |page| (VirtAddr(page), flags, may_be_absent))
        });
        if owned.space.protect_pages(updates).is_err() {
            owned.map = saved;
            return Err(Errno::ENOMEM);
        }
        Ok(())
    })
}

/// Physical RAM frames pinned via [`pin_user_pages`]. Each frame holds an
/// independent reference count (`frame::frame_get`), released on drop.
pub struct PinnedPages {
    frames: Vec<PhysFrame>,
}

impl PinnedPages {
    pub fn frames(&self) -> &[PhysFrame] {
        &self.frames
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

impl Drop for PinnedPages {
    fn drop(&mut self) {
        for frame in self.frames.drain(..) {
            frame::frame_unpin(frame);
        }
    }
}

/// Pin `pages` contiguous user virtual pages starting at page-aligned
/// `user_vaddr` in `id`, resolving copy-on-write if `writable` is true.
///
/// Rejects unmapped pages, `PROT_NONE`, non-writable regions (when `writable`
/// is true), borrowed device MMIO regions, and requests above `MAX_PIN_PAGES`.
/// On error mid-way, any frames already pinned are unpinned cleanly.
pub fn pin_user_pages(
    id: AddressSpaceId,
    user_vaddr: u64,
    pages: usize,
    writable: bool,
) -> Result<PinnedPages, Errno> {
    if pages == 0 || pages > MAX_PIN_PAGES || (user_vaddr & (PAGE_SIZE - 1)) != 0 {
        return Err(Errno::EINVAL);
    }
    let length = (pages as u64).checked_mul(PAGE_SIZE).ok_or(Errno::EINVAL)?;
    let length_usize = usize::try_from(length).map_err(|_| Errno::EINVAL)?;
    check_range(user_vaddr, length_usize)?;

    let mut frames = Vec::new();
    frames.try_reserve_exact(pages).map_err(|_| Errno::ENOMEM)?;

    let addresses = (user_vaddr..user_vaddr + length).step_by(PAGE_SIZE as usize);
    let may_fault = with_space(id, |owned| {
        let mut may_fault = false;
        for page in addresses.clone() {
            let kind = validate_pin_page(owned, page, writable)?;
            may_fault |= address_space::can_fault_in(kind);
        }
        Ok(may_fault)
    })?;
    if may_fault {
        let access = if writable {
            UserPageAccess::Write
        } else {
            UserPageAccess::Read
        };
        for page in addresses.clone() {
            address_space::fault_in_user_page(id, page, access)?;
        }
    }

    with_space(id, |owned| {
        let mut pinned = PinnedPages { frames };
        for page in addresses {
            validate_pin_page(owned, page, writable)?;
            let frame = owned.space.pin_owned_page(VirtAddr(page), writable)?;
            pinned.frames.push(frame);
        }
        Ok(pinned)
    })
}

fn validate_pin_page(owned: &OwnedSpace, page: u64, writable: bool) -> Result<RegionKind, Errno> {
    let region = owned.map.region_at(page).ok_or(Errno::EFAULT)?;
    if matches!(
        region.kind,
        RegionKind::Device { .. } | RegionKind::Vvar | RegionKind::Vdso
    ) {
        return Err(Errno::EINVAL);
    }
    if !region.protection.read || (writable && !region.protection.write) {
        return Err(Errno::EACCES);
    }
    Ok(region.kind)
}
