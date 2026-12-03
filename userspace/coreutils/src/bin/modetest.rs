//! Enumerate displays or exercise native modesetting and buffer flips.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::display::{Display, abi};
use libsaeos::prelude::*;
use libsaeos::{Args, Errno, Result, entry, time};

entry!(main);

fn main(_args: Args) -> i32 {
    let args = coreutils::arguments();
    if let ["--list"] = args.as_slice() {
        return match list() {
            Ok(()) => 0,
            Err(error) => coreutils::report("modetest", "/dev", error),
        };
    }
    if let ["--device", path, "--mode", mode, "--frames", frames] = args.as_slice()
        && let Some((width, height)) = mode.split_once('x')
        && let (Ok(width), Ok(height), Ok(frames)) = (width.parse(), height.parse(), frames.parse())
        && width != 0
        && height != 0
        && frames != 0
    {
        return match draw(path, width, height, frames) {
            Ok(()) => 0,
            Err(error) => coreutils::report("modetest", path, error),
        };
    }
    eprintln!("usage: modetest --list | --device PATH --mode WIDTHxHEIGHT --frames N");
    2
}

fn list() -> Result<()> {
    let mut found = false;
    let mut denied = false;
    for index in 0.. {
        let path = alloc::format!("/dev/display{index}");
        let display = match Display::open_query(&path) {
            Ok(display) => display,
            Err(Errno::ENOENT) => break,
            Err(Errno::EACCES) => {
                coreutils::report("modetest", &path, Errno::EACCES);
                denied = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        found = true;
        let info = display.output()?;
        print!("{path} {}", info.name());
        if let Some((bus, device, function)) = info.pci {
            print!(" {bus:02x}:{device:02x}.{function:x}");
        }
        if info.capabilities & abi::CAP_FAILED != 0 {
            print!(" [failed]");
        }
        if info.capabilities & abi::CAP_VIRGL != 0 {
            print!(" [VirGL]");
        }
        if !info.supports_modeset() {
            print!(" [fixed]");
        }
        println!();
        for id in 0..info.mode_count {
            let mode = display.mode(id)?;
            let marker = if info.current_mode == id { '*' } else { ' ' };
            println!("  {marker} {}x{}", mode.width, mode.height);
        }
    }
    if !found && !denied {
        println!("No displays");
    }
    Ok(())
}

fn draw(path: &str, width: u32, height: u32, frames: u64) -> Result<()> {
    let display = Display::open(path)?;
    let info = display.output()?;
    let mut selected = None;
    for id in 0..info.mode_count {
        let mode = display.mode(id)?;
        if (mode.width, mode.height) == (width, height) {
            selected = Some(id);
            break;
        }
    }
    let mode = selected.ok_or(Errno::EINVAL)?;
    display.acquire()?;
    let mut first = display.map_buffer(display.allocate(mode)?.handle)?;
    let mut second = display.map_buffer(display.allocate(mode)?.handle)?;
    first.fill(0x485cca);
    second.fill(0x369461);
    let handles = [first.info().handle, second.info().handle];
    display.test_commit(mode, handles[0])?;
    for frame in 0..frames {
        display.commit(mode, handles[(frame % 2) as usize], frame)?;
        display.wait_completion()?;
        time::sleep(time::NANOS_PER_SECOND / 4);
    }
    display.release()?;
    println!("modetest: {path} {width}x{height}, presented {frames} frames");
    Ok(())
}
