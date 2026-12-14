//! The syscall table against the real VFS and a fake user address space.

use crate::fake_user::FakeUser;
use crate::fs::credentials::{CredentialChange, Credentials};
use crate::fs::devfs::DevFs;
use crate::fs::ramfs::RamFs;
use crate::fs::vfs::Vfs;
use crate::fs::{Errno, FileTable};
use crate::process::{INIT_PID, Job, ProcessTable};
use crate::syscall::abi::{self, STAT_SIZE};
use crate::syscall::memory::{
    ARCH_GET_FS, ARCH_SET_FS, MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, MAP_SHARED,
};
use crate::syscall::numbers::*;
use crate::syscall::{Context, Outcome, ProcessOps, dispatch};
use crate::task::{ProcessId, TaskId};
use crate::vma::{MemoryMap, Protection};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

pub(crate) const BASE: u64 = 0x40_0000;

/// A process with one child (pid 9, exit code 3), and a memory map with
/// no pages behind it: the bookkeeping the kernel applies.
pub(crate) struct FakeProcess {
    waited: RefCell<Vec<Option<u64>>>,
    map: RefCell<MemoryMap>,
    fs_base: Cell<u64>,
    cwd: RefCell<String>,
    credentials: RefCell<Credentials>,
    jobs: RefCell<ProcessTable>,
    /// Whether child 9 has exited yet (for WNOHANG).
    child_exited: Cell<bool>,
    /// What execve was asked to run.
    exec: RefCell<Option<(String, Vec<String>, Vec<String>)>>,
    /// Monotonic time; a sleep advances it to the deadline.
    pub(crate) clock: Cell<u64>,
    /// Unix time at boot, if there is a wall clock.
    pub(crate) epoch: Cell<Option<u64>>,
    /// The deadline of every sleep.
    pub(crate) sleeps: RefCell<Vec<u64>>,
}

impl ProcessOps for FakeProcess {
    fn getpid(&self) -> u64 {
        5
    }

    fn getppid(&self) -> u64 {
        1
    }

    fn job(&self, pid: i32) -> Result<Job, Errno> {
        let pid = if pid == 0 { self.getpid() } else { pid as u64 };
        self.jobs
            .borrow()
            .process(ProcessId(pid))
            .map(|process| process.job)
            .ok_or(Errno::ESRCH)
    }

    fn create_session(&self) -> Result<u64, Errno> {
        self.jobs
            .borrow_mut()
            .create_session(ProcessId(self.getpid()))
            .map(|pid| pid.0)
    }

    fn set_group(&self, pid: i32, group: i32) -> Result<(), Errno> {
        if group < 0 {
            return Err(Errno::EINVAL);
        }
        let caller = ProcessId(self.getpid());
        let pid = if pid == 0 {
            caller
        } else {
            ProcessId(pid as u64)
        };
        let group = if group == 0 {
            pid
        } else {
            ProcessId(group as u64)
        };
        self.jobs.borrow_mut().set_group(caller, pid, group)
    }

    fn has_group(&self, job: Job) -> bool {
        self.jobs.borrow().has_group(job)
    }

    fn signal_action(&self, signal: i32) -> crate::process::signals::SignalAction {
        self.jobs
            .borrow()
            .process(ProcessId(self.getpid()))
            .unwrap()
            .signals
            .action(signal)
    }

    fn set_signal_action(&self, signal: i32, action: crate::process::signals::SignalAction) {
        self.jobs
            .borrow_mut()
            .process_mut(ProcessId(self.getpid()))
            .unwrap()
            .signals
            .set_action(signal, action);
    }

    fn signal_mask(&self) -> u64 {
        self.jobs
            .borrow()
            .process(ProcessId(self.getpid()))
            .unwrap()
            .signals
            .blocked()
    }

    fn set_signal_mask(&self, mask: u64) {
        self.jobs
            .borrow_mut()
            .process_mut(ProcessId(self.getpid()))
            .unwrap()
            .signals
            .set_blocked(mask);
    }

    fn credentials(&self) -> Credentials {
        self.credentials.borrow().clone()
    }

    fn change_credentials(&self, change: CredentialChange) -> Result<(), Errno> {
        change.apply(&mut self.credentials.borrow_mut())
    }

    fn wait(&self, pid: Option<u64>, no_hang: bool) -> Result<Option<(u64, i32)>, Errno> {
        self.waited.borrow_mut().push(pid);
        match pid {
            None | Some(9) if no_hang && !self.child_exited.get() => Ok(None),
            None | Some(9) => Ok(Some((9, 3))),
            Some(_) => Err(Errno::ECHILD),
        }
    }

    fn fork(&self) -> Result<u64, Errno> {
        Ok(9)
    }

    fn execve(&self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
        if path == "/missing" {
            return Err(Errno::ENOENT);
        }
        let owned = |strings: &[&str]| strings.iter().map(|string| string.to_string()).collect();
        *self.exec.borrow_mut() = Some((path.to_string(), owned(argv), owned(envp)));
        Ok(())
    }

    fn cwd(&self) -> String {
        self.cwd.borrow().clone()
    }

    fn set_cwd(&self, path: String) {
        *self.cwd.borrow_mut() = path;
    }

    fn brk(&self, address: u64) -> u64 {
        let mut map = self.map.borrow_mut();
        if address != 0 {
            let _ = map.set_brk(address);
        }
        map.brk()
    }

    fn mmap(
        &self,
        hint: u64,
        length: u64,
        protection: Protection,
        fixed: bool,
    ) -> Result<u64, Errno> {
        self.map
            .borrow_mut()
            .mmap(hint, length, protection, fixed)
            .map(|change| change.address)
    }

    fn mmap_device(
        &self,
        hint: u64,
        length: u64,
        protection: Protection,
        mapping: crate::fs::inode::DeviceMapping,
        fixed: bool,
    ) -> Result<u64, Errno> {
        self.map
            .borrow_mut()
            .mmap_device(hint, length, protection, mapping.physical, fixed)
            .map(|change| change.address)
    }

    fn munmap(&self, start: u64, length: u64) -> Result<(), Errno> {
        self.map.borrow_mut().munmap(start, length).map(|_| ())
    }

    fn mprotect(&self, start: u64, length: u64, protection: Protection) -> Result<(), Errno> {
        self.map
            .borrow_mut()
            .mprotect(start, length, protection)
            .map(|_| ())
    }

    fn set_fs_base(&self, base: u64) {
        self.fs_base.set(base);
    }

    fn fs_base(&self) -> u64 {
        self.fs_base.get()
    }

    fn monotonic_ns(&self) -> u64 {
        self.clock.get()
    }

    fn realtime_ns(&self) -> Option<u64> {
        self.epoch.get().map(|epoch| epoch + self.clock.get())
    }

    fn sleep_until_ns(&self, deadline: u64) {
        self.sleeps.borrow_mut().push(deadline);
        self.clock.set(self.clock.get().max(deadline));
    }
}

pub(crate) struct World {
    pub(crate) vfs: Vfs,
    pub(crate) files: FileTable,
    pub(crate) memory: FakeUser,
    pub(crate) process: FakeProcess,
}

impl World {
    pub(crate) fn new() -> Self {
        Self::with_ramfs(RamFs::new())
    }

    fn with_ramfs(root: Arc<RamFs>) -> Self {
        let vfs = Vfs::new();
        vfs.mount("/", root).unwrap();
        vfs.mkdir("/dev").unwrap();
        vfs.mount("/dev", DevFs::new()).unwrap();
        let mut jobs = ProcessTable::new();
        jobs.create_init(TaskId(1)).unwrap();
        for id in 2..5 {
            jobs.create(None, TaskId(id));
        }
        jobs.create_child(INIT_PID, None, TaskId(5)).unwrap();
        Self {
            vfs,
            files: FileTable::new(),
            memory: FakeUser::new(BASE, 64 * 1024),
            process: FakeProcess {
                waited: RefCell::new(Vec::new()),
                map: RefCell::new(MemoryMap::new(&[], 0x50_0000, 0x7000_0000).unwrap()),
                fs_base: Cell::new(0),
                cwd: RefCell::new("/".to_string()),
                credentials: RefCell::new(Credentials::ROOT),
                jobs: RefCell::new(jobs),
                child_exited: Cell::new(true),
                exec: RefCell::new(None),
                clock: Cell::new(0),
                epoch: Cell::new(None),
                sleeps: RefCell::new(Vec::new()),
            },
        }
    }

    pub(crate) fn call(&self, number: u64, args: &[u64]) -> i64 {
        let mut all = [0u64; 6];
        all[..args.len()].copy_from_slice(args);
        let context = Context {
            memory: &self.memory,
            vfs: &self.vfs,
            files: &self.files,
            process: &self.process,
        };
        match dispatch(&context, number, all) {
            Outcome::Return(value) => value,
            Outcome::ExitThread(code) => panic!("unexpected exit({code})"),
            Outcome::ExitGroup(code) => panic!("unexpected exit_group({code})"),
        }
    }

    /// Put a NUL-terminated string in user memory at `offset`.
    pub(crate) fn string(&self, offset: u64, text: &str) -> u64 {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        self.memory.bytes.borrow_mut()[offset as usize..offset as usize + bytes.len()]
            .copy_from_slice(&bytes);
        BASE + offset
    }

    pub(crate) fn user(&self, offset: u64, length: usize) -> Vec<u8> {
        self.memory.bytes.borrow()[offset as usize..offset as usize + length].to_vec()
    }

    pub(crate) fn put(&self, offset: u64, data: &[u8]) -> u64 {
        self.memory.bytes.borrow_mut()[offset as usize..offset as usize + data.len()]
            .copy_from_slice(data);
        BASE + offset
    }
}

#[test]
fn only_the_controlling_session_can_set_the_console_foreground() {
    let world = World::new();
    let fd = world
        .vfs
        .open(
            &world.files,
            "/dev/console",
            crate::fs::OpenFlags::READ_WRITE,
        )
        .unwrap();
    let old_fd = world
        .vfs
        .open(
            &world.files,
            "/dev/console",
            crate::fs::OpenFlags::READ_WRITE,
        )
        .unwrap();
    let fd_arg = u64::from(fd);
    let group = world.put(700, &2i32.to_le_bytes());
    assert_eq!(
        world.call(IOCTL, &[fd_arg, abi::TIOCSCTTY, 0]),
        errno(Errno::EPERM)
    );
    assert_eq!(world.call(SETSID, &[]), 5);
    assert_eq!(world.call(GETSID, &[0]), 5);
    assert_eq!(world.call(GETPGID, &[0]), 5);
    assert_eq!(world.call(IOCTL, &[fd_arg, abi::TIOCSCTTY, 0]), 0);
    assert_eq!(
        world.call(IOCTL, &[fd_arg, abi::TIOCSPGRP, group]),
        errno(Errno::EPERM)
    );
    assert_eq!(world.call(IOCTL, &[fd_arg, abi::TIOCGPGRP, group]), 0);
    assert_eq!(world.user(700, 4), 5i32.to_le_bytes());
    let inode = world.files.get(fd).unwrap().inode.clone();
    let console = inode
        .as_any()
        .downcast_ref::<crate::fs::devfs::ConsoleFile>()
        .unwrap();
    console.renew().unwrap();
    assert_eq!(
        world.call(IOCTL, &[fd_arg, abi::TIOCGPGRP, group]),
        errno(Errno::ENOTTY)
    );
    assert_eq!(
        world.call(IOCTL, &[u64::from(old_fd), abi::TIOCSCTTY, 0]),
        errno(Errno::EIO)
    );
}

#[test]
fn sigint_disposition_uses_the_kernel_sigaction_layout() {
    let world = World::new();
    let mut ignore = [0; 32];
    ignore[0] = 1;
    let pointer = world.put(400, &ignore);
    let previous = world.put(500, &[0xaa; 32]);
    assert_eq!(world.call(RT_SIGACTION, &[2, pointer, previous, 8]), 0);
    assert_eq!(world.user(500, 32), [0; 32]);
    assert_eq!(world.call(RT_SIGACTION, &[2, 0, previous, 8]), 0);
    assert_eq!(world.user(500, 32), ignore);
    assert_eq!(
        world.call(RT_SIGACTION, &[2, pointer, 0, 16]),
        errno(Errno::EINVAL)
    );
}

pub(crate) fn errno(error: Errno) -> i64 {
    -i64::from(error.code())
}

const O_RDONLY: u64 = abi::O_RDONLY;
const O_RDWR_CREAT: u64 = abi::O_RDWR | abi::O_CREAT;

#[test]
fn files_round_trip_through_user_memory() {
    let world = World::new();
    let path = world.string(0, "/hello.txt");
    let fd = world.call(OPEN, &[path, O_RDWR_CREAT | abi::O_TRUNC, 0o644]);
    assert_eq!(fd, 0, "lowest descriptor");
    let data = world.put(1000, b"hello from a user buffer");
    assert_eq!(world.call(WRITE, &[0, data, 24]), 24);
    assert_eq!(world.call(LSEEK, &[0, 6, 0]), 6);
    assert_eq!(
        world.call(READ, &[0, BASE + 2000, 100]),
        18,
        "short read at end"
    );
    assert_eq!(world.user(2000, 18), b"from a user buffer");
    assert_eq!(world.call(READ, &[0, BASE + 2000, 100]), 0, "end of file");
    assert_eq!(world.call(LSEEK, &[0, (-4i64) as u64, 2]), 20, "SEEK_END");
    assert_eq!(
        world.call(LSEEK, &[0, 0, 3]),
        errno(Errno::EINVAL),
        "bad whence"
    );
    assert_eq!(world.call(CLOSE, &[0]), 0);
    assert_eq!(world.call(CLOSE, &[0]), errno(Errno::EBADF));
    assert_eq!(world.call(READ, &[0, BASE, 1]), errno(Errno::EBADF));
    assert_eq!(world.call(READ, &[u64::MAX, BASE, 1]), errno(Errno::EBADF));
    // Devices.
    let null = world.string(100, "/dev/null");
    let fd = world.call(OPEN, &[null, abi::O_RDWR]) as u64;
    assert_eq!(world.call(WRITE, &[fd, data, 24]), 24);
    assert_eq!(world.call(READ, &[fd, BASE + 2000, 10]), 0);
}

#[test]
fn bad_pointers_are_efault_and_consume_nothing() {
    let world = World::new();
    let path = world.string(0, "/f");
    let fd = world.call(OPEN, &[path, O_RDWR_CREAT]) as u64;
    let data = world.put(100, b"abcdef");
    assert_eq!(world.call(WRITE, &[fd, data, 6]), 6);
    world.call(LSEEK, &[fd, 0, 0]);
    let outside = BASE + 64 * 1024;
    for (number, args) in [
        (READ, vec![fd, outside, 4]),
        (READ, vec![fd, 0xffff_8000_0000_0000, 4]),
        (READ, vec![fd, BASE + 64 * 1024 - 2, 4]),
        (WRITE, vec![fd, outside, 4]),
        (WRITE, vec![fd, u64::MAX - 1, 4]),
        (OPEN, vec![outside, O_RDONLY]),
        (OPEN, vec![0, O_RDONLY]),
        (STAT, vec![path, outside]),
        (FSTAT, vec![fd, outside]),
        (MKDIR, vec![outside]),
        (GETDENTS64, vec![fd, 0xffff_8000_0000_0000, 100]),
    ] {
        assert_eq!(
            world.call(number, &args),
            errno(Errno::EFAULT),
            "{number} {args:x?}"
        );
    }
    // The failed reads did not move the offset.
    assert_eq!(world.call(READ, &[fd, BASE + 200, 6]), 6);
    assert_eq!(world.user(200, 6), b"abcdef");
}

#[test]
fn paths_flags_and_errors_follow_linux() {
    let world = World::new();
    let empty = world.string(0, "");
    assert_eq!(world.call(OPEN, &[empty, O_RDONLY]), errno(Errno::ENOENT));
    let missing = world.string(10, "/missing");
    assert_eq!(world.call(OPEN, &[missing, O_RDONLY]), errno(Errno::ENOENT));
    assert_eq!(
        world.call(OPEN, &[missing, 3]),
        errno(Errno::EINVAL),
        "O_ACCMODE 3"
    );
    // O_CLOEXEC (0o2000000) and O_LARGEFILE (0o100000) are ignored.
    let fd = world.call(OPEN, &[missing, O_RDWR_CREAT | 0o2000000 | 0o100000]);
    assert!(fd >= 0);
    let exclusive = O_RDWR_CREAT | abi::O_EXCL;
    assert_eq!(
        world.call(OPEN, &[missing, exclusive]),
        errno(Errno::EEXIST)
    );
    assert_eq!(
        world.call(OPEN, &[missing, O_RDONLY | abi::O_DIRECTORY]),
        errno(Errno::ENOTDIR)
    );
    // A path without a NUL within PATH_MAX.
    world.put(8000, &[b'a'; 5000]);
    world.put(13000, &[0]);
    assert_eq!(
        world.call(OPEN, &[BASE + 8000, O_RDONLY]),
        errno(Errno::ENAMETOOLONG)
    );
    // Directories and renames.
    let directory = world.string(200, "/d");
    assert_eq!(world.call(MKDIR, &[directory, 0o755]), 0);
    assert_eq!(world.call(MKDIR, &[directory, 0o755]), errno(Errno::EEXIST));
    let moved = world.string(300, "/d/moved");
    assert_eq!(world.call(RENAME, &[missing, moved]), 0);
    assert_eq!(world.call(RMDIR, &[directory]), errno(Errno::ENOTEMPTY));
    assert_eq!(world.call(UNLINK, &[moved]), 0);
    assert_eq!(world.call(RMDIR, &[directory]), 0);
    assert_eq!(world.call(GETPID, &[]), 5);
    assert_eq!(world.call(1000, &[]), errno(Errno::ENOSYS));
    assert_eq!(world.call(u64::MAX, &[]), errno(Errno::ENOSYS));
}

#[test]
fn stat_layout_matches_x86_64() {
    let world = World::with_ramfs(RamFs::with_limit_and_clock(1024, || Some(1_234_567_890)));
    let path = world.string(0, "/sized");
    let fd = world.call(OPEN, &[path, O_RDWR_CREAT, 0o644]) as u64;
    let data = world.put(100, &[7; 1000]);
    world.call(WRITE, &[fd, data, 1000]);
    assert_eq!(world.call(STAT, &[path, BASE + 2000]), 0);
    let stat = world.user(2000, STAT_SIZE);
    let field = |offset: usize, width: usize| {
        let mut bytes = [0u8; 8];
        bytes[..width].copy_from_slice(&stat[offset..offset + width]);
        u64::from_le_bytes(bytes)
    };
    assert_ne!(field(8, 8), 0, "st_ino");
    assert_eq!(field(16, 8), 1, "st_nlink");
    assert_eq!(field(24, 4), u64::from(abi::S_IFREG | 0o644), "st_mode");
    assert_eq!(field(48, 8), 1000, "st_size");
    assert_eq!(field(56, 8), 4096, "st_blksize");
    assert_eq!(field(64, 8), 2, "st_blocks (512-byte units)");
    assert_eq!(field(88, 8), 1, "st_mtime");
    assert_eq!(field(96, 8), 234_567_890, "st_mtime_nsec");
    assert_eq!(world.call(FSTAT, &[fd, BASE + 3000]), 0);
    assert_eq!(world.user(3000, STAT_SIZE), stat, "fstat agrees");
    let dev = world.string(400, "/dev/zero");
    assert_eq!(world.call(STAT, &[dev, BASE + 4000]), 0);
    let mode = u32::from_le_bytes(world.user(4000 + 24, 4).try_into().unwrap());
    assert_eq!(mode & 0o170000, abi::S_IFCHR);
    assert_eq!(world.user(4000 + 88, 16), [0; 16]);
}

/// Parse `linux_dirent64` records: (ino, off, type, name).
fn parse_dirents(bytes: &[u8]) -> Vec<(u64, u64, u8, String)> {
    let mut entries = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let record = &bytes[offset..];
        let ino = u64::from_le_bytes(record[0..8].try_into().unwrap());
        let off = u64::from_le_bytes(record[8..16].try_into().unwrap());
        let length = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
        assert_eq!(length % 8, 0, "records are 8-byte aligned");
        let name_end = record[19..length]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap();
        let name = String::from_utf8(record[19..19 + name_end].to_vec()).unwrap();
        entries.push((ino, off, record[18], name));
        offset += length;
    }
    entries
}

#[test]
fn getdents64_pages_through_a_directory() {
    let world = World::new();
    let names: Vec<String> = (0..40).map(|index| format!("entry-{index:02}")).collect();
    for name in &names {
        let path = world.string(0, &format!("/{name}"));
        let fd = world.call(OPEN, &[path, O_RDWR_CREAT]) as u64;
        world.call(CLOSE, &[fd]);
    }
    let root = world.string(0, "/");
    let fd = world.call(OPEN, &[root, O_RDONLY | abi::O_DIRECTORY]) as u64;
    // A buffer too small for even one record.
    assert_eq!(
        world.call(GETDENTS64, &[fd, BASE + 1000, 10]),
        errno(Errno::EINVAL)
    );
    // Read with a small buffer: several calls, every entry exactly once.
    let mut seen = Vec::new();
    loop {
        let count = world.call(GETDENTS64, &[fd, BASE + 1000, 100]);
        assert!(count >= 0);
        if count == 0 {
            break;
        }
        seen.extend(parse_dirents(&world.user(1000, count as usize)));
    }
    let mut seen_names: Vec<_> = seen.iter().map(|entry| entry.3.clone()).collect();
    assert_eq!(seen_names.len(), 41, "40 files and /dev");
    seen_names.retain(|name| name != "dev");
    assert_eq!(seen_names, names);
    assert!(seen.iter().all(|entry| entry.0 != 0));
    let dev = seen.iter().find(|entry| entry.3 == "dev").unwrap();
    assert_eq!(dev.2, 4, "DT_DIR");
    assert!(
        seen.iter()
            .filter(|entry| entry.3 != "dev")
            .all(|entry| entry.2 == 8)
    );
    // d_off resumes after the entry: seek back to the 3rd entry's offset.
    let third = seen[2].1;
    assert_eq!(world.call(LSEEK, &[fd, third, 0]), third as i64);
    let count = world.call(GETDENTS64, &[fd, BASE + 1000, 4096]);
    let rest = parse_dirents(&world.user(1000, count as usize));
    assert_eq!(rest.first().map(|entry| &entry.3), Some(&seen[3].3));
    // Not a directory.
    let file = world.string(0, "/entry-00");
    let file_fd = world.call(OPEN, &[file, O_RDONLY]) as u64;
    assert_eq!(
        world.call(GETDENTS64, &[file_fd, BASE + 1000, 4096]),
        errno(Errno::ENOTDIR)
    );
}

#[test]
fn exit_and_wait4() {
    let world = World::new();
    let context = Context {
        memory: &world.memory,
        vfs: &world.vfs,
        files: &world.files,
        process: &world.process,
    };
    assert_eq!(
        dispatch(&context, EXIT, [0x1234, 0, 0, 0, 0, 0]),
        Outcome::ExitThread(0x34)
    );
    assert_eq!(
        dispatch(&context, EXIT_GROUP, [7, 0, 0, 0, 0, 0]),
        Outcome::ExitGroup(7)
    );
    // wait4(9, &status, 0, NULL)
    assert_eq!(world.call(WAIT4, &[9, BASE + 500, 0, 0]), 9);
    assert_eq!(
        world.user(500, 4),
        (3i32 << 8).to_le_bytes(),
        "WEXITSTATUS = 3"
    );
    assert_eq!(
        world.call(WAIT4, &[u64::MAX, 0, 0, 0]),
        9,
        "pid -1: any child"
    );
    assert_eq!(world.call(WAIT4, &[4, 0, 0, 0]), errno(Errno::ECHILD));
    // WUNTRACED and WCONTINUED are accepted; unknown options return EINVAL.
    assert_eq!(world.call(WAIT4, &[9, 0, 2, 0]), 9);
    assert_eq!(
        world.call(WAIT4, &[9, 0, 0x100, 0]),
        errno(Errno::EINVAL),
        "unknown wait4 option"
    );
    assert_eq!(
        world.call(WAIT4, &[0, 0, 0, 0]),
        errno(Errno::ECHILD),
        "process group with no matching child"
    );
    // A status pointer outside the user half is refused before waiting; one
    // that is merely unmapped fails after the child is collected, as on
    // Linux (wait4 reaps, then its put_user faults).
    assert_eq!(
        world.call(WAIT4, &[9, 0xffff_8000_0000_0000, 0, 0]),
        errno(Errno::EFAULT)
    );
    assert_eq!(
        world.call(WAIT4, &[9, BASE + 64 * 1024, 0, 0]),
        errno(Errno::EFAULT)
    );
    assert_eq!(
        *world.process.waited.borrow(),
        [Some(9), None, Some(4), Some(9), Some(9)]
    );
}

const ANON: u64 = MAP_PRIVATE | MAP_ANONYMOUS;
const PROT_RW: u64 = 3;

/// Device memory, as `/dev/fb0` offers it: 16 pages at 0xfd00_0000.
struct FakeDevice;

const DEVICE_MEMORY: u64 = 0xfd00_0000;
const DEVICE_BYTES: u64 = 16 * 4096;

impl crate::fs::Inode for FakeDevice {
    fn stat(&self) -> crate::fs::Stat {
        crate::fs::Stat {
            ino: 1,
            fs_id: 99,
            kind: crate::fs::InodeKind::CharDevice,
            size: DEVICE_BYTES,
            nlink: 1,
            mtime_ns: 0,
            permissions: crate::fs::credentials::Permissions::root(0o666),
        }
    }

    fn kind(&self) -> crate::fs::InodeKind {
        crate::fs::InodeKind::CharDevice
    }

    fn mmap(
        &self,
        offset: u64,
        length: u64,
    ) -> crate::fs::FsResult<crate::fs::inode::DeviceMapping> {
        if offset
            .checked_add(length)
            .is_none_or(|end| end > DEVICE_BYTES)
        {
            return Err(Errno::EINVAL);
        }
        Ok(crate::fs::inode::DeviceMapping {
            physical: DEVICE_MEMORY + offset,
            frames: None,
            write_combining: true,
            uncacheable: false,
            dontfork: false,
            owner: None,
        })
    }

    fn ioctl_out(&self, request: u64) -> crate::fs::FsResult<Option<Vec<u8>>> {
        Ok((request == 0x4600).then(|| vec![7; 160]))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[test]
fn device_memory_maps_shared() {
    use crate::fs::file::{OpenFile, OpenFlags};
    let world = World::new();
    let inode: std::sync::Arc<dyn crate::fs::Inode> = std::sync::Arc::new(FakeDevice);
    let rw = world
        .files
        .insert(OpenFile::new(inode.clone(), OpenFlags::READ_WRITE))
        .unwrap() as u64;
    let read_only = world
        .files
        .insert(OpenFile::new(inode, OpenFlags::READ))
        .unwrap() as u64;
    let address = world.call(MMAP, &[0, 3 * 4096, 3, MAP_SHARED, rw, 4096]);
    assert!(address > 0, "{address}");
    let region = world
        .process
        .map
        .borrow()
        .region_at(address as u64)
        .copied()
        .unwrap();
    assert_eq!(
        region.device_address(address as u64 + 4096),
        Some(DEVICE_MEMORY + 2 * 4096),
        "page n of the mapping is device page offset + n"
    );
    // Private, unaligned, past the end, executable, writable through a
    // read-only descriptor.
    for (args, error) in [
        ([0, 4096, 1, MAP_PRIVATE, rw, 0], Errno::EINVAL),
        ([0, 4096, 1, MAP_SHARED, rw, 100], Errno::EINVAL),
        ([0, 4096, 1, MAP_SHARED, rw, DEVICE_BYTES], Errno::EINVAL),
        ([0, 4096, 5, MAP_SHARED, rw, 0], Errno::EINVAL),
        ([0, 4096, 3, MAP_SHARED, read_only, 0], Errno::EACCES),
    ] {
        assert_eq!(world.call(MMAP, &args), errno(error), "{args:?}");
    }
    assert!(world.call(MMAP, &[0, 4096, 1, MAP_SHARED, read_only, 0]) > 0);
    // A struct ioctl fills the argument.
    assert_eq!(world.call(IOCTL, &[rw, 0x4600, BASE + 3000]), 0);
    assert_eq!(world.user(3000, 160), vec![7; 160]);
}

#[test]
fn brk_and_mmap_decode_like_linux() {
    let world = World::new();
    // brk(0) reports the break; growing returns the new one; an impossible
    // request returns the old one (not an error).
    assert_eq!(world.call(BRK, &[0]), 0x50_0000);
    assert_eq!(world.call(BRK, &[0x50_2345]), 0x50_2345);
    assert_eq!(world.call(BRK, &[0x10]), 0x50_2345, "below the start");
    assert_eq!(world.call(BRK, &[u64::MAX]), 0x50_2345);
    // mmap(NULL, 8192, RW, PRIVATE|ANONYMOUS, -1, 0)
    let address = world.call(MMAP, &[0, 8192, PROT_RW, ANON, u64::MAX, 0]);
    assert!(address > 0 && address % 4096 == 0);
    let fixed = world.call(MMAP, &[0x2000_0000, 4096, 1, ANON | MAP_FIXED, u64::MAX, 0]);
    assert_eq!(fixed, 0x2000_0000);
    assert_eq!(
        world.call(MMAP, &[0, 4096, 7, ANON, u64::MAX, 0]),
        errno(Errno::EACCES),
        "W+X"
    );
    assert_eq!(
        world.call(MMAP, &[0, 4096, 0x10, ANON, u64::MAX, 0]),
        errno(Errno::EINVAL),
        "bad prot"
    );
    assert_eq!(
        world.call(MMAP, &[0, 4096, 1, MAP_PRIVATE, 3, 0]),
        errno(Errno::EBADF),
        "a closed descriptor"
    );
    let path = world.string(0, "/plain.txt");
    let file = world.call(OPEN, &[path, O_RDWR_CREAT, 0o644]) as u64;
    assert_eq!(
        world.call(MMAP, &[0, 4096, 3, MAP_SHARED, file, 0]),
        errno(Errno::ENODEV),
        "a writable shared mapping of a ramfs file cannot be mapped"
    );
    assert_eq!(
        world.call(MMAP, &[0, 4096, 1, MAP_SHARED | MAP_ANONYMOUS, u64::MAX, 0]),
        errno(Errno::EINVAL)
    );
    assert_eq!(
        world.call(MMAP, &[0, 4096, 1, ANON, u64::MAX, 100]),
        errno(Errno::EINVAL),
        "offset"
    );
    assert_eq!(
        world.call(MMAP, &[0, 0, 1, ANON, u64::MAX, 0]),
        errno(Errno::EINVAL),
        "length 0"
    );
    assert_eq!(
        world.call(MMAP, &[0x2000_0001, 4096, 1, ANON | MAP_FIXED, u64::MAX, 0]),
        errno(Errno::EINVAL)
    );
    // MAP_NORESERVE | MAP_STACK are ignored.
    assert!(world.call(MMAP, &[0, 4096, 3, ANON | 0x4000 | 0x2_0000, u64::MAX, 0]) > 0);
    // mprotect and munmap.
    assert_eq!(world.call(MPROTECT, &[address as u64, 8192, 1]), 0);
    assert_eq!(
        world.call(MPROTECT, &[address as u64, 8192, 7]),
        errno(Errno::EACCES)
    );
    assert_eq!(world.call(MUNMAP, &[address as u64, 8192]), 0);
    assert_eq!(
        world.call(MPROTECT, &[address as u64, 8192, 1]),
        errno(Errno::ENOMEM),
        "gone"
    );
    assert_eq!(
        world.call(MUNMAP, &[address as u64 + 1, 8192]),
        errno(Errno::EINVAL)
    );
}

#[test]
fn arch_prctl_sets_and_reads_the_fs_base() {
    let world = World::new();
    assert_eq!(world.call(ARCH_PRCTL, &[ARCH_SET_FS, 0x7000_1000]), 0);
    assert_eq!(world.process.fs_base.get(), 0x7000_1000);
    assert_eq!(world.call(ARCH_PRCTL, &[ARCH_GET_FS, BASE + 64]), 0);
    assert_eq!(world.user(64, 8), 0x7000_1000u64.to_le_bytes());
    assert_eq!(
        world.call(ARCH_PRCTL, &[ARCH_SET_FS, 0xffff_8000_0000_0000]),
        errno(Errno::EPERM)
    );
    assert_eq!(world.process.fs_base.get(), 0x7000_1000, "unchanged");
    assert_eq!(
        world.call(ARCH_PRCTL, &[ARCH_GET_FS, 0]),
        errno(Errno::EFAULT)
    );
    assert_eq!(
        world.call(ARCH_PRCTL, &[0x1001, 0]),
        errno(Errno::EINVAL),
        "ARCH_SET_GS unsupported"
    );
}

/// Lay out a NULL-terminated pointer array of strings in user memory.
fn string_array(world: &World, at: u64, strings: &[&str]) -> u64 {
    let mut cursor = at + 8 * (strings.len() as u64 + 1);
    let mut pointers = Vec::new();
    for string in strings {
        pointers.push(world.string(cursor, string));
        cursor += string.len() as u64 + 1;
    }
    pointers.push(0);
    let bytes: Vec<u8> = pointers
        .iter()
        .flat_map(|pointer| pointer.to_le_bytes())
        .collect();
    world.put(at, &bytes)
}

#[test]
fn execve_reads_argv_and_envp_from_user_memory() {
    let world = World::new();
    let path = world.string(0, "/bin/hello");
    let argv = string_array(&world, 1000, &["hello", "-x", ""]);
    let envp = string_array(&world, 3000, &["A=B", "PATH=/bin"]);
    assert_eq!(world.call(EXECVE, &[path, argv, envp]), 0);
    assert_eq!(
        *world.process.exec.borrow(),
        Some((
            "/bin/hello".to_string(),
            vec!["hello".to_string(), "-x".to_string(), String::new()],
            vec!["A=B".to_string(), "PATH=/bin".to_string()]
        ))
    );
    // NULL arrays are empty; a relative path uses the cwd.
    world.call(CHDIR, &[world.string(0, "/dev")]);
    assert_eq!(world.call(EXECVE, &[world.string(0, "null"), 0, 0]), 0);
    assert_eq!(world.process.exec.borrow().as_ref().unwrap().0, "/dev/null");
    // Errors: missing file, bad pointers in the array, too many arguments.
    assert_eq!(
        world.call(EXECVE, &[world.string(0, "/missing"), 0, 0]),
        errno(Errno::ENOENT)
    );
    let bad = world.put(5000, &[0xff; 8]);
    world.put(5008, &[0; 8]);
    assert_eq!(world.call(EXECVE, &[path, bad, 0]), errno(Errno::EFAULT));
    assert_eq!(
        world.call(EXECVE, &[path, BASE + 64 * 1024 - 4, 0]),
        errno(Errno::EFAULT)
    );
    // 1024 copies of one pointer: too many entries.
    let one = world.string(6000, "a");
    let many: Vec<u8> = std::iter::repeat_n(one.to_le_bytes(), 1100)
        .flatten()
        .collect();
    let array = world.put(8000, &many);
    assert_eq!(world.call(EXECVE, &[path, array, 0]), errno(Errno::E2BIG));
}

#[test]
fn cwd_chdir_and_relative_paths() {
    let world = World::new();
    let mut buffer_size = 64;
    assert_eq!(
        world.call(GETCWD, &[BASE, buffer_size]),
        2,
        "\"/\" and its NUL"
    );
    assert_eq!(world.user(0, 2), b"/\0");
    world.vfs.mkdir("/etc").unwrap();
    write_file_raw(&world, "/etc/hello", b"hi");
    assert_eq!(world.call(CHDIR, &[world.string(100, "etc")]), 0);
    assert_eq!(world.call(GETCWD, &[BASE, buffer_size]), 5);
    assert_eq!(world.user(0, 5), b"/etc\0");
    // Relative open, stat, mkdir, and ..
    let fd = world.call(OPEN, &[world.string(100, "hello"), O_RDONLY]);
    assert!(fd >= 0);
    assert_eq!(world.call(MKDIR, &[world.string(100, "sub"), 0o755]), 0);
    assert!(world.vfs.stat("/etc/sub").is_ok());
    assert_eq!(world.call(CHDIR, &[world.string(100, "sub/../..")]), 0);
    assert_eq!(world.process.cwd(), "/");
    // Errors.
    assert_eq!(
        world.call(CHDIR, &[world.string(100, "/etc/hello")]),
        errno(Errno::ENOTDIR)
    );
    assert_eq!(
        world.call(CHDIR, &[world.string(100, "/nope")]),
        errno(Errno::ENOENT)
    );
    buffer_size = 1;
    assert_eq!(
        world.call(GETCWD, &[BASE, buffer_size]),
        errno(Errno::ERANGE)
    );
}

fn write_file_raw(world: &World, path: &str, data: &[u8]) {
    let fd = world
        .vfs
        .open(
            &world.files,
            path,
            crate::fs::OpenFlags::WRITE | crate::fs::OpenFlags::CREATE,
        )
        .unwrap();
    world.vfs.write(&world.files, fd, data).unwrap();
    world.vfs.close(&world.files, fd).unwrap();
}

#[test]
fn dup2_redirects_and_wait_nohang() {
    let world = World::new();
    let path = world.string(0, "/out");
    let file = world.call(OPEN, &[path, O_RDWR_CREAT]) as u64;
    // dup2(file, 5): writes to 5 land in the file.
    assert_eq!(world.call(DUP2, &[file, 5]), 5);
    let data = world.put(100, b"redirected");
    assert_eq!(world.call(WRITE, &[5, data, 10]), 10);
    assert_eq!(world.call(DUP, &[5]), (file + 1) as i64, "lowest free");
    assert_eq!(world.call(DUP2, &[77, 5]), errno(Errno::EBADF));
    assert_eq!(world.call(DUP2, &[file, u64::MAX]), errno(Errno::EBADF));
    let contents = {
        let fd = world
            .vfs
            .open(&world.files, "/out", crate::fs::OpenFlags::READ)
            .unwrap();
        let mut buffer = [0u8; 32];
        let count = world.vfs.read(&world.files, fd, &mut buffer).unwrap();
        buffer[..count].to_vec()
    };
    assert_eq!(contents, b"redirected");
    // WNOHANG: 0 while the child runs, then its pid.
    world.process.child_exited.set(false);
    assert_eq!(world.call(WAIT4, &[u64::MAX, 0, 1, 0]), 0);
    world.process.child_exited.set(true);
    assert_eq!(world.call(WAIT4, &[u64::MAX, 0, 1, 0]), 9);
    assert_eq!(world.call(FORK, &[]), 9);
    assert_eq!(world.call(GETPPID, &[]), 1);
}

#[test]
fn ioctl_answers_terminal_queries_only_for_the_console() {
    let world = World::new();
    let console = world.call(OPEN, &[world.string(0, "/dev/console"), abi::O_RDWR]) as u64;
    let file = world.call(OPEN, &[world.string(0, "/plain"), O_RDWR_CREAT]) as u64;
    // TIOCGWINSZ: rows, cols.
    assert_eq!(
        world.call(IOCTL, &[console, abi::TIOCGWINSZ, BASE + 100]),
        0
    );
    assert_eq!(world.user(100, 4), [25, 0, 80, 0]);
    // TCGETS: canonical mode with echo, ^C/^D/DEL as the control chars.
    assert_eq!(world.call(IOCTL, &[console, abi::TCGETS, BASE + 200]), 0);
    let termios = world.user(200, abi::TERMIOS_SIZE);
    let lflag = u32::from_le_bytes(termios[12..16].try_into().unwrap());
    assert_eq!(lflag & 0o12, 0o12, "ICANON | ECHO");
    assert_eq!(
        (termios[17], termios[17 + 2], termios[17 + 4]),
        (0x03, 0x7f, 0x04)
    );
    // Not a terminal, unknown request, bad fd, bad pointer.
    assert_eq!(
        world.call(IOCTL, &[file, abi::TIOCGWINSZ, BASE + 100]),
        errno(Errno::ENOTTY)
    );
    // Unsupported line discipline (c_line != 0) is rejected with EINVAL.
    let mut bad_termios = [0u8; abi::TERMIOS_SIZE];
    bad_termios[16] = 1;
    let invalid = world.put(300, &bad_termios);
    assert_eq!(
        world.call(IOCTL, &[console, abi::TCSETS, invalid]),
        errno(Errno::EINVAL)
    );
    assert_eq!(
        world.call(IOCTL, &[console, abi::SAEOS_CONSOLE_RENEW, 0]),
        errno(Errno::EPERM)
    );
    assert_eq!(
        world.call(IOCTL, &[77, abi::TCGETS, BASE + 100]),
        errno(Errno::EBADF)
    );
    assert_eq!(
        world.call(IOCTL, &[console, abi::TCGETS, 0]),
        errno(Errno::EFAULT)
    );
}

#[test]
fn termios_stty_and_pty_ioctls_roundtrip() {
    use crate::fs::devfs::ConsoleFile;

    let world = World::new();
    let console = world.call(OPEN, &[world.string(0, "/dev/console"), abi::O_RDWR]) as u64;
    let file = world.files.get(console as u32).unwrap();
    let device = file.inode.as_any().downcast_ref::<ConsoleFile>().unwrap();

    // TCSETSW (stty default) + full termios roundtrip including c_cflag baud and raw mode.
    let mut raw = abi::terminal_termios(false);
    raw[0..4].copy_from_slice(&0u32.to_le_bytes()); // c_iflag = 0
    raw[4..8].copy_from_slice(&0u32.to_le_bytes()); // c_oflag = 0
    raw[8..12].copy_from_slice(&(0o010002u32 | 0o60 | 0o200).to_le_bytes()); // B115200 | CS8 | CREAD
    raw[12..16].copy_from_slice(&0u32.to_le_bytes()); // c_lflag = 0 (-icanon -echo -isig)
    raw[17 + 6] = 1; // VMIN = 1
    let raw_ptr = world.put(400, &raw);
    assert_eq!(world.call(IOCTL, &[console, abi::TCSETSW, raw_ptr]), 0);
    assert_eq!(world.call(IOCTL, &[console, abi::TCGETS, BASE + 500]), 0);
    assert_eq!(world.user(500, abi::TERMIOS_SIZE), raw);

    // Non-canonical console read returns raw bytes without waiting for newline.
    device.feed_input(b"ab");
    assert_eq!(world.call(READ, &[console, BASE + 100, 16]), 2);
    assert_eq!(world.user(100, 2), b"ab");

    // TCFLSH discards queued input; invalid queue selector returns EINVAL.
    device.feed_input(b"discard");
    assert_eq!(world.call(IOCTL, &[console, abi::TCFLSH, abi::TCIFLUSH]), 0);
    assert_eq!(world.call(READ, &[console, BASE + 100, 16]), 0);
    assert_eq!(
        world.call(IOCTL, &[console, abi::TCFLSH, 99]),
        errno(Errno::EINVAL)
    );

    // TCSBRK and TCXONC succeed; TIOCSWINSZ updates console window size.
    assert_eq!(world.call(IOCTL, &[console, abi::TCSBRK, 1]), 0);
    assert_eq!(world.call(IOCTL, &[console, abi::TCXONC, 1]), 0);
    assert_eq!(
        world.call(IOCTL, &[console, abi::TCXONC, 99]),
        errno(Errno::EINVAL)
    );
    let mut win = [0u8; abi::WINSIZE_SIZE];
    win[0..2].copy_from_slice(&40u16.to_le_bytes());
    win[2..4].copy_from_slice(&120u16.to_le_bytes());
    let win_ptr = world.put(600, &win);
    assert_eq!(world.call(IOCTL, &[console, abi::TIOCSWINSZ, win_ptr]), 0);
    assert_eq!(
        world.call(IOCTL, &[console, abi::TIOCGWINSZ, BASE + 620]),
        0
    );
    assert_eq!(world.user(620, abi::WINSIZE_SIZE), win);

    // PtySlave supports TIOCGPTN (for ttyname -> /dev/pts/<n>), TCSETSW, TCFLSH.
    let ptmx = world.call(OPEN, &[world.string(0, "/dev/ptmx"), abi::O_RDWR]) as u64;
    let zero = world.put(640, &0i32.to_le_bytes());
    assert_eq!(world.call(IOCTL, &[ptmx, abi::TIOCSPTLCK, zero]), 0);
    assert_eq!(world.call(IOCTL, &[ptmx, abi::TIOCGPTN, BASE + 650]), 0);
    let ptn = u32::from_le_bytes(world.user(650, 4).try_into().unwrap());
    let slave_path = alloc::format!("/dev/pts/{ptn}");
    let slave = world.call(OPEN, &[world.string(700, &slave_path), abi::O_RDWR]) as u64;
    assert_eq!(world.call(IOCTL, &[slave, abi::TIOCGPTN, BASE + 660]), 0);
    assert_eq!(
        u32::from_le_bytes(world.user(660, 4).try_into().unwrap()),
        ptn
    );
    assert_eq!(world.call(IOCTL, &[slave, abi::TCSETSW, raw_ptr]), 0);
    assert_eq!(world.call(IOCTL, &[slave, abi::TCFLSH, abi::TCIOFLUSH]), 0);
}

#[test]
fn termios_echo_control_flushes_typeahead_without_echoing_it() {
    use crate::fs::devfs::ConsoleFile;

    let world = World::new();
    let console = world.call(OPEN, &[world.string(0, "/dev/console"), abi::O_RDWR]) as u64;
    let file = world.files.get(console as u32).unwrap();
    let device = file.inode.as_any().downcast_ref::<ConsoleFile>().unwrap();
    device.feed_input(b"sae\ntypeahead\n");
    assert_eq!(world.call(READ, &[console, BASE + 100, 256]), 4);
    assert_eq!(device.take_output(), b"sae\r\n");

    let off = world.put(400, &abi::terminal_termios(false));
    assert_eq!(world.call(IOCTL, &[console, abi::TCSETSF, off]), 0);
    assert_eq!(world.call(READ, &[console, BASE + 100, 256]), 0);
    assert_eq!(world.call(IOCTL, &[console, abi::TCGETS, BASE + 500]), 0);
    assert_eq!(
        world.user(500, abi::TERMIOS_SIZE),
        abi::terminal_termios(false)
    );
    device.feed_input(b"testx\x7f\n");
    assert_eq!(world.call(READ, &[console, BASE + 100, 256]), 5);
    assert_eq!(world.user(100, 5), b"test\n");
    assert!(device.take_output().is_empty());

    let on = world.put(400, &abi::terminal_termios(true));
    device.feed_input(b"kept\n");
    assert_eq!(world.call(IOCTL, &[console, abi::TCSETS, on]), 0);
    assert_eq!(world.call(READ, &[console, BASE + 100, 256]), 5);
    assert_eq!(device.take_output(), b"kept\r\n");
}

#[test]
fn dev_tty_and_fionread_and_tiocgsid_work() {
    use crate::fs::devfs::ConsoleFile;

    let world = World::new();
    // Before attaching a controlling terminal, /dev/tty returns ENXIO.
    assert_eq!(
        world.call(OPEN, &[world.string(0, "/dev/tty"), abi::O_RDWR]),
        errno(Errno::ENXIO)
    );
    let console = world.call(OPEN, &[world.string(16, "/dev/console"), abi::O_RDWR]) as u64;
    assert_eq!(world.call(SETSID, &[]), 5);
    assert_eq!(world.call(IOCTL, &[console, abi::TIOCSCTTY, 0]), 0);
    // TIOCGSID reports session id 5.
    assert_eq!(world.call(IOCTL, &[console, abi::TIOCGSID, BASE + 100]), 0);
    assert_eq!(
        i32::from_le_bytes(world.user(100, 4).try_into().unwrap()),
        5
    );
    // Opening /dev/tty now succeeds and shares the controlling terminal!
    let dev_tty = world.call(OPEN, &[world.string(0, "/dev/tty"), abi::O_RDWR]) as u64;
    let file = world.files.get(console as u32).unwrap();
    let device = file.inode.as_any().downcast_ref::<ConsoleFile>().unwrap();
    device.feed_input(b"hello\n");
    assert_eq!(world.call(IOCTL, &[dev_tty, abi::FIONREAD, BASE + 120]), 0);
    assert_eq!(
        i32::from_le_bytes(world.user(120, 4).try_into().unwrap()),
        6
    );
    // TIOCNOTTY detaches the controlling terminal; subsequent /dev/tty opens return ENXIO.
    assert_eq!(world.call(IOCTL, &[dev_tty, abi::TIOCNOTTY, 0]), 0);
    assert_eq!(world.call(READ, &[dev_tty, BASE + 200, 32]), 6);
    assert_eq!(world.user(200, 6), b"hello\n");
    assert_eq!(
        world.call(OPEN, &[world.string(0, "/dev/tty"), abi::O_RDWR]),
        errno(Errno::ENXIO)
    );
}

#[test]
fn credential_syscalls_set_groups_and_drop_ids() {
    let world = World::new();
    let console = world.string(0, "/dev/console");
    let inherited = world.call(OPEN, &[console, O_RDWR_CREAT]) as u64;
    let bytes = [44u32.to_le_bytes(), 29u32.to_le_bytes()].concat();
    let groups = world.put(256, &bytes);
    assert_eq!(world.call(GETUID, &[]), 0);
    assert_eq!(world.call(SETGROUPS, &[2, 1]), errno(Errno::EFAULT));
    assert_eq!(world.call(SETGROUPS, &[33, groups]), errno(Errno::EINVAL));
    assert_eq!(world.call(SETGROUPS, &[2, groups]), 0);
    assert_eq!(world.call(SETGID, &[1000]), 0);
    assert_eq!(world.call(SETUID, &[1000]), 0);
    for getter in [GETUID, GETEUID, GETGID, GETEGID] {
        assert_eq!(world.call(getter, &[]), 1000);
    }
    assert_eq!(world.call(GETGROUPS, &[0, 0]), 2);
    assert_eq!(
        world.call(GETGROUPS, &[1, BASE + 512]),
        errno(Errno::EINVAL)
    );
    assert_eq!(world.call(GETGROUPS, &[2, BASE + 512]), 2);
    assert_eq!(world.user(512, 8), bytes);
    assert_eq!(world.call(SETUID, &[1000]), 0);
    assert_eq!(world.call(SETGID, &[1000]), 0);
    for setter in [SETUID, SETGID] {
        assert_eq!(world.call(setter, &[0]), errno(Errno::EPERM));
    }
    assert_eq!(world.call(SETGROUPS, &[0, 0]), errno(Errno::EPERM));
    assert_eq!(world.call(OPEN, &[console, O_RDONLY]), errno(Errno::EACCES));
    assert_eq!(world.call(WRITE, &[inherited, groups, 0]), 0);
}

#[test]
fn permission_checks_apply_at_syscall_entry_points() {
    let world = World::new();
    let public = world.string(0, "/shared");
    let secret = world.string(64, "/secret");
    let through_secret = world.string(128, "/secret/../shared");
    let relocated = world.string(192, "/secret/relocated");
    assert_eq!(world.call(MKDIR, &[public, 0o777]), 0);
    assert_eq!(world.call(MKDIR, &[secret, 0o700]), 0);
    assert_eq!(world.call(SETGID, &[1000]), 0);
    assert_eq!(world.call(SETUID, &[1000]), 0);
    assert_eq!(
        world.call(STAT, &[through_secret, BASE + 1024]),
        errno(Errno::EACCES)
    );
    assert_eq!(world.call(CHDIR, &[secret]), errno(Errno::EACCES));
    assert_eq!(world.call(CHDIR, &[public]), 0);
    let note = world.string(256, "note");
    let fd = world.call(OPEN, &[note, O_RDWR_CREAT, 0o640]);
    assert!(fd >= 0);
    assert_eq!(world.call(FSTAT, &[fd as u64, BASE + 1024]), 0);
    for (offset, value) in [(24, abi::S_IFREG | 0o640), (28, 1000), (32, 1000)] {
        assert_eq!(world.user(1024 + offset, 4), value.to_le_bytes());
    }
    assert_eq!(world.call(RENAME, &[note, relocated]), errno(Errno::EACCES));
    assert_eq!(world.call(CHOWN, &[note, 0, 0]), errno(Errno::EPERM));
    assert_eq!(world.call(CHMOD, &[note, 0]), 0);
    assert_eq!(world.call(OPEN, &[note, O_RDONLY]), errno(Errno::EACCES));
    assert_eq!(world.call(WRITE, &[fd as u64, BASE + 1200, 1]), 1);
    assert_eq!(world.call(UNLINK, &[note]), 0);
}

#[test]
fn poll_and_descriptor_flags_for_a_pty() {
    use crate::fs::readiness::*;
    let world = World::new();
    let master = world.call(
        OPEN,
        &[world.string(0, "/dev/ptmx"), abi::O_RDWR | abi::O_CLOEXEC],
    );
    assert_eq!(world.call(FCNTL, &[master as u64, 1]), 1);
    let dup = world.call(DUP, &[master as u64]) as u64;
    assert_eq!(world.call(FCNTL, &[dup, 1]), 0);
    assert_eq!(world.call(DUP2, &[master as u64, master as u64]), master);
    assert_eq!(world.call(FCNTL, &[master as u64, 1]), 1);
    assert_eq!(world.call(FCNTL, &[dup, 4, abi::O_NONBLOCK]), 0);
    assert_eq!(
        world.call(FCNTL, &[master as u64, 3]),
        (abi::O_RDWR | abi::O_NONBLOCK) as i64
    );
    let fork = world.files.fork();
    assert!(fork.get(master as u32).unwrap().nonblocking());
    assert_eq!(fork.close_on_exec(master as u32), Ok(true));
    fork.close_exec_descriptors();
    assert_eq!(fork.close_on_exec(master as u32), Err(Errno::EBADF));
    assert_eq!(world.files.close_on_exec(master as u32), Ok(true));
    drop(fork);

    let arg = world.put(200, &0u32.to_le_bytes());
    assert_eq!(world.call(IOCTL, &[master as u64, abi::TIOCSPTLCK, arg]), 0);
    assert_eq!(world.call(IOCTL, &[master as u64, abi::TIOCGPTN, arg]), 0);
    let number = u32::from_le_bytes(world.user(200, 4).try_into().unwrap());
    let slave = world.call(
        OPEN,
        &[world.string(80, &format!("/dev/pts/{number}")), abi::O_RDWR],
    );
    let null = world.call(OPEN, &[world.string(125, "/dev/null"), abi::O_RDWR]);
    let regular = world.call(OPEN, &[world.string(150, "/regular"), O_RDWR_CREAT, 0o644]);
    let poll = |entries: &[(i32, i16)]| {
        let mut bytes = Vec::new();
        for &(fd, events) in entries {
            bytes.extend_from_slice(&fd.to_le_bytes());
            bytes.extend_from_slice(&events.to_le_bytes());
            bytes.extend_from_slice(&i16::MAX.to_le_bytes());
        }
        let pointer = world.put(1000, &bytes);
        let count = world.call(POLL, &[pointer, entries.len() as u64, 0]);
        let results: Vec<_> = world
            .user(1000, bytes.len())
            .chunks_exact(8)
            .map(|entry| i16::from_le_bytes(entry[6..].try_into().unwrap()))
            .collect();
        (count, results)
    };
    assert_eq!(
        poll(&[
            (master as i32, POLLIN | POLLOUT),
            (slave as i32, POLLIN),
            (-1, POLLIN),
            (999, 0),
            (null as i32, 0),
            (regular as i32, POLLIN)
        ]),
        (4, vec![POLLOUT, 0, 0, POLLNVAL, POLLERR, POLLIN]),
    );
    assert_eq!(
        world.call(READ, &[master as u64, arg, 1]),
        errno(Errno::EAGAIN)
    );
    assert_eq!(
        world.call(WRITE, &[slave as u64, world.put(300, b"x"), 1]),
        1
    );
    assert_eq!(world.call(CLOSE, &[slave as u64]), 0);
    assert_eq!(
        poll(&[(master as i32, POLLIN)]),
        (1, vec![POLLIN | POLLHUP])
    );
    assert_eq!(world.call(READ, &[master as u64, arg, 1]), 1);
    assert_eq!(
        world.call(READ, &[master as u64, arg, 1]),
        errno(Errno::EIO)
    );
    assert_eq!(poll(&[(master as i32, 0)]), (1, vec![POLLHUP]));
}

#[test]
fn signal_action_and_mask_use_linux_word_layout() {
    use crate::process::signals::{SA_RESTORER, SIGWINCH};
    let world = World::new();
    let encode = |words: [u64; 4]| {
        words
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let action = encode([BASE, SA_RESTORER, BASE + 1000, 2]);
    let new = world.put(100, &action);
    let old = world.put(200, &[0xff; 32]);
    assert_eq!(world.call(RT_SIGACTION, &[SIGWINCH as u64, new, old, 8]), 0);
    assert_eq!(world.user(200, 32), [0; 32]);
    assert_eq!(world.call(RT_SIGACTION, &[SIGWINCH as u64, 0, old, 8]), 0);
    assert_eq!(world.user(200, 32), action);
    let requested = (1u64 << (SIGWINCH - 1)) | (1 << (9 - 1)) | (1 << (19 - 1));
    let new = world.put(300, &requested.to_le_bytes());
    assert_eq!(world.call(RT_SIGPROCMASK, &[2, new, old, 8]), 0);
    assert_eq!(world.user(200, 8), [0; 8]);
    assert_eq!(world.call(RT_SIGPROCMASK, &[0, 0, old, 8]), 0);
    assert_eq!(world.user(200, 8), (1u64 << (SIGWINCH - 1)).to_le_bytes());
}

#[test]
fn syscall_futex_and_tgkill_narrow_32bit_args() {
    let world = World::new();
    let aligned = BASE + 256;
    // Dirty upper 32 bits in `op` (FUTEX_WAKE_PRIVATE = 129) must narrow cleanly
    // to 32-bit `op` and hit `ProcessOps::futex_wake` (default stub ENOSYS),
    // whereas an unaligned pointer still returns EINVAL.
    let dirty_wake = 0xffff_ffff_0000_0000u64 | 129;
    assert_eq!(
        world.call(FUTEX, &[aligned + 1, dirty_wake, 1, 0]),
        errno(Errno::EINVAL)
    );
    assert_eq!(
        world.call(FUTEX, &[aligned, dirty_wake, 1, 0]),
        errno(Errno::ENOSYS)
    );

    // Dirty upper 32 bits in `tgkill` args narrow to positive i32s (reaching
    // ProcessOps::tgkill -> ENOSYS), while 32-bit negative values return EINVAL.
    let dirty_pos = 0xdead_beef_0000_0001u64;
    let dirty_sig = 0x1234_5678_0000_0000u64;
    assert_eq!(
        world.call(TGKILL, &[dirty_pos, dirty_pos, dirty_sig]),
        errno(Errno::ENOSYS)
    );
    assert_eq!(world.call(TGKILL, &[0, 1, 0]), errno(Errno::EINVAL));
    assert_eq!(
        world.call(TGKILL, &[1, 1, u32::MAX as u64]),
        errno(Errno::EINVAL)
    );
}

#[test]
fn ioctl_record_rejects_unmapped_output_tail_before_mutating() {
    use crate::syscall::abi::vfio as vfio_abi;
    use core::sync::atomic::{AtomicUsize, Ordering};

    struct CountingIoctlInode {
        stat: crate::fs::inode::Stat,
        calls: Arc<AtomicUsize>,
    }

    impl crate::fs::inode::Inode for CountingIoctlInode {
        fn stat(&self) -> crate::fs::inode::Stat {
            self.stat
        }
        fn kind(&self) -> crate::fs::inode::InodeKind {
            crate::fs::inode::InodeKind::CharDevice
        }
        fn ioctl_record(&self, _request: u64, _record: &mut [u8]) -> crate::fs::FsResult<u64> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(0)
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let world = World::new();
    let inode = Arc::new(CountingIoctlInode {
        stat: crate::fs::inode::Stat {
            ino: 9999,
            fs_id: 99,
            kind: crate::fs::inode::InodeKind::CharDevice,
            size: 0,
            nlink: 1,
            mtime_ns: 0,
            permissions: crate::fs::credentials::Permissions::root(0o600),
        },
        calls: Arc::clone(&calls),
    });
    let fd = world
        .files
        .insert(crate::fs::file::OpenFile::new(
            inode,
            crate::fs::file::OpenFlags::READ_WRITE,
        ))
        .unwrap();

    // Place a 120-byte BIND_DEVICE argument only 8 bytes before the end of
    // FakeUser memory (input = 8 bytes fits, output = 120 bytes overflows!).
    // `ioctl_record` must NOT be invoked before output-buffer writability fails.
    let near_end = BASE + 64 * 1024 - 8;
    assert_eq!(
        world.call(IOCTL, &[fd as u64, vfio_abi::BIND_DEVICE, near_end]),
        errno(Errno::EFAULT)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // A valid in-bounds buffer reaches `ioctl_record` normally.
    let valid = world.put(64, &[0u8; vfio_abi::BIND_DEVICE_OUT_SIZE]);
    assert_eq!(
        world.call(IOCTL, &[fd as u64, vfio_abi::BIND_DEVICE, valid]),
        0
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
