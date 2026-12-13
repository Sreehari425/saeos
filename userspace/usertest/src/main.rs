//! The QEMU `user-test` init: runs as PID 1 in ring 3 and checks what
//! userspace can do so far. Its exit code is the test verdict (0 = pass);
//! each failed check exits with its own code, so the log says which.
//!
//! `usertest crash` dereferences a null pointer instead: the kernel must
//! kill it with SIGSEGV and survive.

#![no_std]
#![no_main]

extern crate alloc;

#[cfg(feature = "c-runtime-test")]
mod c_runtime;
mod compositor;
mod crypto;
mod gpu_modeset;
mod modeset;
mod process_memory;
mod pty;
mod smp_stress;
mod ssh;
mod storage;
mod tcp_pty;
mod terminal_io;
mod threads;
mod vfio;

use libsaeos::{
    ARCH_GET_FS, ARCH_SET_FS, Args, MAP_FIXED, O_CREAT, O_RDONLY, O_TRUNC, O_WRONLY, PROT_EXEC,
    PROT_READ, PROT_WRITE, TIOCGWINSZ, WNOHANG, arch_prctl, brk, chdir, close, dup2, entry, execve,
    exit, exited_with, fork, getcwd, getpid, getppid, ioctl, killed_by, mmap_anonymous, mprotect,
    munmap, open, read, wait4, write,
};

entry!(main);

fn say(text: &[u8]) {
    write(1, text);
}

fn fail(code: i32, what: &[u8]) -> ! {
    say(b"usertest: FAIL: ");
    say(what);
    say(b"\n");
    exit(code)
}

fn rdtsc() -> u64 {
    let (low, high): (u32, u32);
    unsafe { core::arch::asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (u64::from(high) << 32) | u64::from(low)
}

fn main(args: Args) -> i32 {
    match args.get(1) {
        #[cfg(feature = "c-runtime-test")]
        Some(b"c-runtime") => return c_runtime::run(),
        Some(b"crash") => {
            say(b"usertest: dereferencing null\n");
            let value = unsafe { core::ptr::read_volatile(core::ptr::null::<u8>()) };
            fail(
                10,
                if value == 0 {
                    b"null read returned 0"
                } else {
                    b"null read returned"
                },
            )
        }
        Some(b"tty") => tty(),
        Some(b"pty") => return pty::run(),
        Some(b"exec-snapshot-child") => return process_memory::snapshot_child(),
        Some(b"process-memory") => {
            process_memory::run(&args);
            return 0;
        }
        Some(b"smp-stress") => return smp_stress::run(),
        Some(b"threads") => {
            threads::run();
            return 0;
        }
        Some(b"vfio") => return vfio::run(args.get(2)),
        Some(b"storage-write") => return storage::run_write(args.get(2)),
        Some(b"storage-verify") => return storage::run_verify(args.get(2)),
        Some(b"storage-bench") => return storage::run_bench(args.get(2)),
        Some(b"storage-reclaim") => return storage::run_reclaim(args.get(2)),
        Some(b"ssh-window") => return ssh::run(true),
        Some(b"ssh-relay") => return ssh::run(false),
        Some(b"terminal-io") => return terminal_io::run(),
        Some(b"check-exec-fds") => return terminal_io::check_exec_fds(&args),
        Some(b"shell") => shell(),
        Some(b"sound") => sound(),
        Some(b"fb") => fb(args.get(2), false),
        Some(b"fb-virtio") => fb(Some(b"1024x768"), true),
        Some(b"fb-multi") => fb_multi(args.get(2)),
        Some(b"modeset") => return modeset::run(args.get(2)),
        Some(b"local-backlog") => return compositor::backlog(),
        Some(b"compositor") => return compositor::run(),
        Some(b"compositor-vt") => return compositor::vt(args.get(2).unwrap()),
        Some(b"compositor-client") => return compositor::client(args.get(2).unwrap()),
        Some(b"gpu-topology") => return gpu_modeset::topology(),
        Some(b"gpu-modeset") => return gpu_modeset::run(args.get(2)),
        Some(b"account-devices") => return account_devices(args.get(2) == Some(b"allowed")),
        Some(b"login-refresh") => return login_refresh(),
        Some(b"console-renew") => return console_renew(),
        Some(b"foreground") => foreground(args.get(2)),
        Some(b"net") => networking(args.get(2)),
        Some(b"crypto") => return crypto::run(args.get(2) == Some(b"off")),
        Some(b"rng") => {
            entropy_device(true, true);
            exit(0)
        }
        Some(b"tcp") => tcp_networking(args),
        Some(b"ud") => {
            say(b"usertest: executing ud2\n");
            unsafe { core::arch::asm!("ud2", options(nomem, nostack)) };
            fail(11, b"ud2 did not fault")
        }
        _ => {}
    }

    say(b"usertest: hello from ring 3\n");
    if getpid() != 1 {
        fail(2, b"init is not pid 1");
    }
    if args.count() != 1 || args.get(0).is_none() {
        fail(3, b"argv");
    }
    // A bad fd and a kernel pointer are errors, not crashes.
    if write(99, b"x") != -9 {
        fail(4, b"write to a bad fd is not EBADF");
    }
    let kernel_pointer =
        unsafe { core::slice::from_raw_parts(0xffff_ffff_8000_0000usize as *const u8, 4) };
    if write(1, kernel_pointer) != -14 {
        fail(5, b"write from a kernel address is not EFAULT");
    }
    // Files through the syscall layer.
    let fd = open(b"/etc/hello\0", 0);
    if fd < 0 {
        fail(6, b"open /etc/hello");
    }
    let mut buffer = [0u8; 64];
    let count = read(fd as u32, &mut buffer);
    if count <= 0 || !buffer.starts_with(b"Hello from the SaeOS initramfs!") {
        fail(7, b"read /etc/hello");
    }
    if close(fd as u32) != 0 {
        fail(8, b"close");
    }
    memory();
    thread_pointer();
    floating_point();
    threads::run();
    processes();
    process_memory::run(&args);
    library();
    say(b"usertest: PASS\n");
    0
}

fn foreground(action: Option<&[u8]>) -> ! {
    use libsaeos::{process, time, tty};

    let group = process::getpgid(0).expect("foreground group");
    if group != process::id() as i32
        || tty::foreground_group(0) != Ok(group)
        || process::getsid(0) == Ok(group)
    {
        fail(
            143,
            b"command must lead the foreground group in its shell's session",
        );
    }
    if action == Some(b"wait") {
        let child = spawn(|| {
            if process::getpgid(0) != Ok(group) || tty::foreground_group(0) != Ok(group) {
                fail(143, b"fork did not preserve foreground membership");
            }
            say(b"foreground ready\n");
            time::sleep(30 * time::NANOS_PER_SECOND);
            0
        });
        wait_for(child, 144);
        fail(144, b"foreground wait completed without SIGINT");
    }
    say(b"foreground ready\n");
    match action {
        Some(b"sleep" | b"tty1-sleep") => {
            if action == Some(b"tty1-sleep") {
                libsaeos::fs::write("tty1-ready", b"ready\n").expect("signal tty1 sleep readiness");
            }
            let error = process::exec_inherit("/bin/sleep", &["sleep", "30"]);
            libsaeos::eprintln!("usertest: exec sleep ({error})");
        }
        Some(b"spin") => loop {
            core::hint::spin_loop();
        },
        Some(b"read") => {
            read(0, &mut [0; 16]);
        }
        Some(b"pty-peer") => {
            let mut input = [0; 10];
            if read(0, &mut input) != 10 || &input != b"peer-data\n" {
                fail(145, b"PTY peer input");
            }
            say(b"peer read OK\n");
            exit(0)
        }
        _ => {}
    }
    fail(144, b"foreground command completed without SIGINT");
}

fn account_devices(allowed: bool) -> i32 {
    use libsaeos::{Errno, fs, process, raw};

    if process::uid() == 0
        || process::uid() != process::effective_uid()
        || process::gid() != process::effective_gid()
    {
        fail(130, b"expected a non-root console account");
    }
    if open(b"/dev/console\0", O_RDONLY) != -i64::from(Errno::EACCES.0) {
        fail(131, b"opening the console by path");
    }
    for path in ["/dev/fb0", "/dev/dsp"] {
        let mut name = path.as_bytes().to_vec();
        name.push(0);
        let fd = raw::open(&name, raw::O_RDWR);
        let stat = fs::metadata(path).expect("device metadata");
        if stat.uid != 0 || stat.mode != 0o660 {
            fail(132, b"device owner or mode");
        }
        if allowed {
            if fd < 0 {
                fail(133, b"opening a device as a group member");
            }
            let mut metadata = [0; 144];
            let result = unsafe {
                raw::syscall3(raw::nr::FSTAT, fd as u64, metadata.as_mut_ptr() as u64, 0)
            };
            if result != 0 || metadata[32..36] != stat.gid.to_le_bytes() {
                fail(134, b"opened device group");
            }
            close(fd as u32);
        } else if fd != -i64::from(Errno::EACCES.0) {
            fail(135, b"opening a device without group membership");
        }
    }
    if process::exec("/etc/hello", &["hello"], &[]) != Errno::EACCES {
        fail(136, b"execute permission");
    }
    say(b"usertest: account devices PASS\n");
    0
}

fn login_refresh() -> i32 {
    use libsaeos::{fs, process};

    // This fixture runs as PID 1 so it can change /etc/group between sessions.
    let run_login = || {
        let pid = spawn(|| {
            let error = process::exec_inherit("/bin/login", &["login", "--autologin"]);
            libsaeos::eprintln!("usertest: could not exec login ({error})");
            137
        });
        if exited_with(wait_for(pid, 138)) != Some(0) {
            fail(138, b"console login did not exit cleanly");
        }
    };
    run_login();
    let groups = fs::read_to_string("/etc/group").expect("read fixture groups");
    let groups = groups.replace("video:!:44:sae", "video:!:44:");
    if fs::write("/etc/group", groups.as_bytes()).is_err() {
        fail(139, b"update fixture groups");
    }
    run_login();
    say(b"usertest: login refresh PASS\n");
    0
}

fn console_renew() -> i32 {
    use libsaeos::{Errno, io::File, session, time, tty};

    let console = File::open_read_write("/dev/console").expect("open fresh console");
    let reader = spawn(|| {
        // The parent renews while this child is blocked on the inherited fd.
        let revoked = -i64::from(Errno::EIO.0);
        if read(0, &mut [0; 1]) != revoked
            || write(1, b"stale output\n") != revoked
            || tty::Termios::get(0).err() != Some(Errno::EIO)
        {
            return 140;
        }
        0
    });
    time::sleep(100 * time::NANOS_PER_MILLISECOND);
    tty::renew_console(console.fd()).expect("renew console as PID 1");
    session::install_stdio(console.fd()).expect("install renewed console");
    if exited_with(wait_for(reader, 141)) != Some(0) {
        fail(142, b"retired console descriptors remained usable");
    }
    say(b"usertest: console renewal PASS\n");
    0
}

fn mxcsr() -> u32 {
    let mut value = 0u32;
    unsafe { core::arch::asm!("stmxcsr [{}]", in(reg) &raw mut value, options(nostack)) };
    value
}

fn set_mxcsr(value: u32) {
    unsafe { core::arch::asm!("ldmxcsr [{}]", in(reg) &value, options(nostack)) };
}

/// One step of a computation whose result depends on every bit of the
/// previous value and on the rounding mode.
fn step(x: f64) -> f64 {
    core::hint::black_box(x * 1.000_000_119 + 0.333_333_333_333_3) / 1.000_000_071
}

/// Hardware floating point (SSE, from the SaeOS target) must survive
/// preemption: the kernel saves this process's registers and MXCSR when it
/// switches away and restores them when it comes back. Kernel tasks run
/// with a clean FPU state, so a missing save or restore changes the result.
fn floating_point() {
    // Runtime-dispatched userspace libraries must stick to registers the
    // scheduler saves, even when the CPU itself advertises AVX.
    if core::arch::x86_64::__cpuid(1).ecx & (1 << 27) != 0 {
        fail(24, b"OSXSAVE advertised with FXSAVE-only context switching");
    }
    // Round toward zero: MXCSR is per-process state too.
    let rounding = 0x1f80 | (3 << 13);
    set_mxcsr(rounding);
    // The reference result, computed without waiting.
    const STEPS: u32 = 2_000;
    let mut expected = 1.0f64;
    for _ in 0..STEPS {
        expected = step(expected);
    }
    // The same computation, spread over long enough for many timer
    // preemptions to land in the middle of it.
    let mut value = 1.0f64;
    let start = rdtsc();
    for _ in 0..STEPS {
        value = step(value);
        let pause = rdtsc();
        while rdtsc().wrapping_sub(pause) < 200_000 {
            core::hint::spin_loop();
        }
    }
    if rdtsc().wrapping_sub(start) < 300_000_000 {
        fail(20, b"floating-point spin too short to be preempted");
    }
    if value.to_bits() != expected.to_bits() {
        fail(21, b"f64 result changed across preemption");
    }
    // The low six bits are sticky exception flags (inexact divisions set
    // the precision flag); the control bits must be exactly ours.
    if mxcsr() & !0x3f != rounding {
        fail(22, b"MXCSR rounding mode lost across preemption");
    }
    // And MXCSR really drives the arithmetic (it would not in a soft-float
    // build): rounding down and up give different results for any inexact
    // division.
    // Set the mode and divide in one asm block: LLVM assumes the default
    // FP environment, so ordinary Rust divisions may be moved (or merged)
    // across an MXCSR write.
    let third = |mode: u32| {
        let control = 0x1f80u32 | (mode << 13);
        let mut value = 1.0f64;
        unsafe {
            core::arch::asm!(
                "ldmxcsr [{control}]",
                "divsd {value}, {divisor}",
                control = in(reg) &control,
                value = inout(xmm_reg) value,
                divisor = in(xmm_reg) 3.0f64,
                options(nostack),
            );
        }
        value
    };
    let (down, up) = (third(1), third(2));
    if down.to_bits() == up.to_bits() {
        fail(23, b"MXCSR rounding mode has no effect (soft-float build?)");
    }
    set_mxcsr(0x1f80);
}

const PAGE: u64 = 4096;
const ENOMEM: i64 = -12;
const EACCES: i64 = -13;

/// Write a recognisable byte to every page of `start..start + length`,
/// then check it reads back.
fn touch(start: u64, length: u64, seed: u8) -> bool {
    let pages = length.div_ceil(PAGE);
    for page in 0..pages {
        let byte = (start + page * PAGE) as *mut u8;
        let value = seed.wrapping_add(page as u8);
        unsafe {
            byte.write_volatile(value);
            byte.add((PAGE - 1) as usize).write_volatile(value ^ 0xff);
        }
    }
    (0..pages).all(|page| {
        let byte = (start + page * PAGE) as *const u8;
        let value = seed.wrapping_add(page as u8);
        unsafe {
            byte.read_volatile() == value
                && byte.add((PAGE - 1) as usize).read_volatile() == value ^ 0xff
        }
    })
}

fn memory() {
    // The heap: grow, use, shrink.
    let start = brk(0);
    if start == 0 || !start.is_multiple_of(PAGE) {
        fail(30, b"brk(0)");
    }
    let wanted = start + 3 * PAGE + 5;
    if brk(wanted) != wanted {
        fail(31, b"brk grow");
    }
    if !touch(start, 3 * PAGE + 6, 0x30) {
        fail(32, b"heap memory");
    }
    if brk(start) != start || brk(0) != start {
        fail(33, b"brk shrink");
    }
    // 1 MiB anonymous memory: every page zeroed, writable, then gone.
    let length = 1 << 20;
    let address = mmap_anonymous(0, length, PROT_READ | PROT_WRITE, 0);
    if address <= 0 || !(address as u64).is_multiple_of(PAGE) {
        fail(34, b"mmap 1 MiB");
    }
    let address = address as u64;
    let zeroed = (0..length / PAGE)
        .all(|page| unsafe { ((address + page * PAGE) as *const u8).read_volatile() == 0 });
    if !zeroed {
        fail(35, b"mmap memory not zeroed");
    }
    if !touch(address, length, 0x40) {
        fail(36, b"mmap memory");
    }
    if munmap(address, length) != 0 {
        fail(37, b"munmap");
    }
    // mprotect on the hole proves the mapping is gone.
    if mprotect(address, PAGE, PROT_READ) != ENOMEM {
        fail(38, b"munmapped range still mapped");
    }
    // MAP_FIXED lands exactly there; protections change; W+X is refused.
    let fixed = 0x2000_0000;
    if mmap_anonymous(fixed, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_FIXED) != fixed as i64 {
        fail(39, b"MAP_FIXED");
    }
    if !touch(fixed, 2 * PAGE, 0x50) || mprotect(fixed, PAGE, PROT_READ) != 0 {
        fail(40, b"mprotect");
    }
    let readable = unsafe { (fixed as *const u8).read_volatile() } == 0x50;
    if !readable {
        fail(41, b"read-only page lost its contents");
    }
    if mmap_anonymous(0, PAGE, PROT_WRITE | PROT_EXEC, 0) != EACCES
        || mprotect(fixed, PAGE, PROT_WRITE | PROT_EXEC) != EACCES
    {
        fail(42, b"W+X was allowed");
    }
    if mmap_anonymous(0, PAGE, 0, 0) <= 0 {
        fail(43, b"PROT_NONE mapping");
    }
    if munmap(fixed, 2 * PAGE) != 0 {
        fail(44, b"munmap fixed");
    }
}

#[repr(C, align(64))]
struct ThreadBlock {
    this: u64,
    value: u64,
}

static mut THREAD: ThreadBlock = ThreadBlock {
    this: 0,
    value: 0x5ae0_7155,
};

fn fs_word(offset: u64) -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {}, fs:[{}]", out(reg) value, in(reg) offset, options(nostack, readonly));
    }
    value
}

/// The thread pointer (FS base) is per-task state: set it like a libc's
/// TLS setup does, then check `%fs`-relative loads stay right while the
/// kernel switches to tasks with a different (zero) FS base and back.
fn thread_pointer() {
    // libsaeos's own TLS (errno) is put back at the end.
    let mut runtime_tls = 0u64;
    arch_prctl(ARCH_GET_FS, &raw mut runtime_tls as u64);
    let block = &raw mut THREAD;
    unsafe { (*block).this = block as u64 };
    if arch_prctl(ARCH_SET_FS, block as u64) != 0 {
        fail(50, b"ARCH_SET_FS");
    }
    let mut reported = 0u64;
    if arch_prctl(ARCH_GET_FS, &raw mut reported as u64) != 0 || reported != block as u64 {
        fail(51, b"ARCH_GET_FS");
    }
    if arch_prctl(ARCH_SET_FS, 0xffff_8000_0000_0000) != -1 {
        fail(52, b"kernel FS base was not EPERM");
    }
    let start = rdtsc();
    while rdtsc().wrapping_sub(start) < 200_000_000 {
        if fs_word(0) != block as u64 || fs_word(8) != 0x5ae0_7155 {
            fail(53, b"FS base lost across a context switch");
        }
    }
    arch_prctl(ARCH_SET_FS, runtime_tls);
    if runtime_tls == 0 || fs_word(0) != runtime_tls {
        fail(54, b"libsaeos set no thread pointer (TLS)");
    }
}

/// Spin for about `cycles` TSC cycles (no sleep syscall yet).
fn spin(cycles: u64) {
    let start = rdtsc();
    while rdtsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

/// wait4 for `pid`; the status word, or fail with `code`.
fn wait_for(pid: i64, code: i32) -> i32 {
    let mut status = 0;
    if wait4(pid, &mut status, 0) != pid {
        fail(code, b"wait4");
    }
    status
}

/// Fork, run `child` in the child (its return value is the exit code),
/// and return the child's pid in the parent.
fn spawn(child: impl FnOnce() -> i32) -> i64 {
    match fork() {
        0 => exit(child()),
        pid if pid > 1 => pid,
        _ => fail(60, b"fork"),
    }
}

/// Written by both sides after fork: copy-on-write keeps them apart.
static mut SHARED: [u64; 512] = [0xa; 512];
/// Filled by a read() in the child: the kernel's copy_to_user must copy
/// this page too rather than write into the parent's.
static mut READ_BUFFER: [u8; 4096] = [0; 4096];

fn free_memory_kb() -> u64 {
    let fd = open(b"/proc/meminfo\0", O_RDONLY);
    let mut text = [0u8; 128];
    let count = read(fd as u32, &mut text).max(0) as usize;
    close(fd as u32);
    // "MemTotal: N kB\nMemFree:  N kB\n": the second number.
    let mut numbers = text[..count]
        .split(|byte| !byte.is_ascii_digit())
        .filter(|digits| !digits.is_empty());
    numbers.nth(1).map_or(0, |digits| {
        digits
            .iter()
            .fold(0, |value, digit| value * 10 + u64::from(digit - b'0'))
    })
}

/// Free memory once exited children's kernel stacks are reaped.
fn settled_free_memory() -> u64 {
    let mut previous = u64::MAX;
    for _ in 0..200 {
        let free = free_memory_kb();
        if free == previous {
            return free;
        }
        previous = free;
        spin(20_000_000);
    }
    previous
}

fn processes() {
    let shared = &raw mut SHARED;
    // fork, getppid, and copy-on-write from both user code and the kernel.
    let child = spawn(|| {
        if getppid() != 1 || getpid() <= 1 {
            return 1;
        }
        unsafe { (*shared)[7] = 0xb };
        if unsafe { (*shared)[7] } != 0xb {
            return 2;
        }
        let fd = open(b"/etc/hello\0", O_RDONLY);
        let buffer =
            unsafe { core::slice::from_raw_parts_mut((&raw mut READ_BUFFER).cast::<u8>(), 4096) };
        if read(fd as u32, buffer) <= 0 || !buffer.starts_with(b"Hello") {
            return 3;
        }
        0
    });
    let status = wait_for(child, 61);
    if exited_with(status) != Some(0) {
        fail(62, b"forked child failed its checks");
    }
    let read_buffer = (&raw const READ_BUFFER).cast::<u8>();
    if unsafe { (*shared)[7] } != 0xa || unsafe { read_buffer.read_volatile() } != 0 {
        fail(63, b"the child's writes reached the parent (copy-on-write)");
    }
    unsafe { (*shared)[7] = 0xc };
    if unsafe { (*shared)[7] } != 0xc {
        fail(64, b"parent cannot write after the child exited");
    }

    // DF (the direction flag) is user state: a backwards copy sets it, and
    // interrupts and faults may arrive meanwhile. The kernel must clear it
    // for itself (its memcpy would run backwards) and give it back. The
    // child spins with DF set, so timer interrupts land, and writes a
    // copy-on-write page, so a page fault does too.
    let page = mmap_anonymous(0, PAGE, PROT_READ | PROT_WRITE, 0);
    if page < 0 {
        fail(121, b"mmap for the direction-flag test");
    }
    let page = page as *mut u8;
    unsafe { page.write_volatile(1) };
    let child = spawn(|| {
        let flags: u64;
        unsafe {
            core::arch::asm!(
                "std",
                "mov byte ptr [{page}], 2",
                "2:",
                "dec {count}",
                "jnz 2b",
                // Step over the red zone before pushing.
                "sub rsp, 128",
                "pushfq",
                "pop {flags}",
                "add rsp, 128",
                "cld",
                page = in(reg) page,
                count = inout(reg) 20_000_000u64 => _,
                flags = out(reg) flags,
            );
        }
        // DF still set after the interrupts and the fault, and the write
        // went to this process's copy.
        if flags & (1 << 10) == 0 || unsafe { page.read_volatile() } != 2 {
            return 1;
        }
        0
    });
    if exited_with(wait_for(child, 122)) != Some(0) {
        fail(123, b"direction flag across interrupts and faults");
    }
    if unsafe { page.read_volatile() } != 1 {
        fail(124, b"the child's copy-on-write write reached the parent");
    }
    say(b"usertest: direction flag kept across interrupts\n");

    // fork + execve: the child becomes /bin/hello and exits 0.
    let child = spawn(|| {
        execve(b"/bin/hello\0", &[b"hello\0"], &[b"FROM=usertest\0"]);
        70
    });
    if exited_with(wait_for(child, 65)) != Some(0) {
        fail(66, b"exec of /bin/hello");
    }
    // A failed execve returns, leaving the caller as it was.
    if execve(b"/no/such/program\0", &[], &[]) != -2 {
        fail(67, b"execve of a missing file is not ENOENT");
    }

    // wait4(-1) gets whichever child exits first; WNOHANG does not block.
    let slow = spawn(|| {
        spin(300_000_000);
        1
    });
    let mut status = 0;
    if wait4(-1, &mut status, WNOHANG) != 0 {
        fail(68, b"WNOHANG returned a running child");
    }
    let fast = spawn(|| 2);
    if wait4(-1, &mut status, 0) != fast || exited_with(status) != Some(2) {
        fail(69, b"wait4(-1) did not return the first child to exit");
    }
    if wait4(-1, &mut status, 0) != slow || exited_with(status) != Some(1) {
        fail(70, b"wait4(-1) second child");
    }
    if wait4(-1, &mut status, 0) != -10 {
        fail(71, b"wait4 without children is not ECHILD");
    }

    // A child that faults is killed; the parent sees the signal.
    let crasher = spawn(|| unsafe { core::ptr::read_volatile(core::ptr::null::<i32>()) });
    if killed_by(wait_for(crasher, 72)) != Some(11) {
        fail(73, b"faulting child not killed by SIGSEGV");
    }

    // Orphans are reparented to init (this process) and collected here.
    let parent = spawn(|| {
        spawn(|| {
            spin(100_000_000);
            5
        });
        3
    });
    if exited_with(wait_for(parent, 74)) != Some(3) {
        fail(75, b"orphan's parent");
    }
    let orphan = wait4(-1, &mut status, 0);
    if orphan <= 1 || exited_with(status) != Some(5) {
        fail(76, b"the orphan was not reparented to init");
    }

    // Current directory and relative paths.
    let mut cwd = [0u8; 64];
    if chdir(b"/etc\0") != 0 || getcwd(&mut cwd) != 5 || &cwd[..5] != b"/etc\0" {
        fail(77, b"chdir /etc");
    }
    let fd = open(b"hello\0", O_RDONLY);
    if fd < 0 || close(fd as u32) != 0 {
        fail(78, b"relative open");
    }
    if chdir(b"..\0") != 0 || getcwd(&mut cwd) != 2 || &cwd[..2] != b"/\0" {
        fail(79, b"chdir ..");
    }

    // dup2 redirects a child's stdout into a file.
    let child = spawn(|| {
        let fd = open(b"/redirect.txt\0", O_WRONLY | O_CREAT | O_TRUNC);
        if fd < 0 || dup2(fd as u32, 1) != 1 {
            return 1;
        }
        write(1, b"redirected\n");
        0
    });
    if exited_with(wait_for(child, 80)) != Some(0) {
        fail(81, b"dup2 child");
    }
    let fd = open(b"/redirect.txt\0", O_RDONLY);
    let mut text = [0u8; 32];
    if read(fd as u32, &mut text) != 11 || &text[..11] != b"redirected\n" {
        fail(82, b"output was not redirected");
    }
    close(fd as u32);

    // fork/exit loops (with copy-on-write copies) give every frame back.
    let cycle = || {
        let child = spawn(|| {
            unsafe { (*shared)[100] = 1 };
            0
        });
        wait_for(child, 83);
    };
    (0..5).for_each(|_| cycle());
    let before = settled_free_memory();
    (0..30).for_each(|_| cycle());
    let after = settled_free_memory();
    if before != after {
        fail(84, b"fork/exit leaked memory");
    }
}

/// `usertest tty`: read typed lines from the console (fd 0), as edited by
/// the kernel's line discipline. The test types "hello tty", Enter,
/// "abx", Backspace, "c", Enter, then Ctrl-D, on the keyboard or serial.
fn tty() -> ! {
    say(b"usertest: tty ready\n");
    let mut line = [0u8; 128];
    let mut reads = |expected: &[u8]| {
        let count = read(0, &mut line);
        count >= 0 && &line[..count as usize] == expected
    };
    if !reads(b"hello tty\n") {
        fail(90, b"first line");
    }
    if !reads(b"abc\n") {
        fail(91, b"edited line (backspace)");
    }
    if !reads(b"") {
        fail(92, b"Ctrl-D is not end of file");
    }
    let mut size = [0u16; 4];
    if ioctl(0, TIOCGWINSZ, size.as_mut_ptr() as u64) != 0 || size[0] == 0 || size[1] == 0 {
        fail(93, b"TIOCGWINSZ on the console");
    }
    let fd = open(b"/etc/hello\0", O_RDONLY);
    if ioctl(fd as u32, TIOCGWINSZ, size.as_mut_ptr() as u64) != -25 {
        fail(94, b"a regular file is a terminal");
    }
    say(b"usertest: tty PASS\n");
    exit(0)
}

// ---------------------------------------------------------------------------
// libsaeos: the Rust-facing library and its C interface.

use libsaeos::prelude::*;
use libsaeos::{env, fs, process};

unsafe extern "C" {
    fn malloc(size: usize) -> *mut u8;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn realloc(block: *mut u8, size: usize) -> *mut u8;
    fn free(block: *mut u8);
    fn strlen(text: *const core::ffi::c_char) -> usize;
    fn strcmp(left: *const core::ffi::c_char, right: *const core::ffi::c_char) -> i32;
    fn getenv(name: *const core::ffi::c_char) -> *const core::ffi::c_char;
    fn memcmp(
        left: *const core::ffi::c_void,
        right: *const core::ffi::c_void,
        length: usize,
    ) -> i32;
    #[link_name = "open"]
    fn c_open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn __errno_location() -> *mut i32;
}

fn library() {
    // The allocator: many small blocks, growth, a large (mmap'd) block.
    let mut numbers: Vec<u64> = Vec::new();
    for value in 0..100_000u64 {
        numbers.push(value * 3);
    }
    if numbers.iter().sum::<u64>() != 3 * (99_999 * 100_000 / 2) {
        fail(100, b"Vec contents");
    }
    let words: Vec<String> = (0..2000).map(|index| format!("word-{index}")).collect();
    if words[1234] != "word-1234" || words.concat().len() < 2000 * 6 {
        fail(101, b"String formatting");
    }
    drop(words);
    let large = vec![0xa5u8; 1 << 20];
    if large.iter().any(|&byte| byte != 0xa5) {
        fail(102, b"large allocation");
    }
    drop(large);
    let boxed = Box::new([7u64; 512]);
    if boxed.iter().sum::<u64>() != 7 * 512 {
        fail(103, b"Box");
    }

    // Files and directories.
    if fs::write("/libsaeos.txt", b"line one\nline two\n").is_err() {
        fail(104, b"fs::write");
    }
    if fs::read_to_string("/libsaeos.txt").as_deref() != Ok("line one\nline two\n") {
        fail(105, b"fs::read_to_string");
    }
    let entries = fs::read_dir("/etc").unwrap_or_default();
    if !entries
        .iter()
        .any(|entry| entry.name == "hello" && entry.file_type == fs::FileType::File)
    {
        fail(106, b"read_dir /etc");
    }
    if fs::metadata("/libsaeos.txt").map(|metadata| metadata.size) != Ok(18)
        || fs::metadata("/etc").map(|metadata| metadata.file_type) != Ok(fs::FileType::Directory)
    {
        fail(107, b"metadata");
    }
    if fs::read_to_string("/no/such/file") != Err(Errno::ENOENT) {
        fail(108, b"missing file is not ENOENT");
    }
    if fs::remove_file("/libsaeos.txt").is_err() || fs::metadata("/libsaeos.txt").is_ok() {
        fail(109, b"remove_file");
    }

    // Arguments and environment (init gets HOME, PATH, TERM).
    if env::args().next().is_none()
        || env::var("PATH") != Some("/bin:/sbin")
        || env::var("NOPE").is_some()
    {
        fail(110, b"env");
    }

    // A child runs a closure-like task through fork + exec + wait.
    match process::fork() {
        Ok(process::Fork::Child) => {
            let error = process::exec_inherit("/bin/hello", &["hello"]);
            eprintln!("exec failed: {error}");
            process::exit(9);
        }
        Ok(process::Fork::Parent(pid)) => {
            if process::wait(Some(pid)).map(|(_, status)| status.success()) != Ok(true) {
                fail(111, b"process::wait");
            }
        }
        Err(_) => fail(112, b"process::fork"),
    }
    if process::current_dir().as_deref() != Ok("/") {
        fail(113, b"current_dir");
    }

    // The C interface: malloc family, strings, getenv, errno (in TLS).
    unsafe {
        let block = malloc(100);
        if block.is_null() || !(block as usize).is_multiple_of(16) {
            fail(114, b"malloc");
        }
        core::ptr::write_bytes(block, 0x42, 100);
        let grown = realloc(block, 100_000);
        if grown.is_null() || *grown.add(99) != 0x42 {
            fail(115, b"realloc kept the contents");
        }
        free(grown);
        let zeroed = calloc(1000, 8);
        if zeroed.is_null() || (0..8000).any(|index| *zeroed.add(index) != 0) {
            fail(116, b"calloc");
        }
        free(zeroed);
        free(core::ptr::null_mut());
        let hello = c"hello";
        if strlen(hello.as_ptr()) != 5 || strcmp(hello.as_ptr(), c"help".as_ptr()) >= 0 {
            fail(117, b"strlen/strcmp");
        }
        if memcmp(b"abc".as_ptr().cast(), b"abd".as_ptr().cast(), 3) >= 0 {
            fail(118, b"memcmp");
        }
        let path = getenv(c"PATH".as_ptr());
        if path.is_null()
            || strcmp(path, c"/bin:/sbin".as_ptr()) != 0
            || !getenv(c"NOPE".as_ptr()).is_null()
        {
            fail(119, b"getenv");
        }
        *__errno_location() = 0;
        if c_open(c"/no/such/file".as_ptr(), 0, 0) != -1 || *__errno_location() != 2 {
            fail(120, b"open/errno");
        }
    }
    println!(
        "usertest: libsaeos {} numbers, {} directory entries in /etc",
        numbers.len(),
        entries.len()
    );
}

/// `usertest shell`: run the shell on a script with its stdout in a file,
/// and compare that with the expected transcript.
fn shell() -> ! {
    let output = "/shell-output.txt";
    match process::fork() {
        Ok(process::Fork::Child) => {
            let file = match libsaeos::io::File::create(output) {
                Ok(file) => file,
                Err(_) => process::exit(90),
            };
            dup2(file.fd(), 1);
            drop(file);
            let error = process::exec_inherit("/bin/sh", &["sh", "/test/script.sh"]);
            eprintln!("usertest: exec /bin/sh: {error}");
            process::exit(91)
        }
        Ok(process::Fork::Parent(pid)) => {
            let status = process::wait(Some(pid)).map(|(_, status)| status);
            let actual = fs::read_to_string(output).unwrap_or_default();
            let expected = fs::read_to_string("/test/script.expected").unwrap_or_default();
            if status.map(|status| status.code()) != Ok(Some(0)) || actual != expected {
                println!("usertest: shell status {:?}", status.map(|status| status.0));
                println!("--- expected\n{expected}--- actual\n{actual}---");
                fail(95, b"shell script output differs");
            }
            // `sh -c`, and the exit status of the last command.
            let status = match process::fork() {
                Ok(process::Fork::Child) => {
                    let error = process::exec_inherit("/bin/sh", &["sh", "-c", "true; exit 7"]);
                    eprintln!("usertest: exec /bin/sh: {error}");
                    process::exit(91)
                }
                Ok(process::Fork::Parent(pid)) => {
                    process::wait(Some(pid)).map(|(_, status)| status.code())
                }
                Err(error) => Err(error),
            };
            if status != Ok(Some(7)) {
                fail(97, b"sh -c exit status");
            }
            println!("usertest: shell PASS ({} lines)", actual.lines().count());
            exit(0)
        }
        Err(_) => fail(96, b"fork"),
    }
}

/// A sine table for the tones: one cycle, in 16-bit samples (computed
/// with a Taylor series: `core` has no `sin`).
fn sine_table() -> [i16; 256] {
    let mut table = [0i16; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        // x in [-pi, pi): the series converges well there.
        let x = (index as f64 / 256.0) * 2.0 * core::f64::consts::PI - core::f64::consts::PI;
        let mut term = x;
        let mut sum = x;
        for n in 1..12 {
            term *= -x * x / ((2 * n) as f64 * (2 * n + 1) as f64);
            sum += term;
        }
        // sin(x - pi) = -sin(x): shift back to a cycle starting at 0.
        *entry = (-sum * 12_000.0) as i16;
    }
    table
}

/// `milliseconds` of a `frequency` Hz tone at `rate`, as the card format
/// `format` (`AFMT_U8` or `AFMT_S16_LE`) with `channels` channels.
fn tone(frequency: u32, rate: u32, channels: u32, format: i32, milliseconds: u32) -> Vec<u8> {
    let table = sine_table();
    let frames = (rate as u64 * u64::from(milliseconds) / 1000) as usize;
    let mut samples = Vec::with_capacity(frames * channels as usize * 2);
    // Phase in 1/2^32 of a cycle, so the frequency is exact on average.
    let step = ((u64::from(frequency) << 32) / u64::from(rate)) as u32;
    let mut phase = 0u32;
    for _ in 0..frames {
        let value = table[(phase >> 24) as usize];
        phase = phase.wrapping_add(step);
        for _ in 0..channels {
            if format == libsaeos::sound::AFMT_U8 {
                samples.push(((value >> 8) + 128) as u8);
            } else {
                samples.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    samples
}

/// `usertest sound`: tones on /dev/dsp for the host to check in QEMU's
/// WAV capture (`scripts/check-wav.py`): 440 Hz (48 kHz stereo 16-bit,
/// 1 s), a pause long enough for the card to run dry, the same tone's next
/// 0.5 s (playback restarts after the underrun, in phase), 1000 Hz (22050
/// Hz mono 8-bit, 0.5 s), 880 and 550 Hz (8 kHz, 0.15 s each, below the
/// start threshold), then `play /test/tone.wav` (660 Hz). Also: the ioctls'
/// answers and errors, one opener at a time, and the clocks.
fn sound() -> ! {
    use libsaeos::sound::{AFMT_S16_LE, AFMT_U8, Dsp};
    use libsaeos::time;
    const SNDCTL_DSP_SETFMT: u64 = 0xc004_5005;

    let mut dsp = match Dsp::open() {
        Ok(dsp) => dsp,
        Err(_) => fail(130, b"open /dev/dsp"),
    };
    if Dsp::open().map(|_| ()) != Err(Errno::EBUSY) {
        fail(131, b"a second open of /dev/dsp is not EBUSY");
    }
    let mut query = 0i32;
    if ioctl(dsp.fd(), SNDCTL_DSP_SETFMT, &raw mut query as u64) != 0 || query != AFMT_S16_LE {
        fail(132, b"the default format is not S16_LE");
    }
    if dsp.set_format(0x1000) != Ok(AFMT_S16_LE)
        || dsp.set_channels(0) != Err(Errno::EINVAL)
        || dsp.set_rate(0) != Err(Errno::EINVAL)
        || ioctl(dsp.fd(), 0x5413, 0) != -25
    {
        fail(133, b"sound ioctl errors");
    }
    if dsp.set_rate(48_000) != Ok(48_000) || dsp.set_channels(2) != Ok(2) {
        fail(134, b"48 kHz stereo");
    }

    // 1.5 s of 440 Hz, written in two parts with a pause between: the
    // card runs dry and restarts, and the second part must continue the
    // first without a phase jump. One second is 93.75 periods, so a partial
    // period waits through the pause (moved to period 0 for the restart).
    // The first part goes in odd-sized writes, so frames and periods split.
    let whole = tone(440, 48_000, 2, AFMT_S16_LE, 1500);
    let (first, second) = whole.split_at(192_000);
    for chunk in first.chunks(3001) {
        if dsp.write_all(chunk).is_err() {
            fail(135, b"write /dev/dsp");
        }
    }
    // What is queued but not heard: some, and no more than the ring holds
    // (32 periods of 2 KiB, here in the same 16-bit stereo format).
    let delay = dsp.delay().unwrap_or(0);
    if delay == 0 || delay > 32 * 2048 {
        println!("usertest: GETODELAY {delay}");
        fail(145, b"SNDCTL_DSP_GETODELAY while playing");
    }
    // No sync: the card plays the queue dry and stops (an underrun).
    let before = time::now();
    time::sleep(600 * time::NANOS_PER_MILLISECOND);
    let slept = time::now() - before;
    if slept < 600 * time::NANOS_PER_MILLISECOND {
        fail(136, b"nanosleep returned early");
    }
    if dsp.write_all(second).is_err() || dsp.sync().is_err() {
        fail(137, b"restart after an underrun");
    }
    if dsp.delay() != Ok(0) {
        fail(146, b"SNDCTL_DSP_GETODELAY is not 0 after a sync");
    }

    // 1000 Hz, 22050 Hz mono 8-bit: a wrong rate shows as a wrong pitch.
    if dsp.set_format(AFMT_U8) != Ok(AFMT_U8)
        || dsp.set_channels(1) != Ok(1)
        || dsp.set_rate(22_050) != Ok(22_050)
    {
        fail(138, b"22050 Hz mono 8-bit");
    }
    if dsp.write_all(&tone(1000, 22_050, 1, AFMT_U8, 500)).is_err() || dsp.sync().is_err() {
        fail(139, b"write 8-bit mono");
    }
    let report = fs::read_to_string("/proc/sound").unwrap_or_default();
    // Any card (AC'97 or HD Audio); the rate is the one asked for, however
    // the card plays it.
    if !report.starts_with("card: ")
        || !report.contains("rate: 22050 Hz")
        || report.contains("underruns: 0\n")
        || !report.contains("stalls: 0\n")
    {
        println!("{report}");
        fail(140, b"/proc/sound (expected an underrun, no stalls)");
    }

    // Sounds shorter than the card's start threshold (4 periods: 256 ms at
    // 8 kHz; these are 3 once padded) must still play: 880 Hz ended by a
    // sync, then 550 Hz ended by closing /dev/dsp without one, which must
    // play out on its own (not wait for the next opener).
    if dsp.set_rate(8_000) != Ok(8_000)
        || dsp.write_all(&tone(880, 8_000, 1, AFMT_U8, 150)).is_err()
        || dsp.sync().is_err()
    {
        fail(142, b"a short sound ended by a sync");
    }
    let periods_played = || {
        fs::read_to_string("/proc/sound")
            .unwrap_or_default()
            .lines()
            .find_map(|line| line.strip_prefix("periods played: ")?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let before_close = periods_played();
    if dsp.write_all(&tone(550, 8_000, 1, AFMT_U8, 150)).is_err() {
        fail(143, b"write a short sound");
    }
    drop(dsp);
    time::sleep(400 * time::NANOS_PER_MILLISECOND);
    let after_close = periods_played();
    if after_close < before_close + 3 {
        println!("usertest: periods played {before_close} -> {after_close}");
        fail(144, b"audio left at close did not play");
    }

    // A WAV file through play (16 kHz mono 16-bit, 660 Hz).
    let status = match process::fork() {
        Ok(process::Fork::Child) => {
            let error = process::exec_inherit("/bin/play", &["play", "/test/tone.wav"]);
            eprintln!("usertest: exec /bin/play: {error}");
            process::exit(91)
        }
        Ok(process::Fork::Parent(pid)) => process::wait(Some(pid)).map(|(_, status)| status.code()),
        Err(error) => Err(error),
    };
    if status != Ok(Some(0)) {
        fail(141, b"play /test/tone.wav");
    }
    let field = |name: &str| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or("?")
            .to_string()
    };
    println!(
        "usertest: sound PASS ({}, slept {} ms, {} underruns)",
        field("card: "),
        slept / time::NANOS_PER_MILLISECOND,
        field("underruns: ")
    );
    exit(0)
}

fn check_fb_sysfs(screen: &libsaeos::fb::Framebuffer, path: &str) {
    let mut var = [0u8; 160];
    if ioctl(screen.fd(), 0x4600, var.as_mut_ptr() as u64) != 0 {
        fail(151, b"FBIOGET_VSCREENINFO for /sys comparison");
    }
    let width = u32::from_le_bytes(var[8..12].try_into().unwrap());
    let height = u32::from_le_bytes(var[12..16].try_into().unwrap());
    let name = path.strip_prefix("/dev/").unwrap();
    let directory = format!("/sys/class/graphics/{name}");
    // Framebuffer::open_path obtains stride from FBIOGET_FSCREENINFO.
    for (attribute, expected) in [
        ("virtual_size", format!("{width},{height}\n")),
        ("stride", format!("{}\n", screen.stride)),
    ] {
        let path = format!("{directory}/{attribute}");
        if fs::read_to_string(&path).as_deref() != Ok(expected.as_str()) {
            println!("usertest: {path} disagrees with framebuffer ioctl");
            fail(151, b"framebuffer /sys parity");
        }
    }
}

fn fb_multi(test: Option<&[u8]>) -> ! {
    use libsaeos::fb::Framebuffer;
    use libsaeos::time;

    let (a_path, b_path, console_path) = match test {
        Some(b"swap") => ("/dev/fb1", "/dev/fb0", "/dev/fb2"),
        Some(b"boot") => ("/dev/fb1", "/dev/fb2", "/dev/fb0"),
        _ => ("/dev/fb0", "/dev/fb1", "/dev/fb2"),
    };
    let report = fs::read_to_string("/proc/fb").unwrap_or_default();
    let a_entry = format!("device: {a_path}\ndisplay: VirtIO GPU\npci: 00:05.0\n");
    let b_entry = format!("device: {b_path}\ndisplay: VirtIO GPU\npci: 00:06.0\n");
    let console_entry = format!("device: {console_path}\n");
    let entry = |prefix: &str| report.split("\n\n").find(|entry| entry.starts_with(prefix));
    if !entry(&a_entry).is_some_and(|entry| entry.contains("render: none\n"))
        || !entry(&b_entry).is_some_and(|entry| {
            let renderer = if test == Some(b"virgl") {
                "VirGL"
            } else {
                "none"
            };
            entry.contains(&format!("render: {renderer}\n"))
        })
        || !entry(&console_entry).is_some_and(|entry| entry.contains("console: true\n"))
    {
        println!("{report}");
        fail(174, b"framebuffer enumeration or primary selection");
    }

    say(b"usertest: fb-multi console baseline\n");
    time::sleep(400 * time::NANOS_PER_MILLISECOND);
    let mut a = Framebuffer::open_path(a_path).unwrap_or_else(|_| fail(175, b"open GPU A"));
    let mut b = Framebuffer::open_path(b_path).unwrap_or_else(|_| fail(175, b"open GPU B"));
    let matches_mode = |screen: &Framebuffer, prefix| {
        let mode = format!("mode: {}x{} ", screen.width, screen.height);
        entry(prefix).is_some_and(|entry| entry.lines().any(|line| line.starts_with(&mode)))
    };
    // Desktop QEMU frontends can report the window size at boot as the mode.
    if !matches_mode(&a, &a_entry)
        || !matches_mode(&b, &b_entry)
        || (test != Some(b"virgl")
            && ((a.width, a.height) != (1024, 768) || (b.width, b.height) != (800, 600)))
    {
        fail(176, b"mode tied to framebuffer device");
    }
    a.fill_rect(0, 0, a.width, a.height, 0xff0000);
    b.fill_rect(0, 0, b.width, b.height, 0x0000ff);
    check_fb_sysfs(&a, a_path);
    check_fb_sysfs(&b, b_path);
    let expected_a = if test == Some(b"fault") {
        Err(Errno::EIO)
    } else {
        Ok(())
    };
    if a.present(0, 0, a.width, a.height) != expected_a
        || b.present(0, 0, b.width, b.height).is_err()
        || a.get(0, 0) != 0xff0000
        || b.get(0, 0) != 0x0000ff
    {
        fail(177, b"independent framebuffer presentation");
    }
    let mut reopened =
        Framebuffer::open_path(a_path).unwrap_or_else(|_| fail(175, b"reopen GPU A"));
    if reopened.get(0, 0) != 0xff0000 {
        fail(177, b"opening another handle cleared an active framebuffer");
    }
    drop(reopened);
    say(b"usertest: fb-multi both open\n");
    time::sleep(400 * time::NANOS_PER_MILLISECOND);

    if test == Some(b"fault") {
        if a.present(0, 0, 1, 1) != Err(Errno::EIO) || a.get(0, 0) != 0xff0000 {
            fail(
                178,
                b"failed adapter changed the existing mapping or accepted more work",
            );
        }
    }
    drop(a);
    b.fill_rect(0, 0, b.width, b.height, 0x00ff00);
    if b.present(0, 0, b.width, b.height).is_err() {
        fail(178, b"the other adapter stopped presenting");
    }
    say(b"usertest: fb-multi A closed\n");
    time::sleep(400 * time::NANOS_PER_MILLISECOND);

    if test == Some(b"boot") {
        let console = Framebuffer::open_path(console_path)
            .unwrap_or_else(|_| fail(175, b"open boot framebuffer"));
        say(b"usertest: fb-multi boot framebuffer open\n");
        drop(console);
        say(b"usertest: fb-multi boot console released\n");
    }
    drop(b);
    if test.is_none() {
        run_fbtest(&["fbtest", "--device", b_path, "0"]);
        say(b"usertest: fb-multi fbtest B\n");
        time::sleep(400 * time::NANOS_PER_MILLISECOND);
    }
    say(b"usertest: fb-multi PASS\n");
    exit(0)
}

fn run_fbtest(args: &[&str]) {
    match process::fork() {
        Ok(process::Fork::Child) => {
            process::exec("/bin/fbtest", args, &[]);
            exit(1)
        }
        Ok(process::Fork::Parent(pid)) => {
            if process::wait(Some(pid)).map(|(_, status)| status.success()) != Ok(true) {
                fail(164, b"fbtest application");
            }
        }
        Err(_) => fail(164, b"fork fbtest application"),
    }
}

/// `usertest fb [WIDTHxHEIGHT]`: draws on /dev/fb0 for the host to check
/// in QEMU screendumps (`scripts/check-screen.py`): red, green, blue and
/// white quadrants; a yellow square drawn by a forked child through the
/// mapping it inherited (and read back by the parent: the mapping is
/// shared, not copied); a magenta row written with write(). Then it lets
/// go of the screen, and the console must come back. With WIDTHxHEIGHT,
/// the mode must be exactly that.
fn fb(expected: Option<&[u8]>, virtio: bool) -> ! {
    use libsaeos::fb::Framebuffer;
    use libsaeos::raw::lseek;
    use libsaeos::time;

    let mut screen = match Framebuffer::open() {
        Ok(screen) => screen,
        Err(_) => fail(150, b"open and map /dev/fb0"),
    };
    check_fb_sysfs(&screen, "/dev/fb0");
    let (width, height, stride) = (screen.width, screen.height, screen.stride);
    let mode = format!("{width}x{height}");
    if stride < width * 4
        || width < 640
        || height < 480
        || expected.is_some_and(|expected| expected != mode.as_bytes())
    {
        println!("usertest: fb mode {mode}, stride {stride}");
        fail(151, b"framebuffer mode");
    }
    let (half_width, half_height) = (width / 2, height / 2);
    screen.fill_rect(0, 0, half_width, half_height, 0xff0000);
    screen.fill_rect(half_width, 0, width - half_width, half_height, 0x00ff00);
    screen.fill_rect(0, half_height, half_width, height - half_height, 0x0000ff);
    screen.fill_rect(
        half_width,
        half_height,
        width - half_width,
        height - half_height,
        0xffffff,
    );

    if virtio {
        let report = fs::read_to_string("/proc/fb").unwrap_or_default();
        if !report
            .split("\n\n")
            .next()
            .is_some_and(|primary| primary.contains("display: VirtIO GPU\n"))
        {
            println!("{report}");
            fail(159, b"wrong framebuffer backend");
        }
        if screen.present(0, 0, width, height).is_err()
            || screen.present(width, height, 0, 0).is_err()
            || screen.present(width, 0, 1, 1) != Err(Errno::EINVAL)
            || screen.present(0, u32::MAX as usize, 0, 2) != Err(Errno::EINVAL)
        {
            fail(160, b"framebuffer presentation bounds");
        }
        let read_only = libsaeos::raw::open(b"/dev/fb0\0", libsaeos::raw::O_RDONLY);
        if read_only < 0 {
            fail(161, b"read-only framebuffer open");
        }
        let rect = [0u32, 0, 1, 1];
        let result = libsaeos::raw::ioctl(read_only as u32, 0x4010_46e0, rect.as_ptr() as u64);
        close(read_only as u32);
        if libsaeos::errno::check(result) != Err(Errno::EBADF) {
            fail(162, b"read-only framebuffer present");
        }
        println!("usertest: fb console baseline");
        time::sleep(1500 * time::NANOS_PER_MILLISECOND);
    }

    // The child draws through the mapping it inherited.
    let (square_x, square_y) = (width / 4 - 20, height / 4 - 20);
    match process::fork() {
        Ok(process::Fork::Child) => {
            screen.fill_rect(square_x, square_y, 40, 40, 0xffff00);
            process::exit(0);
        }
        Ok(process::Fork::Parent(pid)) => {
            if process::wait(Some(pid)).map(|(_, status)| status.success()) != Ok(true) {
                fail(152, b"the child drawing through its mapping");
            }
        }
        Err(_) => fail(153, b"fork"),
    }
    if screen.get(width / 4, height / 4) != 0xffff00 {
        fail(
            154,
            b"the child's drawing is not in the parent's mapping (not shared)",
        );
    }

    // A row through write(), read back through the mapping.
    let row_y = height - 20;
    let magenta = screen.pixel(0xff00ff);
    let row: Vec<u8> = (0..width).flat_map(|_| magenta.to_le_bytes()).collect();
    lseek(screen.fd(), (row_y * stride) as i64, 0);
    if write(screen.fd(), &row) != row.len() as i64 {
        fail(155, b"write to /dev/fb0");
    }
    if screen.row(row_y).iter().any(|&pixel| pixel != magenta) {
        fail(156, b"write() did not reach the mapping");
    }
    // And read() sees what the mapping drew.
    let mut first = [0u8; 4];
    lseek(screen.fd(), 0, 0);
    if read(screen.fd(), &mut first) != 4 || u32::from_le_bytes(first) != screen.pixel(0xff0000) {
        fail(157, b"read from /dev/fb0");
    }
    if virtio {
        // Leave an unsubmitted change outside the two dirty rectangles. The
        // host must still show the red pixel from the full-frame presentation.
        screen.put(0, 0, 0);
        if screen.present(square_x, square_y, 40, 40).is_err()
            || screen.present(0, row_y, width, 1).is_err()
        {
            fail(163, b"present framebuffer damage");
        }
    } else if screen.present(0, 0, width, height).is_err() {
        fail(163, b"present framebuffer");
    }
    println!("usertest: fb ready ({mode})");
    time::sleep(1500 * time::NANOS_PER_MILLISECOND);
    drop(screen);
    // The last descriptor is gone, including the child's copy.
    let report = fs::read_to_string("/proc/fb").unwrap_or_default();
    if !report
        .split("\n\n")
        .next()
        .is_some_and(|primary| primary.lines().any(|line| line == "open: 0"))
    {
        println!("{report}");
        fail(158, b"/dev/fb0 still open after the last close");
    }
    println!("usertest: fb released");
    time::sleep(1500 * time::NANOS_PER_MILLISECOND);
    if virtio {
        run_fbtest(&["fbtest", "0"]);
        println!("usertest: fbtest picture");
        time::sleep(1500 * time::NANOS_PER_MILLISECOND);
    }
    println!("usertest: fb PASS");
    exit(0)
}

fn entropy_device(cpu: bool, seeded: bool) {
    use libsaeos::{io::File, time};

    let feature = core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0;
    if feature != cpu {
        fail(173, b"unexpected guest RDRAND feature");
    }
    let mut random = File::open("/dev/urandom").unwrap_or_else(|_| fail(174, b"open urandom"));
    if random.read(&mut []) != Ok(0) {
        fail(175, b"zero-length urandom read");
    }
    let mut sample = [0; 32];
    if seeded {
        let deadline = time::now().saturating_add(5 * time::NANOS_PER_SECOND);
        loop {
            match random.read(&mut sample) {
                Ok(32) => break,
                Err(Errno::EAGAIN) if time::now() < deadline => {
                    time::sleep(10 * time::NANOS_PER_MILLISECOND);
                }
                _ => fail(176, b"urandom did not become ready"),
            }
        }
        let mut next = [0; 32];
        if random.read(&mut next) != Ok(32) || next == sample {
            fail(177, b"urandom did not produce a second sample");
        }
        say(b"usertest: rng ready\n");
    } else {
        if random.read(&mut sample) != Err(Errno::ENODEV) {
            fail(178, b"urandom returned data without entropy");
        }
        say(b"usertest: rng unavailable\n");
    }
}

/// Bring-up tests boot as PID 1 and exercise the installed ping binary.
fn networking(mode: Option<&[u8]>) -> ! {
    use libsaeos::time;

    let (expected_address, target, count, expected_exit) = match mode {
        Some(b"static" | b"dhcp" | b"dhcp-no-rng") => ("address 10.0.2.15/24", "10.0.2.2", "3", 0),
        Some(b"timeout") => ("address 10.0.2.15/24", "10.0.2.254", "1", 1),
        Some(b"hostname" | b"hostname-rng") => ("address 192.0.2.15/24", "ping.test", "1", 0),
        _ => fail(123, b"invalid networking test mode"),
    };
    let deadline = time::now().saturating_add(8 * time::NANOS_PER_SECOND);
    let config = loop {
        let config = fs::read_to_string("/proc/netcfg").unwrap_or_default();
        if config.lines().any(|line| line == "link up")
            && config.lines().any(|line| line == expected_address)
        {
            break config;
        }
        if time::now() >= deadline {
            println!("{config}");
            fail(125, b"interface not configured");
        }
        time::sleep(20 * time::NANOS_PER_MILLISECOND);
    };
    let dhcp = matches!(mode, Some(b"dhcp" | b"dhcp-no-rng"));
    if dhcp
        && !["mode dhcp", "gateway 10.0.2.2", "nameserver 10.0.2.3"]
            .iter()
            .all(|wanted| config.lines().any(|line| line == *wanted))
    {
        println!("{config}");
        fail(126, b"DHCP lease settings");
    }
    // QEMU's E1000 gates receive for one virtual second after RCTL setup, even
    // when the PHY reports link up. Start the user's timeout after bring-up.
    match mode {
        Some(b"hostname-rng") => entropy_device(false, true),
        Some(b"dhcp-no-rng") => {
            entropy_device(false, false);
            let host = "10.0.2.2:80".parse().expect("static TCP endpoint");
            let deadline = time::now().saturating_add(time::NANOS_PER_SECOND);
            if libsaeos::net::TcpStream::connect_until(host, deadline).err() != Some(Errno::ENODEV)
            {
                fail(179, b"TCP did not report unavailable entropy");
            }
        }
        _ => {}
    }
    if !dhcp {
        time::sleep(1100 * time::NANOS_PER_MILLISECOND);
    }
    match process::fork() {
        Ok(process::Fork::Child) => {
            let error = process::exec_inherit("/bin/ping", &["ping", "-c", count, target]);
            eprintln!("usertest: exec ping: {error}");
            process::exit(127);
        }
        Ok(process::Fork::Parent(pid)) => {
            if process::wait(Some(pid)).map(|(_, status)| status.code()) != Ok(Some(expected_exit))
            {
                fail(128, b"ping exit status");
            }
        }
        Err(_) => fail(129, b"fork for ping"),
    }
    say(b"usertest: net PASS\n");
    exit(0)
}

fn tcp_networking(args: Args) -> ! {
    use core::net::{Ipv4Addr, SocketAddrV4};
    use libsaeos::net::{TcpListener, TcpStream};
    use libsaeos::{raw, time};

    let port = |index| {
        args.get(index)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .and_then(|text| text.parse::<u16>().ok())
            .unwrap_or_else(|| fail(160, b"TCP fixture port"))
    };
    let http = port(2);
    let closed = port(3);
    let deadline = |seconds| time::now().saturating_add(seconds * time::NANOS_PER_SECOND);
    // The E1000 receive engine can take a virtual second to become ready.
    time::sleep(1100 * time::NANOS_PER_MILLISECOND);
    let script = format!("curl http://10.0.2.2:{http}/body > /download");
    let child = spawn(|| {
        let error = process::exec_inherit("/bin/sh", &["sh", "-c", &script]);
        eprintln!("usertest: TCP exec: {error}");
        127
    });
    if process::wait(Some(child as u64)).map(|(_, status)| status.code()) != Ok(Some(0)) {
        fail(161, b"curl exit status");
    }
    let body = fs::read_to_string("/download").unwrap_or_default();
    let marker = "SAEOS TCP fixture.\n";
    if body.len() != marker.len() * 512
        || !body
            .as_bytes()
            .chunks(marker.len())
            .all(|chunk| chunk == marker.as_bytes())
    {
        fail(162, b"curl multi-segment body");
    }
    let host = Ipv4Addr::new(10, 0, 2, 2);
    if TcpStream::connect_until(SocketAddrV4::new(host, closed), deadline(4)).err()
        != Some(Errno::ECONNREFUSED)
    {
        fail(163, b"closed port did not refuse TCP");
    }
    if TcpStream::connect_until(
        SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 254), 80),
        deadline(2),
    )
    .err()
        != Some(Errno::ETIMEDOUT)
    {
        fail(164, b"silent peer did not time out");
    }

    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4040), 2)
        .unwrap_or_else(|_| fail(165, b"TCP listen"));
    if listener.accept().err() != Some(Errno::EAGAIN) {
        fail(166, b"empty TCP backlog");
    }
    say(b"usertest: tcp listening\n");
    let cutoff = deadline(10);
    let (stream, _) = listener
        .accept_until(cutoff)
        .unwrap_or_else(|_| fail(167, b"TCP accept"));
    let duplicate = unsafe { raw::syscall3(raw::nr::DUP, stream.fd().into(), 0, 0) };
    if duplicate < 0 {
        fail(168, b"dup stream");
    }
    let mut buffer = [0; 2048];
    loop {
        let count = stream
            .read_until(&mut buffer, cutoff)
            .unwrap_or_else(|_| fail(169, b"TCP echo read"));
        if count == 0 {
            break;
        }
        stream
            .write_all_until(&buffer[..count], cutoff)
            .unwrap_or_else(|_| fail(170, b"TCP echo write"));
    }
    stream
        .shutdown_write()
        .unwrap_or_else(|_| fail(171, b"TCP shutdown"));
    drop(stream);
    if raw::close(duplicate as u32) != 0 {
        fail(172, b"close duplicate stream");
    }
    // The PTY fixture uses the same listener and is available only in usertest.
    tcp_pty::run(&listener);
    say(b"usertest: tcp PASS\n");
    exit(0)
}
