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
use super::sysfs::{Entry, SysFs};
use super::vfs::Vfs;
use crate::boot::boot_info::{BootInfo, DisplayMode, PhysicalRange};
use crate::drivers::{fb, pci};
use crate::mm::PhysAddr;
use crate::mm::paging::phys_to_virt;
use alloc::vec::Vec;
use alloc::{format, sync::Arc, vec};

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
/// memory back. Needs the page heap: initramfs files are each one allocation,
/// and the static heap (10 MiB) could not hold a large one.
pub fn init(boot_info: &BootInfo) {
    assert!(
        crate::mm::heap::page_heap_enabled(),
        "fs::init before the page heap (mm::finish_boot)"
    );
    let usable_frames = crate::mm::frame::stats().usable_frames;
    super::cache::init_memory_budget(usable_frames as usize);
    let root = RamFs::with_limit(super::ramfs::root_limit(usable_frames * 4096));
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
    if !crate::exec::eager_requested() {
        crate::mm::image::init(usable_frames);
    }
}

/// Mount device and kernel filesystems after PCI probes and framebuffer numbering.
pub fn mount_devices(boot_info: &BootInfo) {
    let display = cfg!(any(
        feature = "keyboard",
        feature = "usb-keyboard",
        feature = "gpm"
    )) && match boot_info.display {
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
    mount_pseudo("/sys", sysfs());
    #[cfg(feature = "procfs")]
    mount_pseudo(
        "/proc",
        ProcFs::with_entries({
            let files: Vec<(&'static str, Generator)> = alloc::vec![
                ("cmdline", generator(proc_cmdline)),
                ("cpuinfo", generator(crate::arch::x86_64::smp::proc_text)),
                (
                    "interrupts",
                    generator(crate::arch::x86_64::vectors::proc_text)
                ),
                ("meminfo", generator(proc_meminfo)),
                #[cfg(feature = "user-test")]
                (
                    "dynamic-stats",
                    generator(crate::mm::address_space::dynamic_stats)
                ),
                ("mounts", generator(proc_mounts)),
                ("fb", generator(crate::drivers::fb::proc_text)),
                #[cfg(feature = "iommu")]
                ("iommu", generator(crate::arch::x86_64::iommu::proc_text)),
                ("pci", generator(crate::drivers::pci::proc_text)),
                (
                    "pci-drivers",
                    generator(crate::drivers::pci::proc_text_with_drivers),
                ),
                ("sound", generator(crate::sound::proc_text)),
                #[cfg(feature = "net")]
                ("netcfg", generator(crate::net::status)),
            ];
            let entries: Vec<_> = files
                .into_iter()
                .map(|(name, read)| (name, super::procfs::Entry::File(read)))
                .collect();
            #[cfg(feature = "crypto-user-api")]
            let entries = entries
                .into_iter()
                .chain(crate::crypto::global().proc_entries())
                .collect();
            #[cfg(all(feature = "sysctl", not(feature = "crypto-user-api")))]
            let entries = entries
                .into_iter()
                .chain(core::iter::once((
                    "sys",
                    crate::sysctl::Registry::default().into_entry(),
                )))
                .collect();
            entries
        }),
    );
}

fn sysfs() -> Arc<SysFs> {
    let framebuffers = (0..fb::count())
        .map(|index| {
            let size = Entry::file(move || {
                let info = fb::screen_info(index)?;
                Ok(format!("{},{}\n", info.width, info.height).into_bytes())
            });
            let stride = Entry::file(move || {
                let info = fb::screen_info(index)?;
                Ok(format!("{}\n", info.stride).into_bytes())
            });
            (
                format!("fb{index}"),
                Entry::Directory(vec![
                    ("virtual_size".into(), size),
                    ("stride".into(), stride),
                ]),
            )
        })
        .collect();

    let mut devices = pci::devices();
    devices.sort_unstable_by_key(|device| device.address);
    let pci_devices = devices
        .into_iter()
        .map(|device| {
            let address = device.address;
            let attribute = |show: fn(&pci::device::PciDevice) -> Vec<u8>| {
                Entry::file(move || {
                    let device =
                        pci::find(|device| device.address == address).ok_or(Errno::ENODEV)?;
                    Ok(show(&device))
                })
            };
            (
                format!("0000:{address}"),
                Entry::Directory(vec![
                    (
                        "vendor".into(),
                        attribute(|device| format!("0x{:04x}\n", device.vendor).into_bytes()),
                    ),
                    (
                        "device".into(),
                        attribute(|device| format!("0x{:04x}\n", device.device_id).into_bytes()),
                    ),
                    (
                        "class".into(),
                        attribute(|device| {
                            format!(
                                "0x{:02x}{:02x}{:02x}\n",
                                device.class, device.subclass, device.prog_if
                            )
                            .into_bytes()
                        }),
                    ),
                ]),
            )
        })
        .collect();

    SysFs::new(vec![
        (
            "class".into(),
            Entry::Directory(vec![("graphics".into(), Entry::Directory(framebuffers))]),
        ),
        (
            "bus".into(),
            Entry::Directory(vec![(
                "pci".into(),
                Entry::Directory(vec![("devices".into(), Entry::Directory(pci_devices))]),
            )]),
        ),
    ])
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
    let cache = super::cache::stats();
    alloc::format!(
        "MemTotal: {:>8} kB\nMemFree:  {:>8} kB\nCached:   {:>8} kB\nDirty:    {:>8} kB\n",
        stats.usable_frames * 4,
        stats.free_frames * 4,
        cache.cached_pages * 4,
        cache.dirty_pages * 4
    )
    .into_bytes()
}

/// Honor optional `saeos.mount=/dev/vda:/work` kernel command line parameter
/// after the scheduler and interrupts are active.
pub fn auto_mount_cmdline() {
    let Some(spec) = crate::cmdline::params().get("saeos.mount") else {
        return;
    };
    let Some((source, target)) = spec.split_once(':') else {
        crate::kwarn!("fs: invalid saeos.mount={:?} (expected <dev>:<dir>)", spec);
        return;
    };
    let dev_inode = match VFS.lookup(source) {
        Ok(inode) => inode,
        Err(err) => {
            crate::kwarn!("fs: saeos.mount: cannot find {}: {}", source, err);
            return;
        }
    };
    let Some(device) = dev_inode.as_block_device() else {
        crate::kwarn!("fs: saeos.mount: {} is not a block device", source);
        return;
    };
    if let Err(err) = VFS.mkdir(target).or_else(|e| match e {
        Errno::EEXIST => Ok(()),
        other => Err(other),
    }) {
        crate::kwarn!("fs: saeos.mount: cannot create {}: {}", target, err);
        return;
    }
    match super::ext2::Ext2Fs::mount(device, false) {
        Ok(fs) => {
            if let Err(err) = VFS.mount(target, fs) {
                crate::kwarn!(
                    "fs: saeos.mount: mount {} on {} failed: {}",
                    source,
                    target,
                    err
                );
            } else {
                crate::kinfo!("fs: mounted {} (ext2) on {}", source, target);
            }
        }
        Err(err) => {
            crate::kwarn!("fs: saeos.mount: ext2 mount {} failed: {}", source, err);
        }
    }
}

/// `/proc/mounts`: `device mountpoint type options 0 0`, as Linux.
#[cfg(feature = "procfs")]
fn proc_mounts() -> Vec<u8> {
    let mut contents = alloc::string::String::new();
    for (path, name, read_only) in VFS.mounts() {
        let mode = if read_only { "ro" } else { "rw" };
        contents.push_str(&format!("{name} {path} {name} {mode} 0 0\n"));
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
