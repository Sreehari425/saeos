//! Anonymous bounded byte streams. The final open description closes an end.

use super::credentials::Permissions;
use super::file::{OpenFile, OpenFlags};
use super::inode::{Inode, InodeKind, Stat};
#[cfg(host_model)]
use super::lock::Mutex;
use super::readiness::*;
use super::{Errno, FsResult};
#[cfg(not(host_model))]
use crate::sync::IrqSpinMutex as Mutex;
use alloc::{collections::VecDeque, sync::Arc};
use core::{
    any::Any,
    ops::ControlFlow,
    sync::atomic::{AtomicU64, Ordering},
};

const CAPACITY: usize = 16 * 1024;
const ATOMIC_WRITE: usize = 4096;
static NEXT_INODE: AtomicU64 = AtomicU64::new(1);

struct State {
    bytes: VecDeque<u8>,
    reader: bool,
    writer: bool,
}

struct End {
    state: Arc<Mutex<State>>,
    read: bool,
    ino: u64,
    permissions: Permissions,
}

pub(crate) fn open(flags: OpenFlags, permissions: Permissions) -> FsResult<[Arc<OpenFile>; 2]> {
    let mut bytes = VecDeque::new();
    bytes
        .try_reserve_exact(CAPACITY)
        .map_err(|_| Errno::ENOMEM)?;
    let state = Arc::new(Mutex::new(State {
        bytes,
        reader: true,
        writer: true,
    }));
    let ino = NEXT_INODE.fetch_add(1, Ordering::Relaxed);
    Ok([true, false].map(|read| {
        let end = Arc::new(End {
            state: state.clone(),
            read,
            ino,
            permissions,
        });
        OpenFile::new(
            end,
            flags
                | if read {
                    OpenFlags::READ
                } else {
                    OpenFlags::WRITE
                },
        )
    }))
}

fn wake() {
    #[cfg(not(host_model))]
    crate::scheduler::wake_io();
}

fn wait(
    nonblocking: bool,
    mut transfer: impl FnMut() -> Option<FsResult<usize>>,
) -> FsResult<usize> {
    let check = || {
        if let Some(result) = transfer() {
            ControlFlow::Break(result)
        } else if nonblocking {
            ControlFlow::Break(Err(Errno::EAGAIN))
        } else {
            #[cfg(not(host_model))]
            if crate::scheduler::signal_pending() {
                return ControlFlow::Break(Err(Errno::EINTR));
            }
            ControlFlow::Continue(None::<u64>)
        }
    };
    #[cfg(not(host_model))]
    let result = crate::scheduler::wait_io(check);
    #[cfg(host_model)]
    let result = match {
        let mut check = check;
        check()
    } {
        ControlFlow::Break(result) => result,
        ControlFlow::Continue(_) => Err(Errno::EAGAIN),
    };
    if matches!(result, Ok(count) if count != 0) {
        wake();
    }
    result
}

impl Inode for End {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: 0,
            kind: InodeKind::Pipe,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: self.permissions,
        }
    }

    fn is_stream(&self) -> bool {
        true
    }
    fn seekable(&self) -> bool {
        false
    }
    fn supports_nonblocking(&self) -> bool {
        true
    }

    fn read_stream(&self, output: &mut [u8], nonblocking: bool) -> FsResult<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        wait(nonblocking, || {
            let mut state = self.state.lock();
            let count = output.len().min(state.bytes.len());
            if count == 0 && state.writer {
                return None;
            }
            let (head, tail) = state.bytes.as_mut_slices();
            let from_head = count.min(head.len());
            let (head, tail) = (&mut head[..from_head], &mut tail[..count - from_head]);
            output[..from_head].copy_from_slice(head);
            output[from_head..count].copy_from_slice(tail);
            crate::random::wipe(head);
            crate::random::wipe(tail);
            state.bytes.drain(..count);
            Some(Ok(count))
        })
    }

    fn write_stream(&self, input: &[u8], nonblocking: bool) -> FsResult<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        wait(nonblocking, || {
            let mut state = self.state.lock();
            if !state.reader {
                return Some(Err(Errno::EPIPE));
            }
            let count = input.len().min(CAPACITY - state.bytes.len());
            if count == 0 || (input.len() <= ATOMIC_WRITE && count < input.len()) {
                return None;
            }
            state.bytes.extend(&input[..count]);
            Some(Ok(count))
        })
    }

    fn poll_events(&self) -> i16 {
        let state = self.state.lock();
        if self.read {
            (if state.bytes.is_empty() { 0 } else { POLLIN })
                | (if state.writer { 0 } else { POLLHUP })
        } else if !state.reader {
            POLLERR
        } else if state.bytes.len() < CAPACITY {
            POLLOUT
        } else {
            0
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for End {
    fn drop(&mut self) {
        {
            let mut state = self.state.lock();
            if self.read {
                state.reader = false;
                let (head, tail) = state.bytes.as_mut_slices();
                crate::random::wipe(head);
                crate::random::wipe(tail);
                state.bytes.clear();
            } else {
                state.writer = false;
            }
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_pipe_retains_data_until_final_writer_closes() {
        let [r, w] = open(OpenFlags::NONBLOCK, Permissions::root(0o600)).unwrap();
        let duplicate = w.clone();
        assert_eq!(r.inode.poll_events(), 0);
        assert_eq!(r.inode.read_stream(&mut [0; 8], true), Err(Errno::EAGAIN));
        assert_eq!(
            w.inode.write_stream(&[42; CAPACITY + 2], true),
            Ok(CAPACITY)
        );
        assert_eq!(w.inode.poll_events(), 0);
        assert_eq!(w.inode.write_stream(&[42], true), Err(Errno::EAGAIN));
        drop(w);
        assert_eq!(r.inode.poll_events(), POLLIN);
        drop(duplicate);
        assert_eq!(r.inode.poll_events(), POLLIN | POLLHUP);
        assert_eq!(r.inode.read_stream(&mut [0; CAPACITY], true), Ok(CAPACITY));
        assert_eq!(r.inode.read_stream(&mut [0], true), Ok(0));
    }

    #[test]
    fn closed_reader_and_atomic_small_write() {
        let [r, w] = open(OpenFlags::NONBLOCK, Permissions::root(0o600)).unwrap();
        assert_eq!(
            w.inode.write_stream(&[0; CAPACITY - 1], true),
            Ok(CAPACITY - 1)
        );
        assert_eq!(w.inode.write_stream(&[0; 2], true), Err(Errno::EAGAIN));
        assert_eq!(w.inode.write_stream(&[0; 1], true), Ok(1));
        drop(r);
        assert_eq!(w.inode.poll_events(), POLLERR);
        assert_eq!(w.inode.write_stream(&[1; 1], true), Err(Errno::EPIPE));
    }
}
