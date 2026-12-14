//! Input and display ownership for the local virtual terminals.
use crate::fs::inode::InodeKind;
use crate::fs::physical_tty::NUM_VTS;
use crate::fs::readiness::{POLLHUP, POLLIN};
use crate::fs::{Errno, FsResult, Inode, Stat};
use crate::process::Job;
use crate::sync::IrqSpinMutex;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use core::any::Any;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const CAPACITY: usize = 128;
const NONE: u64 = 0;
static ACTIVE: AtomicU64 = AtomicU64::new(NONE);
static MANAGED: AtomicBool = AtomicBool::new(false);
static VT: AtomicUsize = AtomicUsize::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct State {
    leases: [Option<Weak<SeatFile>>; NUM_VTS],
    target: usize,
    ticket: u64,
    applied: u64,
    handoff: bool,
    modifiers: u8,
    acquiring: bool,
}

impl State {
    fn lease_changed(&mut self, vt: usize) {
        self.ticket += 1;
        self.handoff |= self.target == vt;
    }

    fn remove_lease(&mut self, vt: usize, id: u64) {
        self.leases[vt] = None;
        if ACTIVE.load(Ordering::Relaxed) == id {
            ACTIVE.store(NONE, Ordering::Release);
        }
        self.lease_changed(vt);
    }
}

static STATE: IrqSpinMutex<State> = IrqSpinMutex::new(State {
    leases: [const { None }; NUM_VTS],
    target: 0,
    ticket: 0,
    applied: 0,
    handoff: false,
    modifiers: 0,
    acquiring: false,
});

pub(crate) fn active_vt() -> usize {
    VT.load(Ordering::Acquire)
}

pub(crate) fn visible(vt: usize) -> bool {
    VT.load(Ordering::Acquire) == vt
}

pub(crate) fn is_graphics_mode(vt: usize) -> bool {
    if vt >= NUM_VTS {
        return false;
    }
    STATE.lock().leases[vt]
        .as_ref()
        .is_some_and(|lease| lease.strong_count() != 0)
}

pub(crate) fn vt_state_mask() -> u16 {
    let mut mask = 0u16;
    for i in 1..=NUM_VTS {
        mask |= 1 << i;
    }
    mask
}

pub(crate) fn activate_vt(target: usize) -> FsResult<()> {
    if target >= NUM_VTS || !crate::fs::physical_tty::local_vts() {
        return Err(Errno::EINVAL);
    }
    let mut state = STATE.lock();
    if state.target != target {
        state.target = target;
        state.ticket += 1;
        state.handoff = true;
        ACTIVE.store(NONE, Ordering::Release);
        drop(state);
        crate::scheduler::wake_io();
    }
    Ok(())
}

pub(crate) fn wait_active_vt(target: usize) -> FsResult<()> {
    if target >= NUM_VTS || !crate::fs::physical_tty::local_vts() {
        return Err(Errno::EINVAL);
    }
    crate::scheduler::wait_io(|| {
        if VT.load(Ordering::Acquire) == target {
            ControlFlow::Break(Ok(()))
        } else if crate::scheduler::signal_pending() {
            ControlFlow::Break(Err(Errno::EINTR))
        } else {
            ControlFlow::Continue(None)
        }
    })
}

pub(crate) fn permits(seat: u64) -> bool {
    if seat == NONE {
        !MANAGED.load(Ordering::Acquire)
    } else {
        ACTIVE.load(Ordering::Acquire) == seat
    }
}

pub(crate) struct SeatFile {
    pub id: u64,
    stat: Stat,
    job: Job,
    revoked: AtomicBool,
    events: IrqSpinMutex<SeatEvents>,
}

type Record = [u8; 24];

struct SeatEvents {
    transition: Option<Record>,
    input: VecDeque<Record>,
}

impl SeatEvents {
    fn new() -> Self {
        Self {
            transition: None,
            input: VecDeque::with_capacity(CAPACITY),
        }
    }

    fn push(&mut self, record: Record, transition: bool) {
        if transition {
            self.input.clear();
            self.transition = Some(record);
        } else {
            if self.input.len() == CAPACITY {
                self.input.clear();
                self.input.push_back(event_record(5, [0; 3]));
            }
            self.input.push_back(record);
        }
    }

    fn pop(&mut self) -> Option<Record> {
        self.transition.take().or_else(|| self.input.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.transition.is_none() && self.input.is_empty()
    }
}

pub(crate) fn acquire(vt: usize, job: Job, mut stat: Stat) -> FsResult<Arc<SeatFile>> {
    stat.kind = InodeKind::CharDevice;
    let file = Arc::new(SeatFile {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        stat,
        job,
        revoked: AtomicBool::new(false),
        events: IrqSpinMutex::new(SeatEvents::new()),
    });
    {
        let mut state = STATE.lock();
        if state.acquiring
            || state.leases[vt]
                .as_ref()
                .is_some_and(|lease| lease.strong_count() != 0)
        {
            return Err(Errno::EBUSY);
        }
        state.acquiring = true;
    }
    let already_managed = MANAGED.swap(true, Ordering::AcqRel);
    let busy = !already_managed && super::fb::legacy_gpu_in_use();
    let mut state = STATE.lock();
    state.acquiring = false;
    if busy {
        MANAGED.store(false, Ordering::Release);
        return Err(Errno::EBUSY);
    }
    state.leases[vt] = Some(Arc::downgrade(&file));
    state.lease_changed(vt);
    drop(state);
    crate::scheduler::wake_io();
    Ok(file)
}

pub(crate) fn foreground_changed(vt: usize, foreground: Option<Job>) {
    let mut state = STATE.lock();
    let file = state.leases[vt].as_ref().and_then(Weak::upgrade);
    let mut changed = false;
    if let Some(file) = &file
        && foreground != Some(file.job)
    {
        file.revoked.store(true, Ordering::Release);
        state.remove_lease(vt, file.id);
        changed = true;
    }
    drop(state);
    drop(file);
    if changed {
        crate::scheduler::wake_io();
    }
}

impl SeatFile {
    pub fn open_gpu(&self, index: usize) -> FsResult<Arc<dyn Inode>> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(Errno::EACCES);
        }
        super::fb::open_seat_gpu(index, self.stat, self.id)
    }

    fn event(&self, kind: u32, fields: [u32; 3], transition: bool) {
        self.events
            .lock()
            .push(event_record(kind, fields), transition);
    }
}

fn event_record(kind: u32, fields: [u32; 3]) -> [u8; 24] {
    use crate::syscall::abi::display::{set_wide, set_words};
    let mut record = [0; 24];
    set_wide(&mut record, 0, crate::time::now_ns());
    set_words(&mut record[8..], &[kind, fields[0], fields[1], fields[2]]);
    record
}

impl Inode for SeatFile {
    fn stat(&self) -> Stat {
        self.stat
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn is_stream(&self) -> bool {
        true
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }
    fn poll_events(&self) -> i16 {
        (if self.events.lock().is_empty() {
            0
        } else {
            POLLIN
        }) | if self.revoked.load(Ordering::Acquire) {
            POLLHUP
        } else {
            0
        }
    }
    fn read_stream(&self, out: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if out.len() < 24 {
            return Err(Errno::EINVAL);
        }
        crate::scheduler::wait_io(|| {
            if let Some(event) = self.events.lock().pop() {
                out[..24].copy_from_slice(&event);
                ControlFlow::Break(Ok(24))
            } else if self.revoked.load(Ordering::Acquire) {
                ControlFlow::Break(Ok(0))
            } else if nonblocking {
                ControlFlow::Break(Err(Errno::EAGAIN))
            } else if crate::scheduler::signal_pending() {
                ControlFlow::Break(Err(Errno::EINTR))
            } else {
                ControlFlow::Continue(None)
            }
        })
    }
}

impl Drop for SeatFile {
    fn drop(&mut self) {
        let mut state = STATE.lock();
        let Some(vt) = state.leases.iter().position(|lease| {
            lease
                .as_ref()
                .is_some_and(|lease| core::ptr::eq(lease.as_ptr(), self))
        }) else {
            return;
        };
        state.remove_lease(vt, self.id);
        drop(state);
        crate::scheduler::wake_io();
    }
}

fn deliver(state: &State, kind: u32, fields: [u32; 3]) -> Option<Arc<SeatFile>> {
    let file = state.leases[state.target].as_ref().and_then(Weak::upgrade);
    if let Some(file) = &file
        && ACTIVE.load(Ordering::Acquire) == file.id
        && !state.handoff
    {
        file.event(kind, fields, false);
    }
    file
}

// Set-1 scancodes, with bit 8 indicating an E0 prefix.
pub(crate) fn key(code: u16, pressed: bool) -> bool {
    let vt_key =
        (0x3b..0x3b + NUM_VTS as u16).contains(&code) && crate::fs::physical_tty::local_vts();
    let mut state = STATE.lock();
    let mask = match code {
        0x1d => 1,
        0x11d => 2,
        0x38 => 4,
        0x138 => 8,
        _ => 0,
    };
    if pressed {
        state.modifiers |= mask;
    } else {
        state.modifiers &= !mask;
    }
    let has_ctrl = state.modifiers & 3 != 0;
    let has_alt = state.modifiers & 12 != 0;
    let text_mode = state.leases[state.target]
        .as_ref()
        .is_none_or(|lease| lease.strong_count() == 0);
    if vt_key && has_alt && (has_ctrl || text_mode) {
        let target = usize::from(code - 0x3b);
        let switch = pressed && state.target != target;
        if switch {
            state.target = target;
            state.ticket += 1;
            state.handoff = true;
            ACTIVE.store(NONE, Ordering::Release);
        }
        drop(state);
        if switch {
            crate::scheduler::wake_io();
        }
        return true;
    }
    let file = deliver(&state, 3, [u32::from(code), u32::from(pressed), 0]);
    let captured = file.is_some() || state.handoff;
    drop(state);
    drop(file);
    if captured {
        crate::scheduler::wake_io();
    }
    captured
}

#[cfg(feature = "gpm")]
pub(crate) fn pointer(event: super::mouse_packet::Motion) -> bool {
    let state = STATE.lock();
    let file = deliver(
        &state,
        4,
        [
            i32::from(event.dx) as u32,
            i32::from(event.dy) as u32,
            u32::from(event.buttons),
        ],
    );
    let captured = file.is_some() || state.handoff;
    drop(state);
    drop(file);
    if captured {
        crate::scheduler::wake_io();
    }
    captured
}

#[cfg(feature = "user-test")]
fn check_event_overflow() {
    use crate::syscall::abi::display::word;
    let mut events = SeatEvents::new();
    events.push(event_record(1, [0; 3]), true);
    for _ in 0..=CAPACITY {
        events.push(event_record(3, [0x2d, 1, 0]), false);
    }
    assert_eq!(word(&events.pop().unwrap(), 2), 1);
    assert_eq!(word(&events.pop().unwrap(), 2), 5);
    assert_eq!(word(&events.pop().unwrap(), 2), 3);
    assert!(events.is_empty());
    crate::serial_println!("seat: activation survives input overflow");
}

pub(crate) fn start() {
    #[cfg(feature = "user-test")]
    if crate::cmdline::params().flag("saeos.test.seat-overflow") {
        check_event_overflow();
    }
    if crate::fs::physical_tty::local_vts() {
        crate::scheduler::spawn_kernel_task(worker, "virtual-terminal");
    }
}

fn worker() -> ! {
    let mut previous = NONE;
    loop {
        let (target, ticket, file, live) = crate::scheduler::wait_io(|| {
            let state = STATE.lock();
            if state.applied == state.ticket {
                return ControlFlow::Continue(None);
            }
            let live = state
                .leases
                .each_ref()
                .map(|lease| lease.as_ref().and_then(Weak::upgrade));
            let file = live[state.target].clone();
            ControlFlow::Break((state.target, state.ticket, file, live))
        });
        let id = file.as_ref().map_or(NONE, |file| file.id);
        let transitioned = id != ACTIVE.load(Ordering::Acquire) || !visible(target);
        let ids = live
            .each_ref()
            .map(|lease| lease.as_ref().map_or(NONE, |file| file.id));
        if id != previous || !visible(target) {
            ACTIVE.store(NONE, Ordering::Release);
            if let Some(old) = live.iter().flatten().find(|lease| lease.id == previous) {
                old.event(2, [0; 3], true);
            }
            super::fb::switch_seat(id, &ids);
            VT.store(target, Ordering::Release);
            if id == NONE {
                super::console::release_screen_keep_vt();
                crate::fs::physical_tty::redraw_vt(target);
            } else {
                super::console::take_screen();
            }
        } else {
            super::fb::prune_parked_seats(&ids);
        }
        let mut state = STATE.lock();
        state.applied = ticket;
        if state.ticket == ticket {
            state.handoff = false;
            ACTIVE.store(id, Ordering::Release);
            if let Some(file) = &file
                && transitioned
            {
                file.event(1, [0; 3], true);
            }
            if !state.acquiring && live.iter().all(Option::is_none) {
                MANAGED.store(false, Ordering::Release);
            }
        }
        drop(state);
        drop(live);
        drop(file);
        previous = id;
        crate::scheduler::wake_io();
    }
}
