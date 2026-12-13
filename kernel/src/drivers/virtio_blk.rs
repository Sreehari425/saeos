//! Modern VirtIO 1.0 PCI block device driver (`virtio-blk`).
//!
//! Supports multi-queue (`VIRTIO_BLK_F_MQ`) per-CPU virtqueues with MSI-X
//! affinity, pipelined in-flight requests, multi-descriptor scatter-gather DMA
//! (zero-copy over direct-mapped frames when the IOMMU is bypassed, and a
//! pre-mapped per-slot DMA pool when `VIRTIO_F_ACCESS_PLATFORM` is active),
//! `VIRTIO_RING_F_EVENT_IDX`, and `VIRTIO_BLK_T_FLUSH` durability barriers.

/// VirtIO block request types (VirtIO 1.0 §5.2.6).
pub const REQ_IN: u32 = 0;
pub const REQ_OUT: u32 = 1;
pub const REQ_FLUSH: u32 = 4;

/// VirtIO block status bytes.
pub const STATUS_OK: u8 = 0;
pub const STATUS_IOERR: u8 = 1;
pub const STATUS_UNSUPP: u8 = 2;

/// VirtIO block feature bits (low 32-bit feature bank).
pub const F_SIZE_MAX: u32 = 1 << 1;
pub const F_SEG_MAX: u32 = 1 << 2;
pub const F_RO: u32 = 1 << 5;
pub const F_BLK_SIZE: u32 = 1 << 6;
pub const F_FLUSH: u32 = 1 << 9;
pub const F_MQ: u32 = 1 << 12;
pub const F_RING_EVENT_IDX: u32 = 1 << 29;

/// VirtIO split-ring descriptor flags.
pub const DESC_F_NEXT: u16 = 1;
pub const DESC_F_WRITE: u16 = 2;

/// VirtIO split-ring `vring_need_event(event_idx, new_idx, old_idx)` (spec §2.7.7.2).
pub const fn vring_need_event(event: u16, new_idx: u16, old_idx: u16) -> bool {
    new_idx.wrapping_sub(event).wrapping_sub(1) < new_idx.wrapping_sub(old_idx)
}

/// Byte offsets of descriptor, available, and used rings inside a contiguous
/// queue DMA buffer for `queue_size` entries (must be a power of two).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    pub queue_size: u16,
    pub desc_offset: u64,
    pub avail_offset: u64,
    pub used_offset: u64,
    pub total_bytes: usize,
}

impl RingLayout {
    pub const fn new(queue_size: u16) -> Option<Self> {
        if queue_size == 0 || !queue_size.is_power_of_two() {
            return None;
        }
        let q = queue_size as u64;
        let desc_offset = 0;
        let avail_offset = q * 16;
        let avail_end = avail_offset + 6 + q * 2;
        let used_offset = (avail_end + 63) & !63;
        let used_end = used_offset + 6 + q * 8;
        let total_bytes = ((used_end + 63) & !63) as usize;
        Some(Self {
            queue_size,
            desc_offset,
            avail_offset,
            used_offset,
            total_bytes,
        })
    }
}

/// Encode a 16-byte VirtIO block request header.
pub const fn encode_header(req_type: u32, sector: u64) -> [u8; 16] {
    let t = req_type.to_le_bytes();
    let s = sector.to_le_bytes();
    [
        t[0], t[1], t[2], t[3], 0, 0, 0, 0, s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]
}

#[cfg(not(host_model))]
mod driver {
    use super::{
        DESC_F_NEXT, DESC_F_WRITE, F_BLK_SIZE, F_FLUSH, F_MQ, F_RING_EVENT_IDX, F_RO, F_SEG_MAX,
        F_SIZE_MAX, REQ_FLUSH, REQ_IN, REQ_OUT, RingLayout, STATUS_OK, STATUS_UNSUPP,
        encode_header, vring_need_event,
    };
    use crate::arch::x86_64::{cpu, percpu};
    use crate::drivers::pci::{self, device::PciDevice};
    use crate::drivers::virtio_pci::{Transport, read, write};
    use crate::fs::block::{
        BlockDevice, PartitionDevice, new_device_id, parse_gpt, register_device,
    };
    use crate::fs::errno::{Errno, FsResult};
    use crate::mm::VirtAddr;
    use crate::mm::dma::{DmaBuffer, DmaConstraints};
    use crate::mm::paging::translate_kernel;
    use crate::scheduler::{wait_event, wake_one};
    use crate::sync::IrqSpinMutex;
    use crate::task::{DYNAMIC_WAIT_ID_BASE, WaitQueue};
    use alloc::format;
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU8, Ordering, fence};

    const MAX_DISKS: usize = 4;
    const MAX_QUEUES_PER_DISK: usize = 8;
    const MAX_QUEUE_SIZE: u16 = 256;
    const MAX_SLOTS_PER_QUEUE: usize = 16;
    const STAGING_BYTES: usize = 64 * 1024;
    const CTRL_STRIDE: usize = 64;
    const STATUS_OFFSET: usize = 16;

    const SLOT_FREE: u8 = 0;
    const SLOT_PENDING: u8 = 1;
    const SLOT_DONE: u8 = 2;

    struct RequestSlot {
        state: AtomicU8,
        status: AtomicU8,
        wait: IrqSpinMutex<WaitQueue>,
        staging: DmaBuffer,
    }

    struct QueueState {
        queue_index: u16,
        ring_dma: DmaBuffer,
        layout: RingLayout,
        ctrl_dma: DmaBuffer,
        notify: u64,
        free_descs: Vec<u16>,
        free_slots: Vec<usize>,
        desc_to_slot: Vec<Option<usize>>,
        desc_next: Vec<Option<u16>>,
        avail_idx: u16,
        last_used_idx: u16,
        event_idx: bool,
    }

    impl QueueState {
        fn base(&self) -> u64 {
            self.ring_dma.as_ptr() as u64
        }

        fn ctrl_virt(&self, slot: usize) -> u64 {
            self.ctrl_dma.as_ptr() as u64 + (slot * CTRL_STRIDE) as u64
        }

        fn ctrl_dma_addr(&self, slot: usize) -> u64 {
            self.ctrl_dma.device_address().0 + (slot * CTRL_STRIDE) as u64
        }

        fn write_desc(&mut self, index: u16, addr: u64, len: u32, flags: u16, next: u16) {
            let off = self.layout.desc_offset + u64::from(index) * 16;
            let base = self.base();
            write(base, off, addr);
            write(base, off + 8, len);
            write(base, off + 12, flags);
            write(base, off + 14, next);
        }

        fn write_used_event(&self, idx: u16) {
            let off = self.layout.avail_offset + 4 + u64::from(self.layout.queue_size) * 2;
            write(self.base(), off, idx);
        }

        fn read_avail_event(&self) -> u16 {
            let off = self.layout.used_offset + 4 + u64::from(self.layout.queue_size) * 8;
            read::<u16>(self.base(), off)
        }

        fn submit_chain(&mut self, slot: usize, descs: &[(u64, u32, u16)]) -> Result<(), ()> {
            if self.free_descs.len() < descs.len() {
                return Err(());
            }
            let mut allocated = [0u16; 64];
            debug_assert!(descs.len() <= allocated.len());
            for slot_desc in allocated.iter_mut().take(descs.len()) {
                *slot_desc = self.free_descs.pop().unwrap();
            }
            for i in 0..descs.len() {
                let (addr, len, mut flags) = descs[i];
                let next = if i + 1 < descs.len() {
                    flags |= DESC_F_NEXT;
                    self.desc_next[allocated[i] as usize] = Some(allocated[i + 1]);
                    allocated[i + 1]
                } else {
                    self.desc_next[allocated[i] as usize] = None;
                    0
                };
                self.write_desc(allocated[i], addr, len, flags, next);
            }

            let head = allocated[0];
            self.desc_to_slot[head as usize] = Some(slot);

            let old_idx = self.avail_idx;
            let ring_slot = (old_idx & (self.layout.queue_size - 1)) as u64;
            let base = self.base();
            write(base, self.layout.avail_offset + 4 + ring_slot * 2, head);
            self.ring_dma.sync_for_device();
            let new_idx = old_idx.wrapping_add(1);
            self.avail_idx = new_idx;
            write(base, self.layout.avail_offset + 2, new_idx);
            fence(Ordering::SeqCst);

            let should_notify = if self.event_idx {
                vring_need_event(self.read_avail_event(), new_idx, old_idx)
            } else {
                read::<u16>(base, self.layout.used_offset) & 1 == 0
            };
            if should_notify {
                write(self.notify, 0, self.queue_index);
            }
            Ok(())
        }

        fn free_chain(&mut self, head: u16) {
            let mut cur = Some(head);
            while let Some(d) = cur {
                cur = self.desc_next[d as usize].take();
                self.free_descs.push(d);
            }
        }

        fn drain_used(&mut self, completed: &mut [(usize, u8); MAX_SLOTS_PER_QUEUE]) -> usize {
            self.ring_dma.sync_for_cpu();
            let base = self.base();
            let mut count = 0;
            loop {
                let used_idx = read::<u16>(base, self.layout.used_offset + 2);
                if used_idx == self.last_used_idx {
                    break;
                }
                let slot_pos = (self.last_used_idx & (self.layout.queue_size - 1)) as u64;
                let entry_off = self.layout.used_offset + 4 + slot_pos * 8;
                let head = read::<u32>(base, entry_off) as u16;
                self.last_used_idx = self.last_used_idx.wrapping_add(1);

                if usize::from(head) < self.desc_to_slot.len()
                    && let Some(slot_id) = self.desc_to_slot[head as usize].take()
                {
                    self.free_chain(head);
                    self.ctrl_dma.sync_for_cpu();
                    let status = read::<u8>(self.ctrl_virt(slot_id), STATUS_OFFSET as u64);
                    if count < completed.len() {
                        completed[count] = (slot_id, status);
                        count += 1;
                    }
                }
            }
            if self.event_idx {
                self.write_used_event(self.last_used_idx);
                fence(Ordering::SeqCst);
            }
            count
        }
    }

    struct BlkQueue {
        slots: Vec<RequestSlot>,
        slot_wait: IrqSpinMutex<WaitQueue>,
        queue: IrqSpinMutex<QueueState>,
    }

    impl BlkQueue {
        fn complete_used(&self) {
            let mut completed = [(0usize, 0u8); MAX_SLOTS_PER_QUEUE];
            let count = {
                let mut q = self.queue.lock();
                q.drain_used(&mut completed)
            };
            for &(slot_id, status) in &completed[..count] {
                let slot = &self.slots[slot_id];
                slot.status.store(status, Ordering::Release);
                slot.state.store(SLOT_DONE, Ordering::Release);
                wake_one(&slot.wait);
            }
        }

        fn acquire_slot(&self, msix_enabled: bool) -> usize {
            loop {
                if let Some(slot) = self.queue.lock().free_slots.pop() {
                    self.slots[slot]
                        .state
                        .store(SLOT_PENDING, Ordering::Release);
                    return slot;
                }
                if msix_enabled && cpu::interrupts_enabled() {
                    wait_event(&self.slot_wait, || !self.queue.lock().free_slots.is_empty());
                } else {
                    self.complete_used();
                    core::hint::spin_loop();
                }
            }
        }

        fn release_slot(&self, slot: usize) {
            self.slots[slot].state.store(SLOT_FREE, Ordering::Release);
            self.queue.lock().free_slots.push(slot);
            wake_one(&self.slot_wait);
        }

        fn wait_slot(&self, slot_id: usize, msix_enabled: bool) -> FsResult<()> {
            let slot = &self.slots[slot_id];
            if msix_enabled && cpu::interrupts_enabled() {
                wait_event(&slot.wait, || {
                    slot.state.load(Ordering::Acquire) == SLOT_DONE
                });
            } else {
                while slot.state.load(Ordering::Acquire) != SLOT_DONE {
                    self.complete_used();
                    core::hint::spin_loop();
                }
            }
            let status = slot.status.load(Ordering::Acquire);
            match status {
                STATUS_OK => Ok(()),
                STATUS_UNSUPP => Err(Errno::EOPNOTSUPP),
                _ => Err(Errno::EIO),
            }
        }

        fn execute_staged(
            &self,
            transport: Transport,
            msix_enabled: bool,
            req_type: u32,
            sector: u64,
            data_len: usize,
            write_fn: Option<&dyn Fn(&mut [u8])>,
            read_fn: Option<&dyn Fn(&[u8])>,
        ) -> FsResult<()> {
            if !transport.ready() {
                return Err(Errno::EIO);
            }
            let slot_id = self.acquire_slot(msix_enabled);
            let slot = &self.slots[slot_id];
            if let Some(fill) = write_fn {
                let staging =
                    unsafe { core::slice::from_raw_parts_mut(slot.staging.as_ptr(), data_len) };
                fill(staging);
                slot.staging.sync_for_device();
            }

            let hdr = encode_header(req_type, sector);
            loop {
                let mut q = self.queue.lock();
                let hdr_virt = q.ctrl_virt(slot_id);
                let hdr_dma = q.ctrl_dma_addr(slot_id);
                let status_dma = hdr_dma + STATUS_OFFSET as u64;
                unsafe {
                    core::ptr::copy_nonoverlapping(hdr.as_ptr(), hdr_virt as *mut u8, 16);
                    core::ptr::write_volatile((hdr_virt + STATUS_OFFSET as u64) as *mut u8, 0xff);
                }
                q.ctrl_dma.sync_for_device();

                let result = if data_len == 0 {
                    q.submit_chain(slot_id, &[(hdr_dma, 16, 0), (status_dma, 1, DESC_F_WRITE)])
                } else {
                    let data_flags = if req_type == REQ_IN { DESC_F_WRITE } else { 0 };
                    q.submit_chain(
                        slot_id,
                        &[
                            (hdr_dma, 16, 0),
                            (slot.staging.device_address().0, data_len as u32, data_flags),
                            (status_dma, 1, DESC_F_WRITE),
                        ],
                    )
                };
                drop(q);
                if result.is_ok() {
                    break;
                }
                if msix_enabled && cpu::interrupts_enabled() {
                    wait_event(&self.slot_wait, || self.queue.lock().free_descs.len() >= 3);
                } else {
                    self.complete_used();
                    core::hint::spin_loop();
                }
            }

            let outcome = self.wait_slot(slot_id, msix_enabled);
            if outcome.is_ok()
                && let Some(extract) = read_fn
            {
                slot.staging.sync_for_cpu();
                let staging =
                    unsafe { core::slice::from_raw_parts(slot.staging.as_ptr(), data_len) };
                extract(staging);
            }
            self.release_slot(slot_id);
            outcome
        }

        fn execute_zero_copy(
            &self,
            transport: Transport,
            msix_enabled: bool,
            req_type: u32,
            sector: u64,
            segments: &[(u64, u32)],
        ) -> FsResult<()> {
            if !transport.ready() {
                return Err(Errno::EIO);
            }
            let slot_id = self.acquire_slot(msix_enabled);
            let hdr = encode_header(req_type, sector);
            let data_flags = if req_type == REQ_IN { DESC_F_WRITE } else { 0 };
            let needed = segments.len() + 2;

            let mut descs = [(0u64, 0u32, 0u16); 64];
            loop {
                let mut q = self.queue.lock();
                if q.free_descs.len() >= needed {
                    let hdr_virt = q.ctrl_virt(slot_id);
                    let hdr_dma = q.ctrl_dma_addr(slot_id);
                    let status_dma = hdr_dma + STATUS_OFFSET as u64;
                    unsafe {
                        core::ptr::copy_nonoverlapping(hdr.as_ptr(), hdr_virt as *mut u8, 16);
                        core::ptr::write_volatile(
                            (hdr_virt + STATUS_OFFSET as u64) as *mut u8,
                            0xff,
                        );
                    }
                    q.ctrl_dma.sync_for_device();
                    fence(Ordering::SeqCst);

                    descs[0] = (hdr_dma, 16, 0);
                    for (i, &(phys, len)) in segments.iter().enumerate() {
                        descs[1 + i] = (phys, len, data_flags);
                    }
                    descs[1 + segments.len()] = (status_dma, 1, DESC_F_WRITE);
                    let submitted = q.submit_chain(slot_id, &descs[..needed]);
                    drop(q);
                    if submitted.is_ok() {
                        break;
                    }
                } else {
                    drop(q);
                }
                if msix_enabled && cpu::interrupts_enabled() {
                    wait_event(&self.slot_wait, || {
                        self.queue.lock().free_descs.len() >= needed
                    });
                } else {
                    self.complete_used();
                    core::hint::spin_loop();
                }
            }

            let outcome = self.wait_slot(slot_id, msix_enabled);
            fence(Ordering::SeqCst);
            self.release_slot(slot_id);
            outcome
        }
    }

    pub struct VirtioBlkDevice {
        id: u64,
        transport: Transport,
        block_size: usize,
        blocks: u64,
        read_only: bool,
        has_flush: bool,
        seg_max: usize,
        size_max: usize,
        msix_enabled: bool,
        _msix: Option<pci::Msix>,
        queues: Vec<BlkQueue>,
    }

    static DISKS: [IrqSpinMutex<Option<Arc<VirtioBlkDevice>>>; MAX_DISKS] = [
        IrqSpinMutex::new(None),
        IrqSpinMutex::new(None),
        IrqSpinMutex::new(None),
        IrqSpinMutex::new(None),
    ];

    macro_rules! disk_queue_handlers {
        ($disk:expr, $($q:expr => $name:ident),* $(,)?) => {
            $(
                fn $name(_vector: u8) {
                    handle_irq($disk, $q);
                }
            )*
        };
    }

    disk_queue_handlers!(0, 0 => irq_d0_q0, 1 => irq_d0_q1, 2 => irq_d0_q2, 3 => irq_d0_q3, 4 => irq_d0_q4, 5 => irq_d0_q5, 6 => irq_d0_q6, 7 => irq_d0_q7);
    disk_queue_handlers!(1, 0 => irq_d1_q0, 1 => irq_d1_q1, 2 => irq_d1_q2, 3 => irq_d1_q3, 4 => irq_d1_q4, 5 => irq_d1_q5, 6 => irq_d1_q6, 7 => irq_d1_q7);
    disk_queue_handlers!(2, 0 => irq_d2_q0, 1 => irq_d2_q1, 2 => irq_d2_q2, 3 => irq_d2_q3, 4 => irq_d2_q4, 5 => irq_d2_q5, 6 => irq_d2_q6, 7 => irq_d2_q7);
    disk_queue_handlers!(3, 0 => irq_d3_q0, 1 => irq_d3_q1, 2 => irq_d3_q2, 3 => irq_d3_q3, 4 => irq_d3_q4, 5 => irq_d3_q5, 6 => irq_d3_q6, 7 => irq_d3_q7);

    const IRQ_HANDLERS: [[fn(u8); MAX_QUEUES_PER_DISK]; MAX_DISKS] = [
        [
            irq_d0_q0, irq_d0_q1, irq_d0_q2, irq_d0_q3, irq_d0_q4, irq_d0_q5, irq_d0_q6, irq_d0_q7,
        ],
        [
            irq_d1_q0, irq_d1_q1, irq_d1_q2, irq_d1_q3, irq_d1_q4, irq_d1_q5, irq_d1_q6, irq_d1_q7,
        ],
        [
            irq_d2_q0, irq_d2_q1, irq_d2_q2, irq_d2_q3, irq_d2_q4, irq_d2_q5, irq_d2_q6, irq_d2_q7,
        ],
        [
            irq_d3_q0, irq_d3_q1, irq_d3_q2, irq_d3_q3, irq_d3_q4, irq_d3_q5, irq_d3_q6, irq_d3_q7,
        ],
    ];

    fn handle_irq(disk_index: usize, queue_index: usize) {
        let dev = {
            let guard = DISKS[disk_index].lock();
            match guard.as_ref() {
                Some(d) => d.clone(),
                None => return,
            }
        };
        if let Some(q) = dev.queues.get(queue_index) {
            q.complete_used();
        }
    }

    impl VirtioBlkDevice {
        fn current_queue(&self) -> &BlkQueue {
            let idx = percpu::cpu_index() % self.queues.len();
            &self.queues[idx]
        }

        fn collect_phys_segments(
            &self,
            ptrs: &[(*const u8, usize)],
            out: &mut [(u64, u32); 62],
        ) -> Option<usize> {
            let max_segs = self.seg_max.min(out.len());
            let mut count = 0usize;
            for &(ptr, mut remaining) in ptrs {
                let mut va = ptr as u64;
                while remaining > 0 {
                    let page_off = (va & 0xfff) as usize;
                    let chunk = remaining.min(4096 - page_off).min(self.size_max);
                    let phys = translate_kernel(VirtAddr(va))?.0;
                    if count > 0
                        && out[count - 1].0 + u64::from(out[count - 1].1) == phys
                        && (out[count - 1].1 as usize) + chunk <= self.size_max
                    {
                        out[count - 1].1 += chunk as u32;
                    } else {
                        if count >= max_segs {
                            return None;
                        }
                        out[count] = (phys, chunk as u32);
                        count += 1;
                    }
                    va += chunk as u64;
                    remaining -= chunk;
                }
            }
            Some(count)
        }

        fn sectors_per_block(&self) -> u64 {
            (self.block_size / 512) as u64
        }

        fn validate_range(&self, start_block: u64, total_bytes: usize) -> FsResult<u64> {
            if total_bytes == 0 || !total_bytes.is_multiple_of(self.block_size) {
                return Err(Errno::EINVAL);
            }
            let block_count = (total_bytes / self.block_size) as u64;
            let end = start_block.checked_add(block_count).ok_or(Errno::EIO)?;
            if end > self.blocks {
                return Err(Errno::EIO);
            }
            start_block
                .checked_mul(self.sectors_per_block())
                .ok_or(Errno::EIO)
        }
    }

    impl BlockDevice for VirtioBlkDevice {
        fn device_id(&self) -> u64 {
            self.id
        }

        fn block_size(&self) -> usize {
            self.block_size
        }

        fn block_count(&self) -> u64 {
            self.blocks
        }

        fn is_read_only(&self) -> bool {
            self.read_only
        }

        fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> FsResult<()> {
            let mut slices = [buf];
            self.read_blocks_vec(start_block, &mut slices)
        }

        fn write_blocks(&self, start_block: u64, buf: &[u8]) -> FsResult<()> {
            let slices = [buf];
            self.write_blocks_vec(start_block, &slices)
        }

        fn read_blocks_vec(&self, start_block: u64, bufs: &mut [&mut [u8]]) -> FsResult<()> {
            let total: usize = bufs.iter().map(|b| b.len()).sum();
            if bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
            {
                return Err(Errno::EINVAL);
            }
            let base_sector = self.validate_range(start_block, total)?;
            let queue = self.current_queue();

            if !self.transport.uses_iommu() && bufs.len() <= 62 {
                let mut ptrs = [(core::ptr::null::<u8>(), 0usize); 62];
                for (i, b) in bufs.iter().enumerate() {
                    ptrs[i] = (b.as_ptr(), b.len());
                }
                let mut segs = [(0u64, 0u32); 62];
                if let Some(seg_count) = self.collect_phys_segments(&ptrs[..bufs.len()], &mut segs)
                {
                    return queue.execute_zero_copy(
                        self.transport,
                        self.msix_enabled,
                        REQ_IN,
                        base_sector,
                        &segs[..seg_count],
                    );
                }
            }

            let mut sector = base_sector;
            let mut slice_idx = 0usize;
            let mut slice_off = 0usize;
            let max_chunk = STAGING_BYTES - (STAGING_BYTES % self.block_size);
            while slice_idx < bufs.len() {
                let mut remaining_bytes = 0usize;
                let mut ti = slice_idx;
                let mut to = slice_off;
                while ti < bufs.len() && remaining_bytes < max_chunk {
                    let avail = bufs[ti].len() - to;
                    let take = avail.min(max_chunk - remaining_bytes);
                    remaining_bytes += take;
                    to += take;
                    if to == bufs[ti].len() {
                        ti += 1;
                        to = 0;
                    }
                }
                let chunk_len = remaining_bytes - (remaining_bytes % self.block_size);
                let dst_buf = vec![0u8; chunk_len];
                queue.execute_staged(
                    self.transport,
                    self.msix_enabled,
                    REQ_IN,
                    sector,
                    chunk_len,
                    None,
                    Some(&|src| {
                        let dst_ptr = dst_buf.as_ptr() as *mut u8;
                        unsafe {
                            core::ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, chunk_len);
                        }
                    }),
                )?;
                let mut copied = 0usize;
                while copied < chunk_len {
                    let take = (bufs[slice_idx].len() - slice_off).min(chunk_len - copied);
                    bufs[slice_idx][slice_off..slice_off + take]
                        .copy_from_slice(&dst_buf[copied..copied + take]);
                    copied += take;
                    slice_off += take;
                    if slice_off == bufs[slice_idx].len() {
                        slice_idx += 1;
                        slice_off = 0;
                    }
                }
                sector += (chunk_len / 512) as u64;
            }
            Ok(())
        }

        fn write_blocks_vec(&self, start_block: u64, bufs: &[&[u8]]) -> FsResult<()> {
            if self.read_only {
                return Err(Errno::EROFS);
            }
            let total: usize = bufs.iter().map(|b| b.len()).sum();
            if bufs
                .iter()
                .any(|b| b.is_empty() || !b.len().is_multiple_of(self.block_size))
            {
                return Err(Errno::EINVAL);
            }
            let base_sector = self.validate_range(start_block, total)?;
            let queue = self.current_queue();

            if !self.transport.uses_iommu() && bufs.len() <= 62 {
                let mut ptrs = [(core::ptr::null::<u8>(), 0usize); 62];
                for (i, b) in bufs.iter().enumerate() {
                    ptrs[i] = (b.as_ptr(), b.len());
                }
                let mut segs = [(0u64, 0u32); 62];
                if let Some(seg_count) = self.collect_phys_segments(&ptrs[..bufs.len()], &mut segs)
                {
                    return queue.execute_zero_copy(
                        self.transport,
                        self.msix_enabled,
                        REQ_OUT,
                        base_sector,
                        &segs[..seg_count],
                    );
                }
            }

            let mut sector = base_sector;
            let mut slice_idx = 0usize;
            let mut slice_off = 0usize;
            let max_chunk = STAGING_BYTES - (STAGING_BYTES % self.block_size);
            while slice_idx < bufs.len() {
                let mut chunk_len = 0usize;
                let mut ti = slice_idx;
                let mut to = slice_off;
                while ti < bufs.len() && chunk_len < max_chunk {
                    let avail = bufs[ti].len() - to;
                    let take = avail.min(max_chunk - chunk_len);
                    chunk_len += take;
                    to += take;
                    if to == bufs[ti].len() {
                        ti += 1;
                        to = 0;
                    }
                }
                chunk_len -= chunk_len % self.block_size;
                let start_si = slice_idx;
                let start_so = slice_off;
                queue.execute_staged(
                    self.transport,
                    self.msix_enabled,
                    REQ_OUT,
                    sector,
                    chunk_len,
                    Some(&|dst| {
                        let mut copied = 0usize;
                        let mut si = start_si;
                        let mut so = start_so;
                        while copied < chunk_len {
                            let take = (bufs[si].len() - so).min(chunk_len - copied);
                            dst[copied..copied + take].copy_from_slice(&bufs[si][so..so + take]);
                            copied += take;
                            so += take;
                            if so == bufs[si].len() {
                                si += 1;
                                so = 0;
                            }
                        }
                    }),
                    None,
                )?;
                let mut advanced = 0usize;
                while advanced < chunk_len {
                    let take = (bufs[slice_idx].len() - slice_off).min(chunk_len - advanced);
                    advanced += take;
                    slice_off += take;
                    if slice_off == bufs[slice_idx].len() {
                        slice_idx += 1;
                        slice_off = 0;
                    }
                }
                sector += (chunk_len / 512) as u64;
            }
            Ok(())
        }

        fn flush(&self) -> FsResult<()> {
            if !self.has_flush || self.read_only {
                return Ok(());
            }
            self.current_queue().execute_staged(
                self.transport,
                self.msix_enabled,
                REQ_FLUSH,
                0,
                0,
                None,
                None,
            )
        }
    }

    pub fn matches(device: &PciDevice) -> bool {
        device.vendor == 0x1af4 && device.device_id == 0x1042
    }

    pub fn probe(device: &PciDevice) -> Result<(), &'static str> {
        let Some(disk_index) = DISKS.iter().position(|slot| slot.lock().is_none()) else {
            return Err("maximum number of VirtIO block devices reached");
        };

        let mut transport = Transport::open(device)?;
        let optional =
            F_SIZE_MAX | F_SEG_MAX | F_RO | F_BLK_SIZE | F_FLUSH | F_MQ | F_RING_EVENT_IDX;
        let accepted = match transport.negotiate_features(optional) {
            Ok(f) => f,
            Err(e) => {
                transport.mark_failed();
                return Err(e);
            }
        };

        let capacity_sectors = transport.read_config_u64(device, 0x00)?;
        let size_max = if accepted & F_SIZE_MAX != 0 {
            (transport.read_config_u32(device, 0x08)? as usize).max(4096)
        } else {
            64 * 1024
        };
        let seg_max = if accepted & F_SEG_MAX != 0 {
            (transport.read_config_u32(device, 0x0c)? as usize).clamp(1, 62)
        } else {
            1
        };
        let block_size = if accepted & F_BLK_SIZE != 0 {
            let bs = transport.read_config_u32(device, 0x14)? as usize;
            if bs >= 512 && bs.is_power_of_two() && bs <= 4096 {
                bs
            } else {
                512
            }
        } else {
            512
        };
        let device_queues = if accepted & F_MQ != 0 {
            usize::from(transport.read_config_u16(device, 0x22)?).max(1)
        } else {
            1
        };
        let online_cpus = percpu::online_count().max(1);
        let num_queues = device_queues.min(online_cpus).min(MAX_QUEUES_PER_DISK);

        let sectors_per_block = (block_size / 512) as u64;
        let blocks = capacity_sectors / sectors_per_block;
        let read_only = accepted & F_RO != 0;
        let has_flush = accepted & F_FLUSH != 0;
        let event_idx = accepted & F_RING_EVENT_IDX != 0;

        // Allocate one MSI-X vector per queue with per-CPU affinity; fall back to
        // single-queue MSI-X or polled mode if fewer vectors are available.
        let mut active_queues = num_queues;
        let mut msix_handlers: Vec<(&'static str, fn(u8), usize)> = (0..active_queues)
            .map(|q| ("virtio-blk", IRQ_HANDLERS[disk_index][q], q % online_cpus))
            .collect();
        let msix = match pci::enable_msix_with_affinity(device, &msix_handlers) {
            Ok(m) => Some(m),
            Err(_) if active_queues > 1 => {
                active_queues = 1;
                msix_handlers.truncate(1);
                pci::enable_msix_with_affinity(device, &msix_handlers).ok()
            }
            Err(_) => None,
        };
        let mut msix_enabled = msix.is_some();
        if msix_enabled {
            let _ = transport.set_msix_config_vector(0xffff);
        }

        let mut queues = Vec::with_capacity(active_queues);
        let mut slot_count_report = 0usize;
        for q_idx in 0..active_queues as u16 {
            let max_q = transport.queue_max_size(q_idx)?;
            let queue_size = max_q.min(MAX_QUEUE_SIZE);
            let queue_size = if queue_size.is_power_of_two() {
                queue_size
            } else {
                1u16 << (15 - queue_size.leading_zeros())
            };
            let layout = RingLayout::new(queue_size).ok_or("invalid VirtIO queue size")?;
            if msix_enabled && transport.set_queue_msix_vector(q_idx, q_idx).is_err() {
                msix_enabled = false;
            }
            let notify = transport.select_queue(device, q_idx, queue_size)?;
            let ring_dma = transport
                .alloc_dma(layout.total_bytes, DmaConstraints::BELOW_4G)
                .map_err(|_| "failed to allocate VirtIO block ring DMA")?;
            let slot_count = (usize::from(queue_size) / 4).clamp(1, MAX_SLOTS_PER_QUEUE);
            slot_count_report = slot_count;
            let ctrl_dma = transport
                .alloc_dma(slot_count * CTRL_STRIDE, DmaConstraints::BELOW_4G)
                .map_err(|_| "failed to allocate VirtIO block control DMA")?;

            let mut slots = Vec::with_capacity(slot_count);
            for _ in 0..slot_count {
                let staging = transport
                    .alloc_dma(STAGING_BYTES, DmaConstraints::BELOW_4G)
                    .map_err(|_| "failed to allocate VirtIO block staging DMA")?;
                slots.push(RequestSlot {
                    state: AtomicU8::new(SLOT_FREE),
                    status: AtomicU8::new(0),
                    wait: IrqSpinMutex::new(WaitQueue::new(DYNAMIC_WAIT_ID_BASE)),
                    staging,
                });
            }

            if !msix_enabled {
                write(ring_dma.as_ptr() as u64, layout.avail_offset, 1u16);
            }
            ring_dma.sync_for_device();
            let ring_phys = ring_dma.device_address().0;
            transport.enable_queue(
                ring_phys + layout.desc_offset,
                ring_phys + layout.avail_offset,
                ring_phys + layout.used_offset,
            );

            let free_descs: Vec<u16> = (0..queue_size).rev().collect();
            let free_slots: Vec<usize> = (0..slot_count).rev().collect();
            queues.push(BlkQueue {
                slots,
                slot_wait: IrqSpinMutex::new(WaitQueue::new(DYNAMIC_WAIT_ID_BASE)),
                queue: IrqSpinMutex::new(QueueState {
                    queue_index: q_idx,
                    ring_dma,
                    layout,
                    ctrl_dma,
                    notify,
                    free_descs,
                    free_slots,
                    desc_to_slot: vec![None; usize::from(queue_size)],
                    desc_next: vec![None; usize::from(queue_size)],
                    avail_idx: 0,
                    last_used_idx: 0,
                    event_idx,
                }),
            });
        }
        transport.start();

        let dev = Arc::new(VirtioBlkDevice {
            id: new_device_id(),
            transport,
            block_size,
            blocks,
            read_only,
            has_flush,
            seg_max,
            size_max,
            msix_enabled,
            _msix: msix,
            queues,
        });

        *DISKS[disk_index].lock() = Some(dev.clone());

        let name = format!("vd{}", (b'a' + disk_index as u8) as char);
        let mib = dev.capacity_bytes() / (1024 * 1024);
        crate::kinfo!(
            "virtio-blk: /dev/{} ({} MiB, {} B blocks, queues={}, qd={}, seg_max={}, msix={}, event_idx={}, iommu={}, flush={})",
            name,
            mib,
            block_size,
            dev.queues.len(),
            slot_count_report,
            seg_max,
            msix_enabled,
            event_idx,
            transport.uses_iommu(),
            has_flush
        );
        let _ = register_device(name.clone(), dev.clone());

        match parse_gpt(dev.as_ref()) {
            Ok(parts) => {
                for part in parts {
                    let pname = format!("{}{}", name, part.index);
                    if let Ok(pdev) =
                        PartitionDevice::new(dev.clone(), part.first_lba, part.block_count())
                    {
                        crate::kinfo!(
                            "virtio-blk: /dev/{} (LBA {}..={}, {} MiB)",
                            pname,
                            part.first_lba,
                            part.last_lba,
                            pdev.capacity_bytes() / (1024 * 1024)
                        );
                        let _ = register_device(pname, Arc::new(pdev));
                    }
                }
            }
            Err(err) => {
                crate::kwarn!("virtio-blk: /dev/{}: invalid GPT ({:?})", name, err);
            }
        }
        Ok(())
    }
}

#[cfg(not(host_model))]
pub use driver::{matches, probe};

#[cfg(all(test, host_model))]
mod tests {
    use super::*;

    #[test]
    fn ring_layout_alignment_and_bounds() {
        assert!(RingLayout::new(0).is_none());
        assert!(RingLayout::new(3).is_none());
        let l = RingLayout::new(256).unwrap();
        assert_eq!(l.desc_offset, 0);
        assert_eq!(l.avail_offset, 4096);
        assert!(l.used_offset >= l.avail_offset + 6 + 512);
        assert_eq!(l.used_offset % 64, 0);
        assert!(l.total_bytes >= l.used_offset as usize + 6 + 256 * 8);
    }

    #[test]
    fn event_idx_wraparound() {
        assert!(vring_need_event(0, 1, 0));
        assert!(!vring_need_event(1, 1, 0));
        assert!(vring_need_event(u16::MAX, 0, u16::MAX));
        assert!(!vring_need_event(0, 0, u16::MAX));
    }

    #[test]
    fn header_encoding_matches_virtio_spec() {
        let hdr = encode_header(REQ_OUT, 0x0102_0304_0506_0708);
        assert_eq!(&hdr[0..4], &1u32.to_le_bytes());
        assert_eq!(&hdr[4..8], &[0, 0, 0, 0]);
        assert_eq!(&hdr[8..16], &0x0102_0304_0506_0708u64.to_le_bytes());
    }
}
