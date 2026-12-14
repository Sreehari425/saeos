//! Guest coverage for descriptor readiness, termios, and signal return.

use super::{spawn, wait_for};
use alloc::format;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use libsaeos::descriptor::{self, O_CLOEXEC, O_NONBLOCK, POLLIN, POLLNVAL, POLLOUT, PollFd};
use libsaeos::signal::{self, Disposition, MaskHow, SIGHUP, SIGWINCH, SignalSet};
use libsaeos::{Args, Errno, close, dup, open, process, raw, read, time, tty, write};

const FAILURE: i32 = 146;
pub(super) const MS: u64 = time::NANOS_PER_MILLISECOND;
static RESIZES: AtomicU64 = AtomicU64::new(0);
static MASK_OK: AtomicU64 = AtomicU64::new(0);

pub(super) fn pair(flags: u32) -> (u32, u32, u32) {
    let master = tty::open_pty_master_with(flags).expect("open PTY master");
    let number = tty::pty_number(master).expect("PTY number");
    tty::unlock_pty_slave(master).expect("unlock slave");
    let slave = open(
        format!("/dev/pts/{number}\0").as_bytes(),
        raw::O_RDWR | u64::from(flags & O_CLOEXEC),
    );
    assert!(slave >= 0, "open PTY slave");
    (master, slave as u32, number)
}

pub(super) fn run() -> i32 {
    exec_descriptors();
    read_timers();
    resize_signals();
    job_control_and_dev_tty();
    super::say(b"usertest: terminal-io PASS\n");
    0
}

fn job_control_and_dev_tty() {
    use libsaeos::signal::{SIGCONT, SIGQUIT, SIGTSTP};

    // 1. /dev/tty returns ENXIO without a controlling terminal, then works after TIOCSCTTY.
    let (master, slave, _) = pair(0);
    let child = spawn(|| {
        close(master);
        process::setsid().unwrap();
        assert_eq!(open(b"/dev/tty\0", raw::O_RDWR), -i64::from(Errno::ENXIO.0));
        tty::attach_controlling(slave).unwrap();
        let pid = process::id() as i32;
        assert_eq!(tty::session_id(slave).unwrap(), pid);
        let ctty = open(b"/dev/tty\0", raw::O_RDWR);
        assert!(ctty >= 0, "open /dev/tty after TIOCSCTTY");
        let ctty = ctty as u32;
        assert_eq!(write(ctty, b"ok"), 2);
        // Session leader in foreground receives SIGHUP on TIOCNOTTY (POSIX/Linux).
        signal::set_action(SIGHUP, Disposition::Ignore, SignalSet::EMPTY).unwrap();
        tty::detach_controlling(ctty).unwrap();
        assert_eq!(open(b"/dev/tty\0", raw::O_RDWR), -i64::from(Errno::ENXIO.0));
        close(ctty);
        close(slave);
        0
    });
    close(slave);
    let mut buf = [0u8; 4];
    assert_eq!(read(master, &mut buf[..2]), 2);
    assert_eq!(&buf[..2], b"ok");
    assert_eq!(wait_for(child, FAILURE), 0);
    close(master);

    // 2. FIONREAD + SIGTSTP (^Z) / WUNTRACED / SIGCONT / WCONTINUED / SIGQUIT (^\).
    let (master, slave, _) = pair(0);
    let session = spawn(|| {
        close(master);
        process::setsid().unwrap();
        tty::attach_controlling(slave).unwrap();

        let worker = spawn(|| {
            process::setpgid(0, 0).unwrap();
            tty::set_foreground_group(slave, process::id() as i32).unwrap();
            assert_eq!(write(slave, b"R"), 1);
            loop {
                time::sleep(20 * MS);
            }
        });
        // Wait for worker to stop on Ctrl-Z (SIGTSTP).
        let worker_u64 = worker as u64;
        let (stopped_pid, st) = process::wait_options(worker, process::WUNTRACED)
            .unwrap()
            .unwrap();
        assert_eq!(stopped_pid, worker_u64);
        assert_eq!(st.stopped(), Some(SIGTSTP));

        // Resume with SIGCONT and observe WCONTINUED.
        process::kill(-worker, SIGCONT).unwrap();
        let (cont_pid, st) = process::wait_options(worker, process::WCONTINUED)
            .unwrap()
            .unwrap();
        assert_eq!(cont_pid, worker_u64);
        assert!(st.continued());

        // Signal readiness for Ctrl-\ (SIGQUIT).
        assert_eq!(write(slave, b"Q"), 1);
        let (quit_pid, st) = process::wait(Some(worker_u64)).unwrap();
        assert_eq!(quit_pid, worker_u64);
        assert_eq!(st.signal(), Some(SIGQUIT));
        close(slave);
        0
    });
    close(slave);
    let mut m = [0u8; 1];
    assert_eq!(read(master, &mut m), 1);
    assert_eq!(&m, b"R");
    time::sleep(30 * MS);
    assert_eq!(write(master, b"\x1a"), 1); // Ctrl-Z -> SIGTSTP
    // Drain echo until 'Q' arrives.
    loop {
        assert_eq!(read(master, &mut m), 1);
        if m[0] == b'Q' {
            break;
        }
    }
    time::sleep(20 * MS);
    assert_eq!(write(master, b"\x1c"), 1); // Ctrl-\ -> SIGQUIT
    assert_eq!(wait_for(session, FAILURE), 0);
    close(master);

    // 3. FIONREAD on PTY slave.
    let (master, slave, _) = pair(0);
    assert_eq!(tty::in_queue_bytes(slave).unwrap(), 0);
    assert_eq!(write(master, b"abc\n"), 4);
    assert_eq!(tty::in_queue_bytes(slave).unwrap(), 4);
    let mut drain = [0u8; 8];
    assert_eq!(read(slave, &mut drain), 4);
    assert_eq!(tty::in_queue_bytes(slave).unwrap(), 0);
    close(master);
    close(slave);
}

fn exec_descriptors() {
    let closed = open(b"/dev/null\0", raw::O_RDWR | u64::from(O_CLOEXEC)) as u32;
    let inherited = dup(closed) as u32;
    assert!(descriptor::close_on_exec(closed).unwrap());
    assert!(!descriptor::close_on_exec(inherited).unwrap());
    assert_eq!(
        process::exec_inherit("/does-not-exist", &["missing"]),
        Errno::ENOENT
    );
    assert!(descriptor::close_on_exec(closed).unwrap());
    let child = spawn(|| {
        let error = process::exec_inherit(
            "/test/bin/usertest",
            &[
                "usertest",
                "check-exec-fds",
                &format!("{closed}"),
                &format!("{inherited}"),
            ],
        );
        libsaeos::eprintln!("usertest: descriptor exec: {error}");
        FAILURE
    });
    assert_eq!(wait_for(child, FAILURE), 0);
    assert!(descriptor::close_on_exec(closed).unwrap());
    assert_eq!(close(closed), 0);
    assert_eq!(close(inherited), 0);
}

pub(super) fn check_exec_fds(args: &Args) -> i32 {
    let fd = |index| {
        core::str::from_utf8(args.get(index).unwrap())
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    assert_eq!(descriptor::close_on_exec(fd(2)), Err(Errno::EBADF));
    assert_eq!(descriptor::close_on_exec(fd(3)), Ok(false));
    assert_eq!(write(fd(3), b"still open"), 10);
    0
}

fn read_timers() {
    let (master, slave, _) = pair(O_NONBLOCK);
    assert_eq!(
        descriptor::status_flags(master).unwrap() & O_NONBLOCK,
        O_NONBLOCK
    );
    let canonical = tty::Termios::get(slave).unwrap();
    let raw = canonical.raw();
    raw.with_read_timing(0, 0).set(slave).unwrap();
    let mut bytes = [0; 5];
    assert_eq!(read(slave, &mut bytes), 0);
    let mut entries = [PollFd::new(slave as i32, POLLIN), PollFd::new(-1, POLLIN)];
    let start = time::now();
    assert_eq!(descriptor::poll(&mut entries, 30), Ok(0));
    assert!(time::now() >= start + 30 * MS);
    assert_eq!(entries[1].revents, 0);

    raw.with_read_timing(0, 1).set(slave).unwrap();
    let start = time::now();
    assert_eq!(read(slave, &mut bytes), 0);
    assert!(time::now() >= start + 100 * MS);
    let delayed = spawn(|| {
        time::sleep(30 * MS);
        assert_eq!(write(master, b"\x03\x04\0"), 3);
        0
    });
    assert_eq!(descriptor::poll(&mut entries, 1000), Ok(1));
    assert_eq!(entries[0].revents, POLLIN);
    assert_eq!(read(slave, &mut bytes), 3);
    assert_eq!(&bytes[..3], b"\x03\x04\0");
    assert_eq!(wait_for(delayed, FAILURE), 0);

    raw.with_read_timing(8, 0).set(slave).unwrap();
    let delayed = spawn(|| {
        time::sleep(30 * MS);
        assert_eq!(write(master, b"abcd"), 4);
        0
    });
    assert_eq!(read(slave, &mut bytes[..4]), 4);
    assert_eq!(&bytes[..4], b"abcd");
    assert_eq!(wait_for(delayed, FAILURE), 0);

    raw.with_read_timing(3, 2).set(slave).unwrap();
    let delayed = spawn(|| {
        time::sleep(30 * MS);
        assert_eq!(write(master, b"a"), 1);
        time::sleep(110 * MS);
        assert_eq!(write(master, b"b"), 1);
        0
    });
    let start = time::now();
    assert_eq!(read(slave, &mut bytes), 2);
    assert_eq!(&bytes[..2], b"ab");
    assert!(
        time::now() >= start + 320 * MS,
        "inter-byte deadline did not reset"
    );
    assert_eq!(wait_for(delayed, FAILURE), 0);

    descriptor::set_nonblocking(slave, true).unwrap();
    assert_eq!(read(slave, &mut bytes), -i64::from(Errno::EAGAIN.0));
    assert_eq!(write(master, b"q"), 1);
    assert_eq!(read(slave, &mut bytes), 1);
    assert_eq!(bytes[0], b'q');
    assert_eq!(close(master), 0);
    assert_eq!(close(slave), 0);
    let mut entries = [PollFd::new(slave as i32, POLLOUT)];
    assert_eq!(descriptor::poll(&mut entries, 0), Ok(1));
    assert_eq!(entries[0].revents, POLLNVAL);
}

extern "C" fn resize_handler(signal_number: i32) {
    let Ok(mask) = signal::mask(MaskHow::Set, None) else {
        return;
    };
    if signal_number == SIGWINCH && mask.contains(SIGWINCH) && mask.contains(SIGHUP) {
        MASK_OK.fetch_add(1, Relaxed);
    }
    // Deliberately overwrite caller-saved registers from the interrupted code.
    unsafe {
        core::arch::asm!(
            "xor r10, r10", "pxor xmm0, xmm0",
            out("r10") _, out("xmm0") _, options(nostack),
        )
    };
    RESIZES.fetch_add(1, Relaxed);
}

fn verify_interrupt_frame() {
    let gpr: u64;
    let simd: u64;
    // The handler runs during this loop, which cannot enter the kernel by
    // itself. Use a monotonic TSC bound so a missing handler gives a verdict.
    unsafe {
        core::arch::asm!(
            "mov r10, {value}",
            "movq xmm0, r10",
            "rdtsc",
            "shl rdx, 32",
            "or rax, rdx",
            "mov r8, rax",
            "2:",
            "cmp qword ptr [{count}], 2",
            "jae 3f",
            "pause",
            "rdtsc",
            "shl rdx, 32",
            "or rax, rdx",
            "sub rax, r8",
            "cmp rax, r9",
            "jb 2b",
            "3:",
            "movq {simd}, xmm0",
            count = in(reg) RESIZES.as_ptr(),
            value = const 0x7654_3210_0abc_def1u64,
            simd = out(reg) simd,
            out("r10") gpr,
            out("rax") _, out("rdx") _, out("r8") _,
            in("r9") 12_000_000_000u64,
            out("xmm0") _,
            options(nostack),
        );
    }
    assert_eq!(
        RESIZES.load(Relaxed),
        2,
        "signal was not delivered on interrupt return"
    );
    assert_eq!(gpr, 0x7654_3210_0abc_def1);
    assert_eq!(simd, 0x7654_3210_0abc_def1);
}

fn resize_signals() {
    let (master, slave, _) = pair(0);
    let (other_master, other_slave, _) = pair(0);
    assert_eq!(tty::window_size(master).unwrap().columns, 80);
    let child = spawn(|| {
        close(master);
        close(other_master);
        close(other_slave);
        process::setsid().unwrap();
        tty::attach_controlling(slave).unwrap();
        signal::set_action(
            SIGWINCH,
            Disposition::Handler(resize_handler),
            SignalSet::EMPTY.with(SIGHUP),
        )
        .unwrap();
        let blocked = SignalSet::EMPTY.with(SIGWINCH);
        signal::mask(MaskHow::Block, Some(blocked)).unwrap();

        let background = spawn(|| {
            process::setpgid(0, 0).unwrap();
            signal::mask(MaskHow::Unblock, Some(blocked)).unwrap();
            assert_eq!(write(slave, b"B"), 1);
            assert_eq!(descriptor::poll(&mut [], 600), Ok(0));
            assert_eq!(RESIZES.load(Relaxed), 0);
            0
        });

        assert_eq!(descriptor::poll(&mut [], 180), Ok(0));
        assert_eq!(RESIZES.load(Relaxed), 0);
        assert_eq!(tty::window_size(slave).unwrap().columns, 100);
        signal::mask(MaskHow::Unblock, Some(blocked)).unwrap();
        assert_eq!(RESIZES.load(Relaxed), 1);
        assert_eq!(signal::mask(MaskHow::Set, None).unwrap(), SignalSet::EMPTY);
        assert_eq!(write(slave, b"S"), 1);
        verify_interrupt_frame();
        assert_eq!(write(slave, b"P"), 1);
        assert_eq!(descriptor::poll(&mut [], 1200), Err(Errno::EINTR));
        assert_eq!(RESIZES.load(Relaxed), 3);
        assert_eq!(MASK_OK.load(Relaxed), 3);
        assert_eq!(tty::window_size(slave).unwrap().rows, 52);
        assert_eq!(wait_for(background, FAILURE), 0);
        0
    });

    close(slave);
    let mut marker = [0; 1];
    assert_eq!(read(master, &mut marker), 1);
    assert_eq!(&marker, b"B");
    let mut size = tty::WindowSize {
        rows: 50,
        columns: 100,
        x_pixels: 800,
        y_pixels: 480,
    };
    tty::set_window_size(master, size).unwrap();
    tty::set_window_size(master, size).unwrap();
    assert_eq!(tty::window_size(master).unwrap(), size);
    assert_eq!(tty::window_size(other_slave).unwrap().rows, 25);

    assert_eq!(read(master, &mut marker), 1);
    assert_eq!(&marker, b"S");
    time::sleep(30 * MS);
    size.rows += 1;
    tty::set_window_size(master, size).unwrap();
    assert_eq!(read(master, &mut marker), 1);
    assert_eq!(&marker, b"P");
    time::sleep(30 * MS);
    size.rows += 1;
    tty::set_window_size(master, size).unwrap();
    assert_eq!(wait_for(child, FAILURE), 0);
    close(master);
    close(other_master);
    close(other_slave);
}
