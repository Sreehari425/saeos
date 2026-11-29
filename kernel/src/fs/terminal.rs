//! Terminal state shared by the physical console and pseudoterminal slaves.

use super::{Errno, FsResult};
#[cfg(not(host_model))]
use crate::drivers::tty::LineDiscipline;
use crate::process::Job;
use crate::task::ProcessId;
#[cfg(host_model)]
use crate::tty::LineDiscipline;
use alloc::{sync::Arc, vec::Vec};

#[cfg(host_model)]
pub(super) use super::lock::Mutex as TerminalLock;
#[cfg(not(host_model))]
pub(super) use crate::sync::IrqSpinMutex as TerminalLock;

pub(super) struct Sessions(TerminalLock<Vec<ProcessId>>);

impl Sessions {
    pub(super) fn new() -> Self {
        Self(TerminalLock::new(Vec::new()))
    }

    #[cfg(not(host_model))]
    pub(super) fn contains(&self, session: ProcessId) -> bool {
        self.0.lock().contains(&session)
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

    pub(crate) fn attach(&mut self, pid: ProcessId, job: Job) -> FsResult<()> {
        let mut sessions = self.sessions.0.lock();
        if job.session != pid || self.foreground.is_some() || sessions.contains(&pid) {
            return Err(Errno::EPERM);
        }
        sessions.push(pid);
        self.foreground = Some(job);
        Ok(())
    }

    pub(super) fn detach(&mut self) -> Option<Job> {
        self.interrupted_read = None;
        let job = self.foreground.take()?;
        self.sessions
            .0
            .lock()
            .retain(|session| *session != job.session);
        Some(job)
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

pub(crate) trait Terminal {
    fn with_terminal<T>(
        &self,
        operation: impl FnOnce(&mut TerminalState) -> FsResult<T>,
    ) -> FsResult<T>;

    fn echo(&self) -> FsResult<bool> {
        self.with_terminal(|state| Ok(state.echo()))
    }

    fn set_echo(&self, enabled: bool, flush: bool) -> FsResult<()>;
}
