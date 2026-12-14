use crate::sync::IrqSpinMutex;
use core::alloc::{GlobalAlloc, Layout};
use core::mem::{align_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::mm::{PhysAddr, PhysFrame, VirtAddr};

/// The kernel heap: a static byte array in .bss.
///
/// Embedding the heap here means the linker places it after all code/data sections,
/// so it is safe in both BIOS mode (where it falls after the kernel image) and
/// UEFI mode (where OVMF loads the EFI binary into low RAM and 0x400000 conflicts).
pub const HEAP_SIZE: usize = 10 * 1024 * 1024; // 10 MiB
const SMALL_CLASSES: [usize; 9] = [16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
const SMALL_REFILL_BLOCKS: usize = 32;

#[repr(C, align(4096))]
struct HeapStorage([u8; HEAP_SIZE]);

static mut HEAP_STORAGE: HeapStorage = HeapStorage([0u8; HEAP_SIZE]);
static HEAP_INITIALIZED: AtomicBool = AtomicBool::new(false);
// Allocations above the largest small class get their own pages in the kernel
// VM window (see `mm::layout`), so they never fragment the static heap.
const PAGE_HEAP_BASE: usize = crate::mm::layout::PAGE_HEAP_BASE as usize;
const PAGE_HEAP_PAGES: usize = (crate::mm::layout::PAGE_HEAP_SIZE / 4096) as usize;
const PAGE_HEAP_UNMAP_BATCH: usize = 256;
const PAGE_HEAP_FULL_FLUSH_THRESHOLD: usize = 32;
static PAGE_HEAP_READY: AtomicBool = AtomicBool::new(false);
/// Lower bound on the first free page index in `PAGE_HEAP_BITMAP`.
///
/// Invariant (under `PAGE_HEAP_LOCK`): every page `< PAGE_HEAP_CURSOR` is
/// currently allocated. Reclaiming freed low slots on `page_dealloc` keeps
/// repeated large allocations inside already-populated kernel page tables
/// instead of marching forward through the 1 GiB page-heap VA window.
static PAGE_HEAP_CURSOR: AtomicUsize = AtomicUsize::new(0);
static PAGE_HEAP_LOCK: IrqSpinMutex<()> = IrqSpinMutex::new(());
static mut PAGE_HEAP_BITMAP: [u64; PAGE_HEAP_PAGES / 64] = [0; PAGE_HEAP_PAGES / 64];
static SMALL_USAGE: [core::sync::atomic::AtomicUsize; SMALL_CLASSES.len()] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static PAGE_COUNT: AtomicUsize = AtomicUsize::new(0);
static PAGE_HEAP_MAPPED: AtomicUsize = AtomicUsize::new(0);
static SMALL_SLAB_FRAMES: AtomicUsize = AtomicUsize::new(0);
static LARGE_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static FAILED_ALLOCS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapStats {
    pub small_class_usage: [usize; SMALL_CLASSES.len()],
    pub page_count: usize,
    pub large_allocations: usize,
    pub failed_allocations: usize,
    pub largest_free_extent: usize,
    /// Pages currently mapped by the page-backed heap.
    pub page_heap_pages: usize,
}

/// Physical / load address of the embedded heap storage (for reservations).
#[inline]
pub fn heap_phys_start() -> u64 {
    // SAFETY: we only read the address, never the contents at this point.
    crate::mm::layout::static_phys(core::ptr::addr_of!(HEAP_STORAGE))
}

/// Virtual address used by the freelist after higher-half activate.
///
/// Before paging is active this equals the physical load address; afterwards
/// it is the direct-map alias so freelist traffic does not depend on the
/// mutable BIOS bootstrap identity map.
#[inline]
pub fn heap_virt_start() -> usize {
    let phys = heap_phys_start();
    if crate::mm::paging::is_active() {
        (crate::mm::paging::KERNEL_VIRT_BASE + phys) as usize
    } else {
        phys as usize
    }
}

/// Display / shell helper: prefer the virtual base the allocator uses.
#[inline]
pub fn heap_start() -> usize {
    heap_virt_start()
}

pub fn heap_start_display() -> usize {
    heap_start()
}

struct ListNode {
    size: usize,
    next: Option<&'static mut ListNode>,
}

impl ListNode {
    const fn new(size: usize) -> Self {
        Self { size, next: None }
    }

    fn start_addr(&self) -> usize {
        self as *const Self as usize
    }

    fn end_addr(&self) -> usize {
        self.start_addr().saturating_add(self.size)
    }
}

pub struct LinkedListAllocator {
    head: ListNode,
    // Addresses are used instead of raw pointers so the metadata remains
    // Send and can be protected by SpinMutex.
    small_heads: [usize; SMALL_CLASSES.len()],
}

impl LinkedListAllocator {
    pub const fn new() -> Self {
        Self {
            head: ListNode::new(0),
            small_heads: [0; SMALL_CLASSES.len()],
        }
    }

    /// Initializes the linked list allocator with a memory region.
    ///
    /// # Safety
    /// The caller must ensure that the given memory region is valid, writable,
    /// and not used elsewhere.
    pub unsafe fn init(&mut self, heap_start: usize, heap_size: usize) -> bool {
        // Do not depend on firmware/bootloader BSS semantics. BIOS startup
        // clears the image BSS, but the allocator must also be self-contained
        // when initialized and must never retain a stale sentinel link.
        self.head = ListNode::new(0);
        self.small_heads = [0; SMALL_CLASSES.len()];
        unsafe { self.add_free_region(heap_start, heap_size) }
    }

    /// Adds a free memory chunk to the allocator free list, merging adjacent regions.
    unsafe fn add_free_region(&mut self, addr: usize, size: usize) -> bool {
        unsafe {
            if align_up(addr, align_of::<ListNode>()) != Some(addr) || size < size_of::<ListNode>()
            {
                return false;
            }
            let Some(end) = addr.checked_add(size) else {
                return false;
            };
            let mut previous: *mut ListNode = &mut self.head;
            while let Some(node) = (*previous).next.as_deref_mut() {
                if end <= node.start_addr() {
                    break;
                }
                if addr < node.end_addr() && end > node.start_addr() {
                    return false;
                }
                previous = node as *mut ListNode;
            }
            let next = (*previous).next.take();
            let node_ptr = addr as *mut ListNode;
            node_ptr.write(ListNode { size, next });
            (*previous).next = Some(&mut *node_ptr);

            let inserted = &mut **(*previous).next.as_mut().unwrap() as *mut ListNode;
            let merged = if !core::ptr::eq(previous, &mut self.head as *mut ListNode)
                && (*previous).end_addr() == addr
            {
                (*previous).size += size;
                (*previous).next = (*inserted).next.take();
                previous
            } else {
                inserted
            };
            if let Some(successor) = (*merged).next.as_mut()
                && (*merged).end_addr() == successor.start_addr()
            {
                (*merged).size += successor.size;
                (*merged).next = successor.next.take();
            }
            true
        }
    }

    /// Finds a free region and removes it from the free list.
    fn find_region(&mut self, size: usize, align: usize) -> Option<(usize, usize, usize)> {
        let mut current = &mut self.head;

        while let Some(ref mut region) = current.next {
            if let Ok(alloc_start) = Self::alloc_from_region(region, size, align) {
                let start = region.start_addr();
                let end = region.end_addr();
                let next = region.next.take();
                let ret = Some((start, end, alloc_start));
                current.next = next;
                return ret;
            } else {
                current = current.next.as_mut().unwrap();
            }
        }

        None
    }

    /// Attempts to allocate from a single free region.
    fn alloc_from_region(region: &ListNode, size: usize, align: usize) -> Result<usize, ()> {
        let alloc_start = align_up(region.start_addr(), align).ok_or(())?;
        let prefix_size = alloc_start.checked_sub(region.start_addr()).ok_or(())?;
        if prefix_size != 0 && prefix_size < size_of::<ListNode>() {
            return Err(());
        }
        let alloc_end = alloc_start.checked_add(size).ok_or(())?;

        if alloc_end > region.end_addr() {
            return Err(());
        }

        let excess_size = region.end_addr() - alloc_end;
        if excess_size > 0 && excess_size < size_of::<ListNode>() {
            // Cannot hold a ListNode in the remaining chunk
            return Err(());
        }

        Ok(alloc_start)
    }

    /// Calculates size adjustment for ListNode alignment.
    fn size_align(layout: Layout) -> Option<(usize, usize)> {
        let layout = layout.align_to(align_of::<ListNode>()).ok()?.pad_to_align();
        if layout.size() > SMALL_CLASSES[SMALL_CLASSES.len() - 1] {
            let size = layout
                .size()
                .checked_add(4095)?
                .checked_div(4096)?
                .checked_mul(4096)?;
            Some((size, layout.align().max(4096)))
        } else {
            Some((layout.size().max(size_of::<ListNode>()), layout.align()))
        }
    }

    fn small_class(layout: Layout) -> Option<usize> {
        let required = layout.size().max(layout.align()).max(16);
        SMALL_CLASSES.iter().position(|size| *size >= required)
    }

    /// Carve a class-sized, class-aligned run of blocks for `class`. Under
    /// fragmentation the run shrinks down to a single block; the small path
    /// never falls back to the general list, so every pointer on a class list
    /// is exactly one carved block and `dealloc` may route by `Layout` alone.
    unsafe fn refill_small(&mut self, class: usize) -> Option<usize> {
        let block = SMALL_CLASSES[class];
        let mut blocks = SMALL_REFILL_BLOCKS;
        let (total, (region_start, region_end, alloc_start)) = loop {
            let total = block.checked_mul(blocks)?;
            if let Some(region) = self.find_region(total, block) {
                break (total, region);
            }
            if blocks == 1 {
                return None;
            }
            blocks /= 2;
        };
        let prefix = alloc_start - region_start;
        let end = alloc_start.checked_add(total)?;
        let suffix = region_end - end;
        if prefix != 0 {
            unsafe {
                self.add_free_region(region_start, prefix);
            }
        }
        if suffix != 0 {
            unsafe {
                self.add_free_region(end, suffix);
            }
        }
        for offset in (block..total).step_by(block) {
            let address = alloc_start + offset;
            unsafe {
                *(address as *mut usize) = self.small_heads[class];
            }
            self.small_heads[class] = address;
        }
        Some(alloc_start)
    }

    fn has_small_free(&self) -> bool {
        self.small_heads.iter().any(|head| *head != 0)
    }
}

impl Default for LinkedListAllocator {
    fn default() -> Self {
        Self::new()
    }
}

pub struct LockedHeap(IrqSpinMutex<LinkedListAllocator>);

impl LockedHeap {
    pub const fn empty() -> Self {
        Self(IrqSpinMutex::new(LinkedListAllocator::new()))
    }

    /// Initializes the heap with start address and size.
    ///
    /// # Safety
    /// Must only be called once with valid, mapped physical memory.
    pub unsafe fn init(&self, heap_start: usize, heap_size: usize) -> bool {
        unsafe { self.0.lock().init(heap_start, heap_size) }
    }
}

unsafe impl GlobalAlloc for LockedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Interrupt handlers must not allocate: it is slow, and a large
        // allocation maps page-heap pages. Queues used from IRQs reserve
        // their capacity in task context instead.
        debug_assert!(
            !crate::arch::x86_64::irq::in_interrupt(),
            "heap allocation in interrupt context ({} bytes)",
            layout.size()
        );
        if layout.size() > SMALL_CLASSES[SMALL_CLASSES.len() - 1]
            && PAGE_HEAP_READY.load(Ordering::Acquire)
        {
            return page_alloc(layout).map_or(ptr::null_mut(), |address| address as *mut u8);
        }
        let Some((size, align)) = LinkedListAllocator::size_align(layout) else {
            FAILED_ALLOCS.fetch_add(1, Ordering::Relaxed);
            return ptr::null_mut();
        };
        if let Some(class) = LinkedListAllocator::small_class(layout) {
            let address = {
                let mut allocator = self.0.lock();
                if allocator.small_heads[class] != 0 {
                    let address = allocator.small_heads[class];
                    allocator.small_heads[class] = unsafe { *(address as *mut usize) };
                    address
                } else {
                    unsafe { allocator.refill_small(class) }.unwrap_or(0)
                }
            };
            let address = if address != 0 {
                address
            } else if PAGE_HEAP_READY.load(Ordering::Acquire) {
                refill_small_from_frame(class).unwrap_or(0)
            } else {
                0
            };
            if address == 0 {
                // Falling through to the general list would hand out a block
                // that dealloc later threads onto this class list.
                FAILED_ALLOCS.fetch_add(1, Ordering::Relaxed);
                return ptr::null_mut();
            }
            SMALL_USAGE[class].fetch_add(1, Ordering::Relaxed);
            return address as *mut u8;
        }

        let mut allocator = self.0.lock();

        if let Some((region_start, region_end, alloc_start)) = allocator.find_region(size, align) {
            let Some(alloc_end) = alloc_start.checked_add(size) else {
                return ptr::null_mut();
            };
            let prefix_size = alloc_start - region_start;
            let excess_size = region_end - alloc_end;
            if prefix_size > 0 {
                let _ = unsafe { allocator.add_free_region(region_start, prefix_size) };
            }

            if excess_size > 0 {
                unsafe {
                    allocator.add_free_region(alloc_end, excess_size);
                }
            }

            LARGE_ALLOCS.fetch_add(1, Ordering::Relaxed);
            PAGE_COUNT.fetch_add(size.div_ceil(4096), Ordering::Relaxed);
            alloc_start as *mut u8
        } else {
            FAILED_ALLOCS.fetch_add(1, Ordering::Relaxed);
            ptr::null_mut()
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        debug_assert!(
            !crate::arch::x86_64::irq::in_interrupt(),
            "heap free in interrupt context ({} bytes)",
            layout.size()
        );
        if (ptr as usize) >= PAGE_HEAP_BASE
            && (ptr as usize) < PAGE_HEAP_BASE + PAGE_HEAP_PAGES * 4096
        {
            page_dealloc(ptr as usize, layout);
            return;
        }
        let Some((size, _)) = LinkedListAllocator::size_align(layout) else {
            return;
        };
        let mut allocator = self.0.lock();
        if let Some(class) = LinkedListAllocator::small_class(layout) {
            SMALL_USAGE[class].fetch_sub(1, Ordering::Relaxed);
            let address = ptr as usize;
            unsafe {
                *(address as *mut usize) = allocator.small_heads[class];
            }
            allocator.small_heads[class] = address;
        } else {
            LARGE_ALLOCS.fetch_sub(1, Ordering::Relaxed);
            PAGE_COUNT.fetch_sub(size.div_ceil(4096), Ordering::Relaxed);
            unsafe {
                let _ = allocator.add_free_region(ptr as usize, size);
            }
        }
    }
}

pub fn stats() -> HeapStats {
    let mut result = HeapStats {
        page_count: PAGE_COUNT.load(Ordering::Relaxed),
        large_allocations: LARGE_ALLOCS.load(Ordering::Relaxed),
        failed_allocations: FAILED_ALLOCS.load(Ordering::Relaxed),
        page_heap_pages: PAGE_HEAP_MAPPED.load(Ordering::Relaxed),
        ..HeapStats::default()
    };
    for (slot, usage) in result.small_class_usage.iter_mut().zip(SMALL_USAGE.iter()) {
        *slot = usage.load(Ordering::Relaxed);
    }
    if let Some(allocator) = ALLOCATOR.0.try_lock() {
        result.largest_free_extent = allocator
            .head
            .next
            .as_deref()
            .map(|node| {
                let mut largest = node.size;
                let mut current = node.next.as_deref();
                while let Some(next) = current {
                    largest = largest.max(next.size);
                    current = next.next.as_deref();
                }
                largest
            })
            .unwrap_or(0);
    }
    result
}

/// Dynamically grow a small-object size class by carving a direct-mapped 4 KiB
/// physical frame when the 10 MiB static bootstrap heap is exhausted.
///
/// Called with `ALLOCATOR` unlocked so `frame::alloc_frame` can safely run
/// clean-page reclaim (which drops `Arc`s and calls `dealloc`) without
/// recursing into the heap lock.
fn refill_small_from_frame(class: usize) -> Option<usize> {
    let block = SMALL_CLASSES[class];
    debug_assert!(4096usize.is_multiple_of(block));
    let frame = crate::mm::frame::alloc_frame()?;
    let base = crate::mm::paging::phys_to_virt(PhysAddr(frame.0)).0 as usize;
    SMALL_SLAB_FRAMES.fetch_add(1, Ordering::Relaxed);
    let mut allocator = ALLOCATOR.0.lock();
    for offset in (block..4096).step_by(block) {
        let address = base + offset;
        unsafe {
            *(address as *mut usize) = allocator.small_heads[class];
        }
        allocator.small_heads[class] = address;
    }
    Some(base)
}

fn page_size_align(layout: Layout) -> Option<(usize, usize)> {
    let size = layout
        .size()
        .checked_add(4095)?
        .checked_div(4096)?
        .checked_mul(4096)?;
    Some((size, layout.align().max(4096)))
}

fn page_alloc(layout: Layout) -> Option<usize> {
    let (bytes, align) = page_size_align(layout)?;
    let pages = bytes / 4096;
    let align_pages = align.div_ceil(4096).next_power_of_two();
    let start = {
        let _guard = PAGE_HEAP_LOCK.lock();
        let is_free = |candidate: usize| {
            (candidate..candidate + pages)
                .all(|page| unsafe { PAGE_HEAP_BITMAP[page / 64] & (1u64 << (page % 64)) == 0 })
        };
        let last = PAGE_HEAP_PAGES.checked_sub(pages)?;
        let mut hint = PAGE_HEAP_CURSOR.load(Ordering::Relaxed);
        while hint < PAGE_HEAP_PAGES {
            if hint.is_multiple_of(64)
                && hint + 64 <= PAGE_HEAP_PAGES
                && unsafe { PAGE_HEAP_BITMAP[hint / 64] == u64::MAX }
            {
                hint += 64;
                continue;
            }
            if unsafe { PAGE_HEAP_BITMAP[hint / 64] & (1u64 << (hint % 64)) == 0 } {
                break;
            }
            hint += 1;
        }
        let first = hint.checked_next_multiple_of(align_pages)?;
        let found = (first..=last)
            .step_by(align_pages)
            .find(|&candidate| is_free(candidate))?;
        for page in found..found + pages {
            unsafe {
                PAGE_HEAP_BITMAP[page / 64] |= 1u64 << (page % 64);
            }
        }
        if found == hint {
            hint = found + pages;
        }
        PAGE_HEAP_CURSOR.store(hint, Ordering::Relaxed);
        found
    };
    let mut mapped = 0usize;
    while mapped < pages {
        let Some(frame) = crate::mm::frame::alloc_frame() else {
            break;
        };
        let virtual_address = VirtAddr((PAGE_HEAP_BASE + (start + mapped) * 4096) as u64);
        if crate::mm::paging::map_page(
            virtual_address,
            PhysAddr(frame.0),
            crate::mm::paging::PageFlags::WRITABLE,
        )
        .is_err()
        {
            crate::mm::frame::free_frame(frame);
            break;
        }
        mapped += 1;
    }
    if mapped != pages {
        unmap_heap_frames(start, mapped);
        release_heap_slots(start, pages);
        return None;
    }
    LARGE_ALLOCS.fetch_add(1, Ordering::Relaxed);
    PAGE_COUNT.fetch_add(pages, Ordering::Relaxed);
    PAGE_HEAP_MAPPED.fetch_add(pages, Ordering::Relaxed);
    Some(PAGE_HEAP_BASE + start * 4096)
}

fn page_dealloc(pointer: usize, layout: Layout) {
    let Some((bytes, _)) = page_size_align(layout) else {
        return;
    };
    let start = (pointer - PAGE_HEAP_BASE) / 4096;
    let pages = bytes / 4096;
    let valid = {
        let _guard = PAGE_HEAP_LOCK.lock();
        if start
            .checked_add(pages)
            .is_none_or(|end| end > PAGE_HEAP_PAGES)
        {
            return;
        }
        (start..start + pages)
            .all(|page| unsafe { PAGE_HEAP_BITMAP[page / 64] & (1u64 << (page % 64)) != 0 })
    };
    if !valid {
        return;
    }
    unmap_heap_frames(start, pages);
    release_heap_slots(start, pages);
    LARGE_ALLOCS.fetch_sub(1, Ordering::Relaxed);
    PAGE_COUNT.fetch_sub(pages, Ordering::Relaxed);
    PAGE_HEAP_MAPPED.fetch_sub(pages, Ordering::Relaxed);
}

fn unmap_heap_frames(start: usize, pages: usize) {
    let flush_all = pages > PAGE_HEAP_FULL_FLUSH_THRESHOLD;
    let mut frames = [PhysFrame(0); PAGE_HEAP_UNMAP_BATCH];
    for offset in (0..pages).step_by(PAGE_HEAP_UNMAP_BATCH) {
        let count = (pages - offset).min(PAGE_HEAP_UNMAP_BATCH);
        let base = VirtAddr((PAGE_HEAP_BASE + (start + offset) * 4096) as u64);
        let removed = crate::mm::paging::unmap_heap_pages(base, &mut frames[..count], flush_all);
        for &frame in &frames[..removed] {
            crate::mm::frame::free_frame(frame);
        }
    }
}

// The caller completes all shootdowns before allowing another allocation to
// reserve this virtual address span.
fn release_heap_slots(start: usize, pages: usize) {
    let _guard = PAGE_HEAP_LOCK.lock();
    for page in start..start + pages {
        unsafe {
            PAGE_HEAP_BITMAP[page / 64] &= !(1u64 << (page % 64));
        }
    }
    PAGE_HEAP_CURSOR.fetch_min(start, Ordering::Relaxed);
}

#[inline]
fn align_up(addr: usize, align: usize) -> Option<usize> {
    if !align.is_power_of_two() {
        return None;
    }
    addr.checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

#[global_allocator]
pub static ALLOCATOR: LockedHeap = LockedHeap::empty();

pub(crate) fn validate() -> bool {
    check().is_ok()
}

pub(crate) fn validate_reason() -> &'static str {
    check().err().unwrap_or("valid")
}

/// Walk the general free list and every small-class list, verifying bounds,
/// ordering, alignment, and termination.
fn check() -> Result<(), &'static str> {
    let Some(allocator) = ALLOCATOR.0.try_lock() else {
        return Err("allocator lock held");
    };
    let start = heap_virt_start();
    let end = start.checked_add(HEAP_SIZE).ok_or("heap range overflow")?;
    let mut previous_end = start;
    let mut count = 0;
    let mut node = allocator.head.next.as_deref();
    while let Some(current) = node {
        count += 1;
        if count > HEAP_SIZE / size_of::<ListNode>() + 1 {
            return Err("free list too long or cyclic");
        }
        let node_start = current.start_addr();
        let node_end = node_start
            .checked_add(current.size)
            .ok_or("free node range overflow")?;
        if node_start % align_of::<ListNode>() != 0 {
            return Err("free node misaligned");
        }
        if current.size < size_of::<ListNode>() {
            return Err("free node too small");
        }
        if node_start < start || node_end > end {
            return Err("free node outside heap");
        }
        if node_start < previous_end {
            return Err("free nodes overlap or are unsorted");
        }
        previous_end = node_end;
        node = current.next.as_deref();
    }
    if HEAP_INITIALIZED.load(Ordering::Acquire) && count == 0 && !allocator.has_small_free() {
        return Err("free list empty after initialization");
    }
    let dynamic_bytes = SMALL_SLAB_FRAMES.load(Ordering::Relaxed).saturating_mul(4096);
    let direct_start = crate::mm::layout::DIRECT_MAP_BASE as usize;
    let direct_end = direct_start.saturating_add(crate::mm::layout::DIRECT_MAP_LIMIT as usize);
    for (class, head) in allocator.small_heads.iter().enumerate() {
        let block = SMALL_CLASSES[class];
        let max_blocks = HEAP_SIZE.saturating_add(dynamic_bytes) / block + 1;
        let mut current = *head;
        let mut seen = 0;
        while current != 0 {
            if seen > max_blocks {
                return Err("small-class list too long or cyclic");
            }
            let Some(node_end) = current.checked_add(block) else {
                return Err("small-class block overflow");
            };
            let in_static = current >= start && node_end <= end;
            let in_dynamic =
                dynamic_bytes > 0 && current >= direct_start && node_end <= direct_end;
            if !in_static && !in_dynamic {
                return Err("small-class block outside heap");
            }
            if current % block != 0 {
                return Err("small-class block misaligned");
            }
            current = unsafe { *(current as *const usize) };
            seen += 1;
        }
    }
    Ok(())
}

/// Route large allocations to the page heap from now on.
pub fn enable_page_heap() {
    PAGE_HEAP_READY.store(true, Ordering::Release);
}

pub fn page_heap_enabled() -> bool {
    PAGE_HEAP_READY.load(Ordering::Acquire)
}

pub fn init() {
    let start = heap_virt_start();
    let initialized = unsafe { ALLOCATOR.init(start, HEAP_SIZE) };
    if initialized {
        HEAP_INITIALIZED.store(true, Ordering::Release);
        // Large allocations stay on the static heap until `enable_page_heap`:
        // the page heap maps into shared kernel slots, which only exist once
        // paging is final.
        PAGE_HEAP_READY.store(false, Ordering::Release);
    }
    if !initialized || !validate() {
        crate::serial_println!(
            "Memory: fatal heap initialization failure: {}.",
            validate_reason()
        );
    }
}
