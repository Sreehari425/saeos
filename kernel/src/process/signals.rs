//! Coalesced process signals and their default or installed dispositions.

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGBUS: i32 = 7;
pub const SIGKILL: i32 = 9;
pub const SIGUSR1: i32 = 10;
pub const SIGPIPE: i32 = 13;
pub const SIGTERM: i32 = 15;
pub const SIGCHLD: i32 = 17;
pub const SIGCONT: i32 = 18;
pub const SIGSTOP: i32 = 19;
pub const SIGTSTP: i32 = 20;
pub const SIGTTIN: i32 = 21;
pub const SIGTTOU: i32 = 22;
pub const SIGWINCH: i32 = 28;
pub const SA_SIGINFO: u64 = 0x0000_0004;
pub const SA_RESTORER: u64 = 0x0400_0000;
pub const SA_RESTART: u64 = 0x1000_0000;
pub const SA_NODEFER: u64 = 0x4000_0000;
const CATCHABLE: u64 = bit(SIGHUP)
    | bit(SIGINT)
    | bit(SIGQUIT)
    | bit(SIGBUS)
    | bit(SIGUSR1)
    | bit(SIGPIPE)
    | bit(SIGTERM)
    | bit(SIGCHLD)
    | bit(SIGCONT)
    | bit(SIGTSTP)
    | bit(SIGTTIN)
    | bit(SIGTTOU)
    | bit(SIGWINCH);
const SUPPORTED: u64 = CATCHABLE | bit(SIGKILL) | bit(SIGSTOP);
const STOP_MASK: u64 = bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU);

const ALL_CATCHABLE: [i32; 13] = [
    SIGHUP, SIGINT, SIGQUIT, SIGBUS, SIGUSR1, SIGPIPE, SIGTERM, SIGCHLD, SIGCONT, SIGTSTP,
    SIGTTIN, SIGTTOU, SIGWINCH,
];

pub const fn is_stop_signal(signal: i32) -> bool {
    matches!(signal, SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

pub const fn is_supported_kill_signal(signal: i32) -> bool {
    signal >= 1 && signal <= 64 && (SUPPORTED & bit(signal) != 0)
}

pub const fn bit(signal: i32) -> u64 {
    1 << (signal - 1)
}

/// Mask out signals that POSIX forbids blocking (`SIGKILL = 9`, `SIGSTOP = 19`).
pub const fn sanitize_mask(blocked: u64) -> u64 {
    const UNBLOCKABLE: u64 = bit(9) | bit(19);
    blocked & !UNBLOCKABLE
}

pub const fn supported(signal: i32) -> bool {
    (signal >= 1 && signal <= 64) && CATCHABLE & bit(signal) != 0
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

impl SignalAction {
    pub fn ignores(self, signal: i32) -> bool {
        if matches!(signal, SIGKILL | SIGSTOP) {
            return false;
        }
        self.handler == 1 || (self.handler == 0 && matches!(signal, SIGCHLD | SIGWINCH | SIGCONT))
    }
}

#[derive(Debug, Default)]
pub struct Signals {
    actions: [SignalAction; CATCHABLE.count_ones() as usize],
    pending: u64,
    blocked: u64,
}

impl Signals {
    fn index(signal: i32) -> usize {
        debug_assert!(supported(signal));
        (CATCHABLE & (bit(signal) - 1)).count_ones() as usize
    }

    pub fn action(&self, signal: i32) -> SignalAction {
        if matches!(signal, SIGKILL | SIGSTOP) {
            return SignalAction::default();
        }
        self.actions[Self::index(signal)]
    }

    pub fn set_action(&mut self, signal: i32, action: SignalAction) {
        self.actions[Self::index(signal)] = action;
        if action.ignores(signal) {
            self.pending &= !bit(signal);
        }
    }

    pub fn blocked(&self) -> u64 {
        self.blocked
    }

    pub fn set_blocked(&mut self, blocked: u64) {
        self.blocked = sanitize_mask(blocked);
    }

    fn apply_job_control_cancellation(&mut self, signal: i32) {
        if signal == SIGCONT {
            self.pending &= !STOP_MASK;
        } else if is_stop_signal(signal) {
            self.pending &= !bit(SIGCONT);
        }
    }

    pub fn queue(&mut self, signal: i32) -> bool {
        self.apply_job_control_cancellation(signal);
        if self.action(signal).ignores(signal) {
            return false;
        }
        self.pending |= bit(signal);
        self.blocked & bit(signal) == 0
    }

    /// Queue a process-wide signal regardless of any single thread's mask,
    /// returning `true` if the signal is not ignored by the process's action.
    pub fn queue_process(&mut self, signal: i32) -> bool {
        self.apply_job_control_cancellation(signal);
        if self.action(signal).ignores(signal) {
            return false;
        }
        self.pending |= bit(signal);
        true
    }

    /// Bitmask of supported signals whose current disposition ignores them
    /// (`SIG_IGN` or `SIG_DFL` for `SIGCHLD`/`SIGWINCH`/`SIGCONT`; never `SIGKILL`/`SIGSTOP`).
    pub fn ignored_mask(&self) -> u64 {
        let mut mask = 0u64;
        for signal in ALL_CATCHABLE {
            if self.action(signal).ignores(signal) {
                mask |= bit(signal);
            }
        }
        mask
    }

    /// Next unmasked, non-ignored pending signal considering both a thread's
    /// directed `thread_pending` mask and the process's shared `pending` mask
    /// against `blocked`. `SIGKILL` always takes priority over lower signals.
    pub fn next_pending_for(&self, thread_pending: u64, blocked: u64) -> Option<i32> {
        let deliverable = (thread_pending | self.pending)
            & !sanitize_mask(blocked)
            & SUPPORTED
            & !self.ignored_mask();
        if deliverable & bit(SIGKILL) != 0 {
            return Some(SIGKILL);
        }
        (deliverable != 0).then(|| deliverable.trailing_zeros() as i32 + 1)
    }

    /// Dequeue one deliverable signal for a thread with `(thread_pending, blocked)`.
    /// Scrubs ignored bits, prioritizes `SIGKILL`, and prefers thread-directed
    /// signals over process-wide ones, returning `(signal, action, new_blocked_mask)`.
    pub fn take_pending_for(
        &mut self,
        thread_pending: &mut u64,
        blocked: u64,
    ) -> Option<(i32, SignalAction, u64)> {
        let ignored = self.ignored_mask();
        *thread_pending &= !ignored;
        self.pending &= !ignored;

        let masked = sanitize_mask(blocked);
        if (*thread_pending | self.pending) & bit(SIGKILL) != 0 {
            *thread_pending &= !bit(SIGKILL);
            self.pending &= !bit(SIGKILL);
            return Some((SIGKILL, SignalAction::default(), masked));
        }

        let thread_avail = *thread_pending & !masked & SUPPORTED;
        let signal = if thread_avail != 0 {
            let sig = thread_avail.trailing_zeros() as i32 + 1;
            *thread_pending &= !bit(sig);
            sig
        } else {
            let proc_avail = self.pending & !masked & SUPPORTED;
            if proc_avail == 0 {
                return None;
            }
            let sig = proc_avail.trailing_zeros() as i32 + 1;
            self.pending &= !bit(sig);
            sig
        };
        let action = self.action(signal);
        let new_mask = if action.handler > 1 {
            sanitize_mask(masked | action.mask | bit(signal))
        } else {
            masked
        };
        Some((signal, action, new_mask))
    }

    pub fn next_pending(&self) -> Option<i32> {
        self.next_pending_for(0, self.blocked)
    }

    /// Whether any pending signal (thread or process) matches `mask`,
    /// regardless of whether it is blocked. Used by `signalfd4`.
    pub fn pending_matching(&self, thread_pending: u64, mask: u64) -> bool {
        let masked = sanitize_mask(mask);
        ((thread_pending | self.pending) & masked & SUPPORTED & !self.ignored_mask()) != 0
    }

    /// Dequeue one pending signal matching `mask`, preferring thread-directed
    /// signals over process-wide ones. Used by `signalfd4`.
    pub fn take_matching(&mut self, thread_pending: &mut u64, mask: u64) -> Option<i32> {
        let ignored = self.ignored_mask();
        *thread_pending &= !ignored;
        self.pending &= !ignored;
        let masked = sanitize_mask(mask);
        let thread_avail = *thread_pending & masked & SUPPORTED;
        if thread_avail != 0 {
            let sig = thread_avail.trailing_zeros() as i32 + 1;
            *thread_pending &= !bit(sig);
            return Some(sig);
        }
        let proc_avail = self.pending & masked & SUPPORTED;
        if proc_avail != 0 {
            let sig = proc_avail.trailing_zeros() as i32 + 1;
            self.pending &= !bit(sig);
            return Some(sig);
        }
        None
    }

    pub fn take_pending(&mut self) -> Option<(i32, SignalAction, u64)> {
        let old_mask = self.blocked;
        let mut none = 0u64;
        let (signal, action, new_mask) = self.take_pending_for(&mut none, old_mask)?;
        self.blocked = new_mask;
        Some((signal, action, old_mask))
    }

    pub fn fork(&self) -> Self {
        Self {
            actions: self.actions,
            pending: 0,
            blocked: self.blocked,
        }
    }

    pub fn reset_for_exec(&mut self) {
        for signal in ALL_CATCHABLE {
            if self.action(signal).handler > 1 {
                self.set_action(signal, SignalAction::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_signals_coalesce_and_mask_is_restored() {
        let mut signals = Signals::default();
        assert!(!signals.queue(SIGWINCH));
        signals.set_action(
            SIGWINCH,
            SignalAction {
                handler: 100,
                mask: bit(SIGHUP),
                ..Default::default()
            },
        );
        signals.set_blocked(bit(SIGWINCH));
        assert!(!signals.queue(SIGWINCH));
        assert!(!signals.queue(SIGWINCH));
        assert_eq!(signals.next_pending(), None);
        assert_eq!(signals.fork().next_pending(), None);
        signals.set_blocked(0);
        let (signal, action, prior) = signals.take_pending().unwrap();
        assert_eq!(signal, SIGWINCH);
        assert_eq!(action.handler, 100);
        assert_eq!(prior, 0);
        assert_eq!(signals.blocked(), bit(SIGHUP) | bit(SIGWINCH));
        assert!(!signals.queue(SIGHUP));
        signals.set_blocked(prior);
        assert_eq!(signals.take_pending().map(|item| item.0), Some(SIGHUP));
        assert_eq!(signals.next_pending(), None);
        signals.reset_for_exec();
        assert_eq!(signals.action(SIGWINCH), SignalAction::default());
    }
}
