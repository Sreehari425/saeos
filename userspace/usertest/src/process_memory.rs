//! Exercise lazy stack pages and private executable mappings across fork.

use crate::{PAGE, fail, say, spawn, wait_for};
use alloc::sync::Arc;
use core::arch::{asm, global_asm};
use libsaeos::descriptor::pipe;
use libsaeos::raw::{nr, syscall3};
use libsaeos::sync::Barrier;
use libsaeos::{
    Args, O_RDONLY, PROT_EXEC, PROT_READ, PROT_WRITE, close, dup2, execve, exited_with, fs,
    killed_by, mprotect, open, read, thread, write,
};

global_asm!(
    ".pushsection .text.process_memory_probe,\"ax\",@progbits",
    ".balign 4096",
    ".global process_memory_probe",
    "process_memory_probe:",
    "mov eax, 42",
    "ret",
    ".balign 4096",
    ".popsection",
);

unsafe extern "C" {
    fn process_memory_probe() -> u32;
}

static mut CHILD_VALUE: u64 = 0x369a;
const SNAPSHOT_PATH: &str = "/.usertest-exec-snapshot";
const SNAPSHOT_EXEC: &[u8] = b"/.usertest-exec-snapshot\0";
const READY_FD: u32 = 60;
const RESUME_FD: u32 = 61;

fn load(address: u64) -> u64 {
    let value: u64;
    unsafe {
        asm!("mov {value}, [{address}]", value = out(reg) value, address = in(reg) address,
             options(readonly, nostack, preserves_flags));
    }
    value
}

fn store(address: u64, value: u64) {
    unsafe {
        asm!("mov [{address}], {value}", address = in(reg) address, value = in(reg) value,
             options(nostack, preserves_flags));
    }
}

pub fn run(args: &Args) {
    let stack: u64;
    unsafe { asm!("mov {}, rsp", out(reg) stack, options(nomem, nostack, preserves_flags)) };
    // Stay within the main stack, well below normal compiler spills and probes.
    let filled = (stack & !(PAGE - 1)) - 256 * 1024;
    let sparse = filled - 16 * PAGE - 4;
    if load(filled) != 0 {
        fail(201, b"untouched stack did not read as zero");
    }
    store(filled, 0x1234);

    let global = (&raw mut CHILD_VALUE) as u64;
    // Both children inherit the same initial image and initialized stack
    // page. The syscall buffer spans two previously untouched stack pages.
    for value in [0x9876, 0xfedc] {
        let child = spawn(|| {
            if load(global) != 0x369a || load(filled) != 0x1234 {
                return 1;
            }
            let fd = open(b"/etc/hello\0", O_RDONLY);
            if fd < 0 {
                return 2;
            }
            let read = unsafe { syscall3(nr::READ, fd as u64, sparse, 8) };
            close(fd as u32);
            if read != 8 || load(sparse) != u64::from_le_bytes(*b"Hello fr") {
                return 3;
            }
            store(global, value);
            store(filled, value);
            if load(global) != value || load(filled) != value {
                return 4;
            }
            0
        });
        if exited_with(wait_for(child, 202)) != Some(0) {
            fail(203, b"child sparse stack or private global");
        }
        if load(global) != 0x369a || load(filled) != 0x1234 {
            fail(204, b"child writes changed parent stack or global");
        }
    }

    if load(sparse) != 0 {
        fail(204, b"child syscall wrote into the parent stack");
    }

    // The probe owns a text page so permission changes never affect the test code.
    let probe = process_memory_probe as *const () as u64;
    let child = spawn(|| {
        store(probe, 0);
        1
    });
    if killed_by(wait_for(child, 205)) != Some(11) {
        fail(206, b"write to read-only executable page did not fault");
    }

    let child = spawn(|| {
        if mprotect(probe, PAGE, PROT_READ | PROT_WRITE) != 0 {
            return 1;
        }
        // mov eax, 99; ret
        store(probe, 0x0000_c300_0000_63b8);
        if mprotect(probe, PAGE, PROT_READ | PROT_EXEC) != 0 {
            return 2;
        }
        if unsafe { process_memory_probe() } != 99 {
            return 3;
        }
        0
    });
    if exited_with(wait_for(child, 207)) != Some(0) || unsafe { process_memory_probe() } != 42 {
        fail(208, b"private exec page after mprotect and restore");
    }
    say(b"usertest: sparse stack and executable CoW PASS\n");
    let executable = args
        .get(0)
        .and_then(|path| core::str::from_utf8(path).ok())
        .unwrap_or_else(|| fail(209, b"own executable path"));
    exec_snapshot(executable);
}

fn exec_snapshot(executable: &str) {
    let image = fs::read(executable).unwrap_or_else(|_| fail(209, b"read own executable"));
    for truncate in [true, false] {
        if fs::write(SNAPSHOT_PATH, &image).is_err() || fs::chmod(SNAPSHOT_PATH, 0o755).is_err() {
            fail(210, b"copy executable into RAMFS");
        }
        let [ready_read, ready_write] = pipe(0).unwrap_or_else(|_| fail(211, b"ready pipe"));
        let [resume_read, resume_write] = pipe(0).unwrap_or_else(|_| fail(211, b"resume pipe"));
        let child = spawn(|| {
            close(ready_read);
            close(resume_write);
            if dup2(ready_write, READY_FD) != i64::from(READY_FD)
                || dup2(resume_read, RESUME_FD) != i64::from(RESUME_FD)
            {
                return 1;
            }
            close(ready_write);
            close(resume_read);
            execve(
                SNAPSHOT_EXEC,
                &[SNAPSHOT_EXEC, b"exec-snapshot-child\0"],
                &[],
            );
            2
        });
        close(ready_write);
        close(resume_read);
        let mut ready = [0];
        if read(ready_read, &mut ready) != 1 || ready != *b"r" {
            fail(212, b"copied executable did not reach its entry point");
        }
        close(ready_read);
        let changed = if truncate {
            fs::write(SNAPSHOT_PATH, b"replaced executable contents")
        } else {
            fs::remove_file(SNAPSHOT_PATH)
        };
        if changed.is_err() || write(resume_write, b"n") != 1 {
            fail(213, b"mutate the executable before resuming the child");
        }
        close(resume_write);
        if exited_with(wait_for(child, 214)) != Some(0) {
            fail(
                215,
                b"previously untouched exec page changed with its backing file",
            );
        }
        if truncate && fs::remove_file(SNAPSHOT_PATH).is_err() {
            fail(216, b"remove the truncated executable");
        }
    }
    say(b"usertest: executable snapshot survives truncate and unlink PASS\n");
}

pub fn snapshot_child() -> i32 {
    let mut resume = [0];
    if write(READY_FD, b"r") != 1 || read(RESUME_FD, &mut resume) != 1 || resume != *b"n" {
        return 1;
    }
    close(READY_FD);
    close(RESUME_FD);

    // Two tasks in this address space first execute the same dedicated page
    // after the mutation. The barrier lets both fault on SMP.
    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = barrier.clone();
    let Ok(worker) = thread::spawn(move || {
        worker_barrier.wait();
        unsafe { process_memory_probe() }
    }) else {
        return 2;
    };
    barrier.wait();
    let value = unsafe { process_memory_probe() };
    let worker_value = worker.join();
    let probe = process_memory_probe as *const () as u64;
    let original_code = u64::from_le_bytes([0xb8, 42, 0, 0, 0, 0xc3, 0, 0]);
    if value != 42 || worker_value != 42 || load(probe) & 0x0000_ffff_ffff_ffff != original_code {
        return 3;
    }
    0
}
