//! The kernel's filesystem instance: the global VFS, boot-time mounts, and
//! the file API on behalf of the current process.

use super::devfs::DevFs;
use super::errno::{Errno, FsResult};
use super::file::{Fd, FileTable, OpenFlags, Whence};
use super::initramfs;
use super::inode::{DirEntry, FileSystem, Stat};
#[cfg(feature = "procfs")]
use super::procfs::{Generator, ProcFs};
use super::ramfs::RamFs;
use super::vfs::Vfs;
use crate::boot::boot_info::{BootInfo, DisplayMode, PhysicalRange};
use crate::mm::PhysAddr;
use crate::mm::paging::phys_to_virt;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub static VFS: Vfs = Vfs::new();

static INITRAMFS_LOADED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Whether the bootloader handed over an initramfs (`init` says so when it
/// finds no program to run).
pub fn initramfs_loaded() -> bool {
    INITRAMFS_LOADED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Mount ramfs at `/` and unpack every initramfs archive the bootloader
/// loaded into it (later archives override earlier files), then hand their
/// memory back. Then mount devfs at `/dev` and (with `procfs`) procfs at
/// `/proc`. Needs the page heap: initramfs files are each one allocation,
/// and the static heap (10 MiB) could not hold a large one.
pub fn init(boot_info: &BootInfo) {
    assert!(
        crate::mm::heap::page_heap_enabled(),
        "fs::init before the page heap (mm::finish_boot)"
    );
    let usable = crate::mm::frame::stats().usable_frames * 4096;
    let root = RamFs::with_limit(super::ramfs::root_limit(usable));
    VFS.mount("/", root.clone()).expect("mount ramfs at /");
    let archives: Vec<PhysicalRange> = boot_info.initramfs.iter().flatten().copied().collect();
    if archives.is_empty() {
        crate::kwarn!("fs: no initramfs; / starts empty");
    } else {
        INITRAMFS_LOADED.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    for range in archives {
        // Bootloader memory is ordinary RAM, reachable through the direct map.
        let archive = unsafe {
            core::slice::from_raw_parts(
                phys_to_virt(PhysAddr(range.start)).0 as *const u8,
                (range.end - range.start) as usize,
            )
        };
        match initramfs::unpack(&root.root(), archive) {
            Ok(unpacked) => {
                crate::kinfo!(
                    "fs: initramfs at {:#x}: {} files, {} bytes",
                    range.start,
                    unpacked.files,
                    unpacked.bytes
                );
                for (path, error, size) in &unpacked.skipped {
                    crate::kerror!(
                        "fs: initramfs: /{} ({} KiB) not unpacked: {:?}",
                        path,
                        size.div_ceil(1024),
                        error
                    );
                }
            }
            Err(error) => {
                crate::kerror!("fs: initramfs at {:#x} rejected: {:?}", range.start, error)
            }
        }
    }
    let held = crate::mm::frame::held_frames();
    crate::mm::release_initramfs();
    let released = held - crate::mm::frame::held_frames();
    if released != 0 {
        crate::kinfo!("fs: released {} KiB of initramfs memory", released * 4);
    }
}

/// Mount devices after PCI probes and boot-time framebuffer numbering.
pub fn mount_devices(boot_info: &BootInfo) {
    let display = cfg!(feature = "keyboard")
        && match boot_info.display {
            DisplayMode::VgaText { .. } => cfg!(feature = "vga-text"),
            DisplayMode::GopFramebuffer(_) => cfg!(feature = "framebuffer"),
        };
    let params = crate::cmdline::params();
    let shared = match params.get("saeos.tty") {
        Some("shared") => true,
        Some("split") | None => false,
        Some(mode) => {
            crate::kwarn!(
                "fs: unknown saeos.tty mode {:?}; using split terminals",
                mode
            );
            false
        }
    } || (cfg!(feature = "kernel-shell") && params.flag("saeos.kshell"));
    mount_pseudo(
        "/dev",
        DevFs::with_terminals(shared, display, cfg!(feature = "serial")),
    );
    #[cfg(feature = "procfs")]
    mount_pseudo(
        "/proc",
        ProcFs::new(alloc::vec![
            ("cmdline", generator(proc_cmdline)),
            (
                "interrupts",
                generator(crate::arch::x86_64::vectors::proc_text)
            ),
            ("meminfo", generator(proc_meminfo)),
            ("mounts", generator(proc_mounts)),
            ("fb", generator(crate::drivers::fb::proc_text)),
            ("pci", generator(crate::drivers::pci::proc_text)),
            ("sound", generator(crate::sound::proc_text)),
            #[cfg(feature = "net")]
            ("netcfg", generator(crate::net::status)),
        ]),
    );
}

#[cfg(feature = "procfs")]
fn generator(function: fn() -> Vec<u8>) -> Generator {
    Arc::new(function)
}

/// Create `path` (unless the initramfs did) and mount `filesystem` there.
fn mount_pseudo(path: &str, filesystem: Arc<dyn FileSystem>) {
    if let Err(error) = VFS.mkdir(path).or_else(|error| match error {
        Errno::EEXIST => Ok(()),
        error => Err(error),
    }) {
        crate::kerror!("fs: cannot create {}: {}", path, error);
    }
    if let Err(error) = VFS.mount(path, filesystem) {
        crate::kerror!("fs: cannot mount {}: {}", path, error);
    }
}

/// `/proc/cmdline`: the command line and a newline, exactly as Linux.
#[cfg(feature = "procfs")]
fn proc_cmdline() -> Vec<u8> {
    let mut contents = Vec::from(crate::cmdline::raw().as_bytes());
    contents.push(b'\n');
    contents
}

/// `/proc/meminfo`: physical memory, in Linux's format (kB).
#[cfg(feature = "procfs")]
fn proc_meminfo() -> Vec<u8> {
    let stats = crate::mm::frame::stats();
    alloc::format!(
        "MemTotal: {:>8} kB\nMemFree:  {:>8} kB\n",
        stats.usable_frames * 4,
        stats.free_frames * 4
    )
    .into_bytes()
}

/// `/proc/mounts`: `device mountpoint type options 0 0`, as Linux.
#[cfg(feature = "procfs")]
fn proc_mounts() -> Vec<u8> {
    let mut contents = alloc::string::String::new();
    for (path, name) in VFS.mounts() {
        contents.push_str(&alloc::format!("{name} {path} {name} rw 0 0\n"));
    }
    contents.into_bytes()
}

/// The current task's process file table. Taken under a brief process-table
/// lock and released before any I/O, so file operations never run with
/// interrupts masked.
pub fn current_files() -> FsResult<Arc<FileTable>> {
    let task = crate::scheduler::current().ok_or(Errno::EBADF)?;
    let process = crate::scheduler::SCHEDULER
        .lock()
        .task(task)
        .and_then(|task| task.process_id)
        .ok_or(Errno::EBADF)?;
    crate::scheduler::PROCESSES
        .lock()
        .process(process)
        .map(|process| process.files.clone())
        .ok_or(Errno::EBADF)
}

pub fn open(path: &str, flags: OpenFlags) -> FsResult<Fd> {
    VFS.open(&*current_files()?, path, flags)
}

pub fn close(fd: Fd) -> FsResult<()> {
    VFS.close(&*current_files()?, fd)
}

pub fn read(fd: Fd, buf: &mut [u8]) -> FsResult<usize> {
    VFS.read(&*current_files()?, fd, buf)
}

pub fn write(fd: Fd, buf: &[u8]) -> FsResult<usize> {
    VFS.write(&*current_files()?, fd, buf)
}

pub fn lseek(fd: Fd, offset: i64, whence: Whence) -> FsResult<u64> {
    VFS.lseek(&*current_files()?, fd, offset, whence)
}

pub fn fstat(fd: Fd) -> FsResult<Stat> {
    VFS.fstat(&*current_files()?, fd)
}

pub fn readdir(fd: Fd) -> FsResult<Vec<DirEntry>> {
    VFS.readdir(&*current_files()?, fd)
}

pub fn stat(path: &str) -> FsResult<Stat> {
    VFS.stat(path)
}

pub fn mkdir(path: &str) -> FsResult<()> {
    VFS.mkdir(path)
}

pub fn unlink(path: &str) -> FsResult<()> {
    VFS.unlink(path)
}

pub fn rmdir(path: &str) -> FsResult<()> {
    VFS.rmdir(path)
}

pub fn rename(old: &str, new: &str) -> FsResult<()> {
    VFS.rename(old, new)
}
