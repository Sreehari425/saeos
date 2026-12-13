//! The global allocator: the size-class heap (`heap.rs`) growing with
//! `brk`, large blocks with `mmap`. User programs are single-threaded so
//! far; a spin lock keeps it correct if that changes.

use crate::heap::{Heap, Source};
use crate::raw;
use crate::sync::RawMutex;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

// Private auditor heaps do not share the application's brk. Maintain an
// intrusive list under the allocator lock to undo even a rejected la_version.
#[cfg(feature = "shared-libc")]
#[repr(C)]
struct Region {
    prev: *mut Region,
    next: *mut Region,
    size: usize,
}
#[cfg(feature = "shared-libc")]
static mut REGIONS: *mut Region = core::ptr::null_mut();
#[cfg(feature = "shared-libc")]
pub(crate) unsafe fn release_private() {
    // Only called after the last access to this isolated libc instance.
    unsafe {
        while !REGIONS.is_null() {
            let p = REGIONS;
            REGIONS = (*p).next;
            raw::munmap(p as u64, (*p).size as u64);
        }
    }
}
pub struct SyscallSource;

impl Source for SyscallSource {
    fn grow(&mut self, bytes: usize) -> Option<*mut u8> {
        #[cfg(feature = "shared-libc")]
        if crate::dynamic::PRIVATE.load(core::sync::atomic::Ordering::Acquire) {
            return self.map(bytes);
        }
        // Ask each time: the program may move the break itself. Growth that
        // is not contiguous with the last is fine (the heap starts afresh).
        let start = raw::brk(0);
        let wanted = start.checked_add(bytes as u64)?;
        // brk returns the new break, or the old one if it could not move.
        if raw::brk(wanted) != wanted {
            return None;
        }
        Some(start as *mut u8)
    }

    fn map(&mut self, bytes: usize) -> Option<*mut u8> {
        #[cfg(feature = "shared-libc")]
        if crate::dynamic::PRIVATE.load(core::sync::atomic::Ordering::Acquire) {
            let size = bytes.checked_add(4096)?;
            let a = raw::mmap_anonymous(0, size as u64, raw::PROT_READ | raw::PROT_WRITE, 0);
            if a <= 0 {
                return None;
            }
            let r = a as *mut Region;
            unsafe {
                r.write(Region {
                    prev: core::ptr::null_mut(),
                    next: REGIONS,
                    size,
                });
                if !REGIONS.is_null() {
                    (*REGIONS).prev = r
                }
                REGIONS = r;
                return Some((r as *mut u8).add(4096));
            }
        }
        let address = raw::mmap_anonymous(0, bytes as u64, raw::PROT_READ | raw::PROT_WRITE, 0);
        (address > 0).then_some(address as *mut u8)
    }

    fn unmap(&mut self, address: *mut u8, bytes: usize) {
        #[cfg(feature = "shared-libc")]
        if crate::dynamic::PRIVATE.load(core::sync::atomic::Ordering::Acquire) {
            unsafe {
                let r = address.sub(4096).cast::<Region>();
                if (*r).prev.is_null() {
                    REGIONS = (*r).next
                } else {
                    (*(*r).prev).next = (*r).next
                }
                if !(*r).next.is_null() {
                    (*(*r).next).prev = (*r).prev
                }
                raw::munmap(r as u64, (*r).size as u64);
            }
            return;
        }
        raw::munmap(address as u64, bytes as u64);
    }
}

pub struct Allocator {
    lock: RawMutex,
    heap: UnsafeCell<Heap<SyscallSource>>,
}

unsafe impl Sync for Allocator {}

impl Allocator {
    const fn new() -> Self {
        Self {
            lock: RawMutex::new(),
            heap: UnsafeCell::new(Heap::new(SyscallSource)),
        }
    }

    fn with<R>(&self, operation: impl FnOnce(&mut Heap<SyscallSource>) -> R) -> R {
        self.lock.lock();
        let result = operation(unsafe { &mut *self.heap.get() });
        self.lock.unlock();
        result
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(feature = "runtime-test-hooks")]
        if crate::test_hooks::fail_allocation() {
            return core::ptr::null_mut();
        }
        let p = self.with(|heap| heap.alloc(layout));
        #[cfg(feature = "runtime-test-hooks")]
        if !p.is_null() {
            crate::test_hooks::allocation(1);
        }
        p
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        #[cfg(feature = "runtime-test-hooks")]
        crate::test_hooks::allocation(-1);
        self.with(|heap| unsafe { heap.dealloc(block, layout) })
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(feature = "runtime-test-hooks")]
        if crate::test_hooks::fail_allocation() {
            return core::ptr::null_mut();
        }
        self.with(|heap| unsafe { heap.realloc(block, layout, new_size) })
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator::new();
