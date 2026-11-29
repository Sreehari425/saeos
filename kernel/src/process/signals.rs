//! Coalesced process signals and their default or installed dispositions.

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGWINCH: i32 = 28;
pub const SA_RESTORER: u64 = 0x0400_0000;
const SUPPORTED: u64 = bit(SIGHUP) | bit(SIGINT) | bit(SIGWINCH) | bit(SIGKILL);

const fn bit(signal: i32) -> u64 {
    1 << (signal - 1)
}

pub const fn supported(signal: i32) -> bool {
    (signal == SIGHUP) || (signal == SIGINT) || (signal == SIGWINCH)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

impl SignalAction {
    fn ignores(self, signal: i32) -> bool {
        self.handler == 1 || (self.handler == 0 && signal == SIGWINCH)
    }
}

#[derive(Debug, Default)]
pub struct Signals {
    actions: [SignalAction; 3],
    pending: u64,
    blocked: u64,
}

impl Signals {
    fn index(signal: i32) -> usize {
        match signal {
            SIGHUP => 0,
            SIGINT => 1,
            SIGWINCH => 2,
            _ => unreachable!("unsupported signal"),
        }
    }

    pub fn action(&self, signal: i32) -> SignalAction {
        if signal == SIGKILL {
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
        const UNBLOCKABLE: u64 = bit(9) | bit(19);
        self.blocked = blocked & !UNBLOCKABLE;
    }

    pub fn queue(&mut self, signal: i32) -> bool {
        if self.action(signal).ignores(signal) {
            return false;
        }
        self.pending |= bit(signal);
        self.blocked & bit(signal) == 0
    }

    pub fn next_pending(&self) -> Option<i32> {
        let pending = self.pending & !self.blocked & SUPPORTED;
        (pending != 0).then(|| pending.trailing_zeros() as i32 + 1)
    }

    pub fn take_pending(&mut self) -> Option<(i32, SignalAction, u64)> {
        let signal = self.next_pending()?;
        self.pending &= !bit(signal);
        let action = self.action(signal);
        let old_mask = self.blocked;
        if action.handler > 1 {
            self.set_blocked(old_mask | action.mask | bit(signal));
        }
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
        for signal in [SIGHUP, SIGINT, SIGWINCH] {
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
