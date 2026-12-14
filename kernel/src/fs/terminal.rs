//! Terminal state shared by physical TTYs and pseudoterminal slaves.

use super::physical_tty::PhysicalTty;
use super::pty::PtyPair;
use super::{Errno, FsResult, Inode};
#[cfg(not(host_model))]
use crate::drivers::tty::LineDiscipline;
use crate::process::Job;
use crate::task::ProcessId;
#[cfg(host_model)]
use crate::tty::LineDiscipline;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

#[cfg(host_model)]
pub(super) use super::lock::Mutex as TerminalLock;
#[cfg(not(host_model))]
pub(super) use crate::sync::IrqSpinMutex as TerminalLock;

#[derive(Clone)]
pub(super) enum ControllingTty {
    Physical(Weak<PhysicalTty>),
    Pty(Weak<PtyPair>),
}

pub(super) struct Sessions(TerminalLock<Vec<(ProcessId, ControllingTty)>>);

impl Sessions {
    pub(super) fn new() -> Self {
        Self(TerminalLock::new(Vec::new()))
    }

    #[cfg(not(host_model))]
    pub(super) fn contains(&self, session: ProcessId) -> bool {
        self.0.lock().iter().any(|(sid, _)| *sid == session)
    }

    #[cfg(host_model)]
    pub(super) fn open_any_controlling(&self) -> FsResult<Arc<dyn Inode>> {
        let first = self.0.lock().first().map(|(sid, _)| *sid);
        match first {
            Some(sid) => self.open_controlling(sid),
            None => Err(Errno::ENXIO),
        }
    }

    pub(super) fn lookup(&self, session: ProcessId) -> Option<ControllingTty> {
        self.0
            .lock()
            .iter()
            .find(|(sid, _)| *sid == session)
            .map(|(_, tty)| tty.clone())
    }

    pub(super) fn open_controlling(&self, session: ProcessId) -> FsResult<Arc<dyn Inode>> {
        match self.lookup(session) {
            Some(ControllingTty::Physical(weak)) => {
                let tty = weak.upgrade().ok_or(Errno::ENXIO)?;
                Ok(tty.open_controlling())
            }
            Some(ControllingTty::Pty(weak)) => {
                let pair = weak.upgrade().ok_or(Errno::ENXIO)?;
                pair.open_controlling()
            }
            None => Err(Errno::ENXIO),
        }
    }
}

pub(crate) struct TerminalState {
    pub(super) discipline: LineDiscipline,
    pub(super) foreground: Option<Job>,
    pub(super) interrupted_read: Option<Job>,
    sessions: Arc<Sessions>,
}

impl TerminalState {
    pub(super) fn new(sessions: Arc<Sessions>) -> Self {
        Self {
            discipline: LineDiscipline::new(),
            foreground: None,
            interrupted_read: None,
            sessions,
        }
    }

    pub(super) fn attach_with(
        &mut self,
        pid: ProcessId,
        job: Job,
        tty: ControllingTty,
    ) -> FsResult<()> {
        let mut sessions = self.sessions.0.lock();
        if job.session != pid
            || self.foreground.is_some()
            || sessions.iter().any(|(sid, _)| *sid == pid)
        {
            return Err(Errno::EPERM);
        }
        sessions.push((pid, tty));
        self.foreground = Some(job);
        Ok(())
    }

    pub(super) fn detach(&mut self) -> Option<Job> {
        self.interrupted_read = None;
        let job = self.foreground.take()?;
        self.sessions
            .0
            .lock()
            .retain(|(session, _)| *session != job.session);
        Some(job)
    }

    /// `TIOCNOTTY`: detach controlling terminal. If the caller is the session
    /// leader, detaches the whole session and returns the foreground job so the
    /// caller can deliver `SIGHUP` + `SIGCONT`.
    pub(crate) fn detach_controlling(
        &mut self,
        pid: ProcessId,
        caller: Job,
    ) -> FsResult<Option<Job>> {
        let fg = self
            .foreground
            .filter(|job| job.session == caller.session)
            .ok_or(Errno::ENOTTY)?;
        if pid == caller.session {
            self.detach();
            Ok(Some(fg))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn session_id(&self, caller: Job) -> FsResult<ProcessId> {
        self.foreground
            .filter(|job| job.session == caller.session)
            .map(|job| job.session)
            .ok_or(Errno::ENOTTY)
    }

    pub(crate) fn foreground(&self, caller: Job) -> FsResult<ProcessId> {
        self.foreground
            .filter(|job| job.session == caller.session)
            .map(|job| job.group)
            .ok_or(Errno::ENOTTY)
    }

    pub(crate) fn set_foreground(
        &mut self,
        caller: Job,
        group: ProcessId,
        group_exists: impl FnOnce(Job) -> bool,
    ) -> FsResult<()> {
        self.foreground(caller)?;
        let job = Job {
            session: caller.session,
            group,
        };
        if !group_exists(job) {
            return Err(Errno::EPERM);
        }
        if self.foreground != Some(job) {
            self.interrupted_read = None;
            self.foreground = Some(job);
        }
        Ok(())
    }

    pub(super) fn permits_read(&self, job: Option<Job>) -> bool {
        self.foreground.is_none() || self.foreground == job
    }

    pub(super) fn is_background_same_session(&self, job: Option<Job>) -> bool {
        match (self.foreground, job) {
            (Some(fg), Some(caller)) => fg.session == caller.session && fg.group != caller.group,
            _ => false,
        }
    }

    pub(super) fn take_interrupted_read(&mut self, job: Option<Job>) -> bool {
        if job.is_some() && self.interrupted_read == job {
            self.interrupted_read = None;
            return true;
        }
        false
    }

    pub(super) fn interrupt(&mut self, job: Job) {
        self.discipline.flush_input();
        if self.foreground == Some(job) {
            self.interrupted_read = Some(job);
        }
    }

    pub(crate) fn echo(&self) -> bool {
        self.discipline.echo()
    }
}

/// POSIX job-control check for background read (`SIGTTIN`) or write (`SIGTTOU`).
/// Call outside any terminal lock.
#[cfg(not(host_model))]
pub(super) fn background_job_control(job: Job, signal: i32) -> Errno {
    if crate::scheduler::signal_ignored_or_blocked(signal)
        || crate::scheduler::is_orphaned_group(job)
    {
        return Errno::EIO;
    }
    crate::scheduler::signal_group(job, signal);
    Errno::EINTR
}

pub(crate) trait Terminal {
    fn with_terminal<T>(
        &self,
        operation: impl FnOnce(&mut TerminalState) -> FsResult<T>,
    ) -> FsResult<T>;

    fn attach_controlling(&self, pid: ProcessId, job: Job) -> FsResult<()>;

    fn echo(&self) -> FsResult<bool> {
        self.with_terminal(|state| Ok(state.echo()))
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()>;
}
