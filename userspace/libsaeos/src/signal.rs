//! Signal dispositions, masks, and the return trampoline.

use crate::{Result, errno::check, raw};

pub const SIGHUP: i32 = crate::c_types::SIGHUP;
pub const SIGINT: i32 = crate::c_types::SIGINT;
pub const SIGQUIT: i32 = crate::c_types::SIGQUIT;
pub const SIGKILL: i32 = crate::c_types::SIGKILL;
pub const SIGCONT: i32 = crate::c_types::SIGCONT;
pub const SIGSTOP: i32 = crate::c_types::SIGSTOP;
pub const SIGTSTP: i32 = crate::c_types::SIGTSTP;
pub const SIGTTIN: i32 = crate::c_types::SIGTTIN;
pub const SIGTTOU: i32 = crate::c_types::SIGTTOU;
pub const SIGWINCH: i32 = crate::c_types::SIGWINCH;
const SA_RESTORER: u64 = 0x0400_0000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct SignalSet(u64);

impl SignalSet {
    pub const EMPTY: Self = Self(0);

    pub const fn with(self, signal: i32) -> Self {
        assert!(signal >= 1 && signal <= 64);
        Self(self.0 | (1 << (signal - 1)))
    }

    pub const fn contains(self, signal: i32) -> bool {
        assert!(signal >= 1 && signal <= 64);
        self.0 & (1 << (signal - 1)) != 0
    }
}

#[derive(Clone, Copy)]
pub enum Disposition {
    Default,
    Ignore,
    Handler(extern "C" fn(i32)),
}

#[derive(Clone, Copy)]
pub enum MaskHow {
    Block = 0,
    Unblock = 1,
    Set = 2,
}

core::arch::global_asm!(
    ".pushsection .text.saeos_sigreturn",
    ".global saeos_sigreturn",
    ".hidden saeos_sigreturn",
    "saeos_sigreturn:",
    "mov eax, {syscall}",
    "syscall",
    "ud2",
    ".popsection",
    syscall = const raw::nr::RT_SIGRETURN,
);

unsafe extern "C" {
    pub(crate) fn saeos_sigreturn();
}

/// Install a one-argument handler, or select the default or ignored disposition.
/// The handler can interrupt any user code and must only use signal-safe operations.
pub fn set_action(signal: i32, disposition: Disposition, mask: SignalSet) -> Result<()> {
    let words = match disposition {
        Disposition::Default => [0, 0, 0, 0],
        Disposition::Ignore => [1, 0, 0, 0],
        Disposition::Handler(handler) => [
            handler as *const () as u64,
            SA_RESTORER,
            saeos_sigreturn as *const () as u64,
            mask.0,
        ],
    };
    check(unsafe {
        raw::syscall6(
            raw::nr::RT_SIGACTION,
            [signal as u64, words.as_ptr() as u64, 0, 8, 0, 0],
        )
    })
    .map(|_| ())
}

/// Change the mask and return its previous value. `None` only queries it.
pub fn mask(how: MaskHow, new: Option<SignalSet>) -> Result<SignalSet> {
    let mut previous = SignalSet::EMPTY;
    let pointer = new
        .as_ref()
        .map_or(0, |mask| mask as *const SignalSet as u64);
    check(unsafe {
        raw::syscall6(
            raw::nr::RT_SIGPROCMASK,
            [
                how as u64,
                pointer,
                &mut previous as *mut SignalSet as u64,
                8,
                0,
                0,
            ],
        )
    })?;
    Ok(previous)
}
