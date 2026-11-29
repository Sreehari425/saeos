//! Fixed SSH test fixtures. The normal image omits usertest.
use core::sync::atomic::{AtomicBool, Ordering};
use libsaeos::descriptor::{self, POLLIN, POLLOUT, PollFd};
use libsaeos::errno::check;
use libsaeos::prelude::*;
use libsaeos::signal::{self, Disposition, SIGWINCH, SignalSet};
use libsaeos::{io, raw, time, tty};

static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn resized(_signal: i32) {
    RESIZED.store(true, Ordering::Release);
}

fn window_check() -> Result<()> {
    signal::set_action(SIGWINCH, Disposition::Handler(resized), SignalSet::EMPTY)?;
    let size = tty::window_size(0)?;
    println!("initial: {}x{}", size.columns, size.rows);
    let deadline = time::now() + 8 * time::NANOS_PER_SECOND;
    while !RESIZED.load(Ordering::Acquire) {
        if time::now() >= deadline {
            return Err(Errno::ETIMEDOUT);
        }
        time::sleep(10_000_000);
    }
    let size = tty::window_size(0)?;
    println!("resized: {}x{}", size.columns, size.rows);
    Ok(())
}

fn relay_check() -> Result<()> {
    const LENGTH: usize = 128 * 1024;
    let termios = tty::Termios::get(0)?;
    termios.raw().set(0)?;
    let result = (|| {
        io::write_all(1, b"relay ready\n")?;
        descriptor::set_nonblocking(0, true)?;
        let mut tx = 0;
        let mut rx = 0;
        let output = [b'Y'; 4096];
        let mut input = [0; 8192];
        let deadline = time::now() + 20 * time::NANOS_PER_SECOND;
        while tx < LENGTH || rx < LENGTH {
            if time::now() >= deadline {
                return Err(Errno::ETIMEDOUT);
            }
            let mut entries = [
                PollFd::new(if rx < LENGTH { 0 } else { -1 }, POLLIN),
                PollFd::new(if tx < LENGTH { 1 } else { -1 }, POLLOUT),
            ];
            descriptor::poll(&mut entries, 250)?;
            if entries[0].revents & POLLIN != 0 {
                let capacity = (LENGTH - rx).min(input.len());
                match check(raw::read(0, &mut input[..capacity])) {
                    Ok(n) if n != 0 && input[..n as usize].iter().all(|&byte| byte == b'X') => {
                        rx += n as usize
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => {}
                    _ => return Err(Errno::EIO),
                }
            }
            if entries[1].revents & POLLOUT != 0 {
                match check(raw::write(1, &output[..(LENGTH - tx).min(output.len())])) {
                    Ok(n) if n != 0 => tx += n as usize,
                    Err(Errno::EAGAIN | Errno::EINTR) => {}
                    _ => return Err(Errno::EIO),
                }
            }
        }
        Ok(())
    })();
    descriptor::set_nonblocking(0, false)?;
    termios.set_flushing(0)?;
    result?;
    println!();
    println!("relay done");
    Ok(())
}

pub fn run(window: bool) -> i32 {
    let result = if window {
        window_check()
    } else {
        relay_check()
    };
    if let Err(error) = result {
        eprintln!("usertest: ssh fixture ({error})");
        1
    } else {
        0
    }
}
