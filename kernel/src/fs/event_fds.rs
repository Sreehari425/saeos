//! Linux-compatible event descriptors (`epoll`, `timerfd`, `eventfd`, `signalfd`)
//! and per-open-file advisory `flock`.

use super::credentials::Permissions;
use super::errno::{Errno, FsResult};
use super::file::{Fd, OpenFile};
use super::inode::{Inode, InodeKind, Stat};
#[cfg(host_model)]
use super::lock::Mutex as EventLock;
use super::readiness::*;
#[cfg(not(host_model))]
use crate::sync::IrqSpinMutex as EventLock;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
#[cfg(not(host_model))]
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicU64, Ordering};

// --- Epoll constants (Linux x86-64) ---
pub const EPOLL_CTL_ADD: u32 = 1;
pub const EPOLL_CTL_DEL: u32 = 2;
pub const EPOLL_CTL_MOD: u32 = 3;

pub const EPOLLIN: u32 = 0x001;
pub const EPOLLPRI: u32 = 0x002;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDHUP: u32 = 0x2000;
pub const EPOLLONESHOT: u32 = 1 << 30;
pub const EPOLLET: u32 = 1 << 31;

// --- Timerfd constants ---
pub const TFD_TIMER_ABSTIME: u64 = 1;

// --- Eventfd constants ---
pub const EFD_SEMAPHORE: u64 = 1;

// --- Flock constants ---
pub const LOCK_SH: u32 = 1;
pub const LOCK_EX: u32 = 2;
pub const LOCK_NB: u32 = 4;
pub const LOCK_UN: u32 = 8;

#[cfg(host_model)]
static HOST_NOW_NS: AtomicU64 = AtomicU64::new(0);

#[cfg(host_model)]
pub fn set_host_now_ns(ns: u64) {
    HOST_NOW_NS.store(ns, Ordering::Relaxed);
}

fn current_monotonic_ns() -> u64 {
    #[cfg(not(host_model))]
    {
        crate::time::now_ns()
    }
    #[cfg(host_model)]
    {
        HOST_NOW_NS.load(Ordering::Relaxed)
    }
}

fn wake_io() {
    #[cfg(not(host_model))]
    crate::scheduler::wake_io();
}

fn anon_stat() -> Stat {
    Stat {
        ino: 0,
        fs_id: 0,
        kind: InodeKind::CharDevice,
        size: 0,
        nlink: 0,
        mtime_ns: 0,
        permissions: Permissions::root(0o600),
    }
}

// ============================================================================
// Epoll
// ============================================================================

struct EpollEntry {
    fd: Fd,
    file: Weak<OpenFile>,
    file_ptr: usize,
    events: u32,
    data: u64,
    armed: bool,
    last_ready: u32,
}

pub struct EpollInode {
    entries: EventLock<Vec<EpollEntry>>,
}

impl EpollInode {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: EventLock::new(Vec::new()),
        })
    }

    pub fn ctl(
        &self,
        op: u32,
        fd: Fd,
        file: &Arc<OpenFile>,
        events: u32,
        data: u64,
    ) -> FsResult<()> {
        let file_ptr = Arc::as_ptr(file) as usize;
        if core::ptr::eq(file.inode.as_ref() as *const dyn Inode as *const (), self as *const Self as *const ()) {
            return Err(Errno::EINVAL);
        }
        let mut entries = self.entries.lock();
        // Prune closed open-file descriptions before lookup.
        entries.retain(|e| e.file.strong_count() > 0);
        let pos = entries
            .iter()
            .position(|e| e.fd == fd && e.file_ptr == file_ptr);
        match op {
            EPOLL_CTL_ADD => {
                if pos.is_some() {
                    return Err(Errno::EEXIST);
                }
                entries.push(EpollEntry {
                    fd,
                    file: Arc::downgrade(file),
                    file_ptr,
                    events,
                    data,
                    armed: true,
                    last_ready: 0,
                });
                Ok(())
            }
            EPOLL_CTL_MOD => {
                let Some(index) = pos else {
                    return Err(Errno::ENOENT);
                };
                entries[index].events = events;
                entries[index].data = data;
                entries[index].armed = true;
                entries[index].last_ready = 0;
                Ok(())
            }
            EPOLL_CTL_DEL => {
                let Some(index) = pos else {
                    return Err(Errno::ENOENT);
                };
                entries.swap_remove(index);
                Ok(())
            }
            _ => Err(Errno::EINVAL),
        }
    }

    /// Scan watched descriptors, filling `out` with `(revents, data)` up to `max_events`.
    /// Also returns the earliest monotonic deadline among watched descriptors (e.g. `timerfd`).
    pub fn scan(&self, out: &mut Vec<(u32, u64)>, max_events: usize) -> Option<u64> {
        let mut entries = self.entries.lock();
        entries.retain(|e| e.file.strong_count() > 0);
        let mut earliest: Option<u64> = None;
        for entry in entries.iter_mut() {
            if out.len() >= max_events {
                break;
            }
            if !entry.armed {
                continue;
            }
            let Some(file) = entry.file.upgrade() else {
                continue;
            };
            if let Some(deadline) = file.inode.next_deadline_ns() {
                earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
            }
            let raw = file.inode.poll_events() as u16 as u32;
            let mask = (entry.events & !(EPOLLET | EPOLLONESHOT)) | EPOLLERR | EPOLLHUP;
            let ready = raw & mask;
            if entry.events & EPOLLET != 0 {
                let newly_ready = ready & !entry.last_ready;
                entry.last_ready = ready;
                if newly_ready == 0 {
                    continue;
                }
                out.push((newly_ready, entry.data));
            } else {
                entry.last_ready = ready;
                if ready == 0 {
                    continue;
                }
                out.push((ready, entry.data));
            }
            if entry.events & EPOLLONESHOT != 0 {
                entry.armed = false;
            }
        }
        earliest
    }
}

impl Inode for EpollInode {
    fn stat(&self) -> Stat {
        anon_stat()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn seekable(&self) -> bool {
        false
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        let entries = self.entries.lock();
        for entry in entries.iter() {
            if !entry.armed {
                continue;
            }
            let Some(file) = entry.file.upgrade() else {
                continue;
            };
            let raw = file.inode.poll_events() as u16 as u32;
            let mask = (entry.events & !(EPOLLET | EPOLLONESHOT)) | EPOLLERR | EPOLLHUP;
            if raw & mask != 0 {
                return POLLIN;
            }
        }
        0
    }
    fn next_deadline_ns(&self) -> Option<u64> {
        let entries = self.entries.lock();
        let mut earliest: Option<u64> = None;
        for entry in entries.iter() {
            if !entry.armed {
                continue;
            }
            if let Some(file) = entry.file.upgrade()
                && let Some(deadline) = file.inode.next_deadline_ns()
            {
                earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
            }
        }
        earliest
    }
}

// ============================================================================
// Timerfd
// ============================================================================

struct TimerState {
    expiry_ns: Option<u64>,
    interval_ns: u64,
}

pub struct TimerFdInode {
    clock_id: u64,
    state: EventLock<TimerState>,
}

impl TimerFdInode {
    pub fn new(clock_id: u64) -> Arc<Self> {
        Arc::new(Self {
            clock_id,
            state: EventLock::new(TimerState {
                expiry_ns: None,
                interval_ns: 0,
            }),
        })
    }

    pub fn clock_id(&self) -> u64 {
        self.clock_id
    }

    /// Returns `(old_interval_ns, old_remaining_ns)`.
    pub fn settime(
        &self,
        now_ns: u64,
        abstime: bool,
        value_ns: u64,
        interval_ns: u64,
    ) -> (u64, u64) {
        let mut state = self.state.lock();
        let old_interval = state.interval_ns;
        let old_remaining = state
            .expiry_ns
            .map_or(0, |exp| exp.saturating_sub(now_ns));
        if value_ns == 0 {
            state.expiry_ns = None;
            state.interval_ns = 0;
        } else {
            let expiry = if abstime {
                value_ns
            } else {
                now_ns.saturating_add(value_ns)
            };
            state.expiry_ns = Some(expiry);
            state.interval_ns = interval_ns;
        }
        drop(state);
        wake_io();
        (old_interval, old_remaining)
    }

    /// Returns `(interval_ns, remaining_ns)`.
    pub fn gettime(&self, now_ns: u64) -> (u64, u64) {
        let state = self.state.lock();
        let remaining = state
            .expiry_ns
            .map_or(0, |exp| exp.saturating_sub(now_ns));
        (state.interval_ns, remaining)
    }

    fn take_expirations(&self, now_ns: u64) -> Option<u64> {
        let mut state = self.state.lock();
        let expiry = state.expiry_ns?;
        if now_ns < expiry {
            return None;
        }
        if state.interval_ns == 0 {
            state.expiry_ns = None;
            Some(1)
        } else {
            let elapsed = now_ns - expiry;
            let ticks = elapsed / state.interval_ns + 1;
            state.expiry_ns = Some(expiry.saturating_add(ticks.saturating_mul(state.interval_ns)));
            Some(ticks)
        }
    }
}

impl Inode for TimerFdInode {
    fn stat(&self) -> Stat {
        anon_stat()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn seekable(&self) -> bool {
        false
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        let state = self.state.lock();
        if state
            .expiry_ns
            .is_some_and(|exp| current_monotonic_ns() >= exp)
        {
            POLLIN
        } else {
            0
        }
    }
    fn next_deadline_ns(&self) -> Option<u64> {
        let state = self.state.lock();
        let expiry = state.expiry_ns?;
        if current_monotonic_ns() >= expiry {
            None
        } else {
            Some(expiry)
        }
    }
    fn read_stream(&self, out: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if out.len() < 8 {
            return Err(Errno::EINVAL);
        }
        #[cfg(not(host_model))]
        let count = crate::scheduler::wait_io(|| {
            let now = current_monotonic_ns();
            if let Some(ticks) = self.take_expirations(now) {
                ControlFlow::Break(Ok(ticks))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                let deadline = self.state.lock().expiry_ns;
                ControlFlow::Continue(deadline)
            }
        })?;
        #[cfg(host_model)]
        let count = {
            let _ = nonblocking;
            self.take_expirations(current_monotonic_ns())
                .ok_or(Errno::EAGAIN)?
        };
        out[..8].copy_from_slice(&count.to_le_bytes());
        Ok(8)
    }
}

// ============================================================================
// Eventfd
// ============================================================================

pub struct EventFdInode {
    counter: EventLock<u64>,
    semaphore: bool,
}

impl EventFdInode {
    pub fn new(initial: u64, semaphore: bool) -> Arc<Self> {
        Arc::new(Self {
            counter: EventLock::new(initial),
            semaphore,
        })
    }
}

impl Inode for EventFdInode {
    fn stat(&self) -> Stat {
        anon_stat()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn seekable(&self) -> bool {
        false
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        let val = *self.counter.lock();
        let mut ev = 0;
        if val > 0 {
            ev |= POLLIN;
        }
        if val < u64::MAX - 1 {
            ev |= POLLOUT;
        }
        ev
    }
    fn read_stream(&self, out: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if out.len() < 8 {
            return Err(Errno::EINVAL);
        }
        let take = || {
            let mut val = self.counter.lock();
            if *val == 0 {
                return None;
            }
            if self.semaphore {
                *val -= 1;
                Some(1u64)
            } else {
                Some(core::mem::replace(&mut *val, 0))
            }
        };
        #[cfg(not(host_model))]
        let value = crate::scheduler::wait_io(|| {
            if let Some(v) = take() {
                ControlFlow::Break(Ok(v))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                ControlFlow::Continue(None)
            }
        })?;
        #[cfg(host_model)]
        let value = {
            let _ = nonblocking;
            take().ok_or(Errno::EAGAIN)?
        };
        out[..8].copy_from_slice(&value.to_le_bytes());
        wake_io();
        Ok(8)
    }
    fn write_stream(&self, bytes: &[u8], nonblocking: bool) -> FsResult<usize> {
        if bytes.len() < 8 {
            return Err(Errno::EINVAL);
        }
        let add = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        if add == u64::MAX {
            return Err(Errno::EINVAL);
        }
        let put = || {
            let mut val = self.counter.lock();
            if u64::MAX - 1 - *val < add {
                return false;
            }
            *val += add;
            true
        };
        #[cfg(not(host_model))]
        crate::scheduler::wait_io(|| {
            if put() {
                ControlFlow::Break(Ok(()))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                ControlFlow::Continue(None)
            }
        })?;
        #[cfg(host_model)]
        {
            let _ = nonblocking;
            if !put() {
                return Err(Errno::EAGAIN);
            }
        }
        wake_io();
        Ok(8)
    }
}

// ============================================================================
// Signalfd
// ============================================================================

pub struct SignalFdInode {
    mask: AtomicU64,
}

impl SignalFdInode {
    pub fn new(mask: u64) -> Arc<Self> {
        Arc::new(Self {
            mask: AtomicU64::new(mask),
        })
    }

    pub fn set_mask(&self, mask: u64) {
        self.mask.store(mask, Ordering::Release);
        wake_io();
    }

    fn has_pending(&self) -> bool {
        let mask = self.mask.load(Ordering::Acquire);
        #[cfg(not(host_model))]
        {
            crate::scheduler::has_pending_signal_matching(mask)
        }
        #[cfg(host_model)]
        {
            let _ = mask;
            false
        }
    }

    fn take_signal(&self) -> Option<i32> {
        let mask = self.mask.load(Ordering::Acquire);
        #[cfg(not(host_model))]
        {
            crate::scheduler::take_pending_signal_matching(mask)
        }
        #[cfg(host_model)]
        {
            let _ = mask;
            None
        }
    }
}

impl Inode for SignalFdInode {
    fn stat(&self) -> Stat {
        anon_stat()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn seekable(&self) -> bool {
        false
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        if self.has_pending() { POLLIN } else { 0 }
    }
    fn read_stream(&self, out: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        const SIGINFO_SIZE: usize = 128;
        if out.len() < SIGINFO_SIZE {
            return Err(Errno::EINVAL);
        }
        #[cfg(not(host_model))]
        let sig = crate::scheduler::wait_io(|| {
            if let Some(sig) = self.take_signal() {
                ControlFlow::Break(Ok(sig))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                ControlFlow::Continue(None)
            }
        })?;
        #[cfg(host_model)]
        let sig = {
            let _ = nonblocking;
            self.take_signal().ok_or(Errno::EAGAIN)?
        };
        let mut record = [0u8; SIGINFO_SIZE];
        record[0..4].copy_from_slice(&(sig as u32).to_le_bytes()); // ssi_signo
        out[..SIGINFO_SIZE].copy_from_slice(&record);
        Ok(SIGINFO_SIZE)
    }
}

// ============================================================================
// Advisory flock (per open file description)
// ============================================================================

struct FlockEntry {
    inode: usize,
    owner: usize,
    exclusive: bool,
}

static FLOCKS: EventLock<Vec<FlockEntry>> = EventLock::new(Vec::new());

pub fn flock_apply(inode: usize, owner: usize, operation: u32) -> FsResult<()> {
    let nonblocking = operation & LOCK_NB != 0;
    let op = operation & !LOCK_NB;
    if !matches!(op, LOCK_SH | LOCK_EX | LOCK_UN) {
        return Err(Errno::EINVAL);
    }
    if op == LOCK_UN {
        let mut table = FLOCKS.lock();
        let before = table.len();
        table.retain(|e| !(e.inode == inode && e.owner == owner));
        let changed = table.len() != before;
        drop(table);
        if changed {
            wake_io();
        }
        return Ok(());
    }
    let want_ex = op == LOCK_EX;
    let try_lock = || {
        let mut table = FLOCKS.lock();
        let conflict = table.iter().any(|e| {
            e.inode == inode && e.owner != owner && (want_ex || e.exclusive)
        });
        if conflict {
            return false;
        }
        if let Some(entry) = table
            .iter_mut()
            .find(|e| e.inode == inode && e.owner == owner)
        {
            entry.exclusive = want_ex;
        } else {
            table.push(FlockEntry {
                inode,
                owner,
                exclusive: want_ex,
            });
        }
        true
    };
    #[cfg(not(host_model))]
    crate::scheduler::wait_io(|| {
        if try_lock() {
            ControlFlow::Break(Ok(()))
        } else if nonblocking {
            ControlFlow::Break(Err(Errno::EAGAIN))
        } else if crate::scheduler::signal_pending() {
            ControlFlow::Break(Err(Errno::EINTR))
        } else {
            ControlFlow::Continue(None)
        }
    })?;
    #[cfg(host_model)]
    {
        let _ = nonblocking;
        if !try_lock() {
            return Err(Errno::EAGAIN);
        }
    }
    Ok(())
}

pub fn flock_release_owner(owner: usize) {
    let mut table = FLOCKS.lock();
    let before = table.len();
    table.retain(|e| e.owner != owner);
    let changed = table.len() != before;
    drop(table);
    if changed {
        wake_io();
    }
}
