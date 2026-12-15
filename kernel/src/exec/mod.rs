//! Turning a program file into a ready-to-run user image.
//!
//! ```text
//! prepare("/bin/hello", argv, envp)
//!   snapshot the file (VFS)      -> elf::plan: validated segments
//!   new AddressSpace             -> segment pages populated on demand
//!                                   from the executable snapshot
//!   user stack below USER_STACK_TOP (guard page under it)
//!                                -> stack::build: argc, argv, envp, auxv
//!   => PreparedImage { space, entry, stack_pointer }
//! ```
//!
//! Entering the image (`iretq` to ring 3 at `entry` with `stack_pointer`)
//! comes with the ring-3 work; everything up to that point is here and is
//! checked by the boot test. Dropping a `PreparedImage` frees it entirely.

pub mod elf;
pub mod stack;

use crate::fs::Errno;
use crate::fs::credentials::Credentials;
use crate::fs::inode::Inode;
use crate::fs::ramfs::RamFile;
use crate::mm::image::{Image, ImageSource};
use crate::mm::paging::{AddressSpace, PageFlags, phys_to_virt};
use crate::mm::uaccess::USER_TOP;
use crate::mm::{PhysAddr, PhysFrame, VirtAddr, frame};
use alloc::{sync::Arc, vec::Vec};

const PAGE: u64 = elf::PAGE_SIZE;

/// User virtual base of the read-only `[vvar]` data page (immediately below `[vdso]`).
pub const USER_VVAR_BASE: u64 = USER_TOP - (crate::vdso::VDSO_MAX_PAGES as u64 + 2) * PAGE;
/// User virtual base of the kernel-injected ELF64 `[vdso]` (immediately above `[vvar]`).
pub const USER_VDSO_BASE: u64 = USER_VVAR_BASE + PAGE;
/// Top of the initial user stack. One unmapped guard page sits between the
/// stack top and `[vvar]`, and one unmapped guard page sits below `USER_TOP`.
pub const USER_STACK_TOP: u64 = USER_VVAR_BASE - PAGE;
// Compilers can recurse deeply while parsing; map stack pages on demand.
pub const USER_STACK_PAGES: u64 = (8 * 1024 * 1024) / PAGE;
/// Initial working space below the pages holding arguments and environment.
const STACK_WORKING_PAGES: u64 = 4;
/// Below the stack: one unmapped guard page. Programs load beneath it.
pub const USER_STACK_GUARD: u64 = USER_STACK_TOP - (USER_STACK_PAGES + 1) * PAGE;
/// Bound the combined argument and environment data independently of stack size.
const ARGUMENT_LIMIT: usize = 32 * 1024;
/// Largest program file accepted (2 GiB for demand-paged LLVM binaries).
const MAX_PROGRAM_SIZE: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) fn eager_requested() -> bool {
    crate::cmdline::params().flag("saeos.exec.eager")
}

pub struct PreparedImage {
    pub space: AddressSpace,
    /// The image, heap start and stack, for `brk`/`mmap` later.
    pub map: crate::mm::vma::MemoryMap,
    pub entry: u64,
    pub stack_pointer: u64,
    /// Effective UID to adopt on `execve` when the binary carries `S_ISUID`.
    pub setuid: Option<u32>,
}

/// The memory map of a freshly loaded image: its segments and the stack;
/// the heap starts on the page after the highest segment, and `mmap` uses
/// the space below the stack guard.
fn memory_map(
    plan: &elf::LoadPlan,
    interp: Option<&elf::LoadPlan>,
    vdso_pages: usize,
) -> Result<crate::mm::vma::MemoryMap, Errno> {
    use crate::mm::vma::{MemoryMap, Protection, Region, RegionKind};
    let mut regions: Vec<Region> = core::iter::once(plan)
        .chain(interp)
        .enumerate()
        .flat_map(|(index, image)| image.segments.iter().map(move |segment| (index, segment)))
        .map(|(index, segment)| Region {
            start: segment.start,
            end: segment.end,
            protection: Protection {
                read: true,
                write: segment.flags.write,
                execute: segment.flags.execute,
            },
            kind: RegionKind::Image(index),
        })
        .collect();
    regions.push(Region {
        start: USER_STACK_TOP - USER_STACK_PAGES * PAGE,
        end: USER_STACK_TOP,
        protection: Protection::READ_WRITE,
        kind: RegionKind::Stack,
    });
    if vdso_pages > 0 {
        regions.push(Region {
            start: USER_VVAR_BASE,
            end: USER_VVAR_BASE + PAGE,
            protection: Protection::READ,
            kind: RegionKind::Vvar,
        });
        regions.push(Region {
            start: USER_VDSO_BASE,
            end: USER_VDSO_BASE + vdso_pages as u64 * PAGE,
            protection: Protection::READ_EXECUTE,
            kind: RegionKind::Vdso,
        });
    }
    let brk_start = plan
        .segments
        .iter()
        .map(|segment| segment.end)
        .max()
        .unwrap_or(crate::mm::vma::MIN_ADDRESS);
    MemoryMap::new(&regions, brk_start, USER_STACK_GUARD).map_err(|_| Errno::ENOEXEC)
}

fn read_program(inode: &dyn Inode) -> Result<Vec<u8>, Errno> {
    let size = inode.stat().size;
    if size > MAX_PROGRAM_SIZE {
        return Err(Errno::ENOEXEC);
    }
    let mut file = Vec::new();
    file.try_reserve_exact(size as usize)
        .map_err(|_| Errno::ENOMEM)?;
    file.resize(size as usize, 0);
    let mut filled = 0;
    while filled < file.len() {
        match inode.read_at(filled as u64, &mut file[filled..])? {
            0 => break,
            count => filled += count,
        }
    }
    file.truncate(filled);
    crate::perf::EXEC_BYTES.add(filled as u64);
    Ok(file)
}

fn page_flags(flags: elf::SegmentFlags) -> PageFlags {
    if flags.execute {
        PageFlags::USER_READ_EXECUTE
    } else if flags.write {
        PageFlags::USER_READ_WRITE
    } else {
        PageFlags::USER_READ
    }
}

/// A zeroed frame and its kernel (direct-map) view.
fn new_page() -> Result<(PhysFrame, &'static mut [u8; 4096]), Errno> {
    let frame = frame::alloc_frame_zeroed().ok_or(Errno::ENOMEM)?;
    let page = unsafe { &mut *(phys_to_virt(PhysAddr(frame.0)).0 as *mut [u8; 4096]) };
    Ok((frame, page))
}

fn map_page(
    space: &AddressSpace,
    address: u64,
    frame: PhysFrame,
    flags: PageFlags,
) -> Result<(), Errno> {
    space
        .map_owned(VirtAddr(address), frame, flags)
        .map_err(|_| {
            frame::free_frame(frame);
            Errno::ENOMEM
        })
}

/// 16 bytes for `AT_RANDOM`. Not cryptographic: mixed from the TSC until
/// the kernel has an entropy source.
fn random_bytes() -> [u8; 16] {
    let mut state = crate::arch::x86_64::cpu::rdtsc() ^ 0x9e37_79b9_7f4a_7c15;
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    bytes
}

/// Load `path` into a fresh address space with its initial stack.
pub fn prepare(path: &str, argv: &[&str], envp: &[&str]) -> Result<PreparedImage, Errno> {
    prepare_as(path, argv, envp, &Credentials::ROOT)
}

pub fn prepare_as(
    path: &str,
    argv: &[&str],
    envp: &[&str],
    credentials: &Credentials,
) -> Result<PreparedImage, Errno> {
    let _timer = crate::perf::ExecTimer::start();
    let inode = crate::fs::VFS.executable(path, credentials)?;
    let perms = inode.stat().permissions;
    let setuid = (perms.mode & crate::fs::credentials::S_ISUID != 0).then_some(perms.uid);
    let secure = setuid.is_some_and(|file_uid| file_uid != credentials.real_uid);
    let snapshot = inode
        .as_any()
        .downcast_ref::<RamFile>()
        .map(RamFile::snapshot);
    let eager = eager_requested();
    let mut fallback = Vec::new();
    let (plan, path_interp): (elf::LoadPlan, Option<alloc::string::String>) =
        if let Some(snapshot) = &snapshot {
            if snapshot.bytes().len() as u64 > MAX_PROGRAM_SIZE {
                return Err(Errno::ENOEXEC);
            }
            let (p, interp) = elf::program(snapshot.bytes(), USER_STACK_GUARD, false)?;
            (p, interp.map(alloc::string::ToString::to_string))
        } else if !eager {
            if inode.stat().size > MAX_PROGRAM_SIZE {
                return Err(Errno::ENOEXEC);
            }
            elf::program_from_inode(inode.as_ref(), USER_STACK_GUARD, false)?
        } else {
            fallback = read_program(inode.as_ref())?;
            let (p, interp) = elf::program(&fallback, USER_STACK_GUARD, false)?;
            (p, interp.map(alloc::string::ToString::to_string))
        };
    let interpreter = if let Some(name) = path_interp.as_deref() {
        let interp_inode = crate::fs::VFS.executable(name, credentials)?;
        if let Some(ram) = interp_inode.as_any().downcast_ref::<RamFile>() {
            let source = ram.snapshot();
            if source.bytes().len() as u64 > MAX_PROGRAM_SIZE {
                return Err(Errno::ENOEXEC);
            }
            let (plan, _) = elf::program(source.bytes(), USER_STACK_GUARD, true)?;
            Some(Image {
                source: ImageSource::RamSnapshot(source),
                plan,
                shared: false,
            })
        } else {
            if interp_inode.stat().size > MAX_PROGRAM_SIZE {
                return Err(Errno::ENOEXEC);
            }
            let (plan, _) = elf::program_from_inode(interp_inode.as_ref(), USER_STACK_GUARD, true)?;
            Some(Image {
                source: ImageSource::Inode(interp_inode),
                plan,
                shared: false,
            })
        }
    } else {
        None
    };
    let vdso = crate::vdso::mapping();
    let map = memory_map(
        &plan,
        interpreter.as_ref().map(|i| &i.plan),
        vdso.map_or(0, |v| v.pages),
    )?;
    let entry = interpreter.as_ref().map_or(plan.entry, |i| i.plan.entry);
    let mut auxv = alloc::vec![
        (stack::AT_PHDR, plan.phdr_vaddr),
        (stack::AT_PHENT, 56),
        (stack::AT_PHNUM, plan.phnum),
        (stack::AT_PAGESZ, PAGE),
        (stack::AT_ENTRY, plan.entry),
        (
            stack::AT_BASE,
            if interpreter.is_some() {
                elf::INTERP_BASE
            } else {
                0
            },
        ),
        (stack::AT_SECURE, u64::from(secure)),
    ];
    if vdso.is_some() {
        auxv.push((stack::AT_SYSINFO_EHDR, USER_VDSO_BASE));
    }
    let stack = stack::build_exec(
        USER_STACK_TOP,
        argv,
        envp,
        &auxv,
        random_bytes(),
        ARGUMENT_LIMIT,
        Some(path),
    )?;

    let mut space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let mut copied = 0;
    let mut frames = 0;
    if !eager {
        let source = match snapshot {
            Some(s) => ImageSource::RamSnapshot(s),
            None => ImageSource::Inode(inode),
        };
        space.bind_image(
            0,
            Arc::try_new(Image {
                source,
                plan,
                shared: false,
            })
            .map_err(|_| Errno::ENOMEM)?,
        );
    } else {
        let file = match &snapshot {
            Some(s) => s.bytes(),
            None => &fallback,
        };
        for segment in &plan.segments {
            for page_address in (segment.start..segment.end).step_by(PAGE as usize) {
                let (frame, page) = new_page()?;
                copied += segment.copy_file_bytes(file, page_address, page) as u64;
                map_page(&space, page_address, frame, page_flags(segment.flags))?;
                frames += 1;
            }
        }
    }

    if let Some(image) = interpreter {
        space.bind_image(1, Arc::try_new(image).map_err(|_| Errno::ENOMEM)?);
    }

    if let Some(vdso) = vdso {
        space
            .map_shared_kernel(VirtAddr(USER_VVAR_BASE), vdso.vvar, PageFlags::USER_READ)
            .map_err(|_| Errno::ENOMEM)?;
        for (index, &frame) in vdso.vdso_frames().iter().enumerate() {
            space
                .map_shared_kernel(
                    VirtAddr(USER_VDSO_BASE + index as u64 * PAGE),
                    frame,
                    PageFlags::USER_READ_EXECUTE,
                )
                .map_err(|_| Errno::ENOMEM)?;
        }
    }

    // The bytes end at USER_STACK_TOP. Map the pages that hold them and
    // initial working space. The rest of the stack is populated on demand.
    let stack_bottom = USER_STACK_TOP - USER_STACK_PAGES * PAGE;
    let bytes_start = USER_STACK_TOP - stack.bytes.len() as u64;
    let initial_bottom = (bytes_start & !(PAGE - 1))
        .saturating_sub(STACK_WORKING_PAGES * PAGE)
        .max(stack_bottom);
    for page_address in (initial_bottom..USER_STACK_TOP).step_by(PAGE as usize) {
        let (frame, page) = new_page()?;
        let from = page_address.max(bytes_start);
        let to = (page_address + PAGE).min(USER_STACK_TOP);
        if from < to {
            let source = (from - bytes_start) as usize;
            page[(from - page_address) as usize..(to - page_address) as usize]
                .copy_from_slice(&stack.bytes[source..source + (to - from) as usize]);
            copied += to - from;
        }
        map_page(&space, page_address, frame, PageFlags::USER_READ_WRITE)?;
        frames += 1;
    }
    crate::perf::EXEC_BYTES.add(copied);
    crate::perf::EXEC_FRAMES.add(frames);

    Ok(PreparedImage {
        space,
        map,
        entry,
        stack_pointer: stack.stack_pointer,
        setuid,
    })
}

/// Make `image` the current process's program: its address space replaces
/// the process's previous one (freed here), the FPU and FS base start
/// clean, and the caller enters user mode at the returned
/// `(entry, stack_pointer)`.
pub fn install_current(image: PreparedImage) -> (u64, u64) {
    let task = crate::scheduler::current().expect("exec without a current task");
    let previous = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.task(task).and_then(|task| task.address_space)
    });
    let space = crate::mm::address_space::register_owned_with_map(image.space, image.map);
    // Publish the task's address space and switch CR3 as one non-preemptible
    // operation, just like scheduler dispatch. Migration in the middle can
    // leave the outgoing CPU marked active when we release the previous root.
    let enabled = crate::arch::x86_64::cpu::interrupts_enabled();
    crate::arch::x86_64::cpu::cli();
    crate::scheduler::set_address_space(task, Some(space))
        .expect("current task accepts an address space");
    crate::mm::address_space::activate_if_changed(Some(space))
        .expect("new address space is registered");
    if enabled {
        crate::arch::x86_64::cpu::sti();
    }
    if let Some(previous) = previous {
        // No longer active, and owned by nothing else.
        if let Err(error) = crate::mm::address_space::release(previous) {
            crate::kerror!("exec: cannot free the old address space: {:?}", error);
        }
    }
    unsafe { crate::arch::x86_64::fpu::restore(&crate::task::FpuState::INITIAL) };
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(task) = scheduler.task_mut(task) {
            task.fs_base = 0;
        }
    });
    crate::arch::x86_64::cpu::set_fs_base(0);
    (image.entry, image.stack_pointer)
}
