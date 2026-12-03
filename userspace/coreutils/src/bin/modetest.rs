//! Enumerate displays or exercise native modesetting and buffer flips.

#![no_std]
#![no_main]

extern crate alloc;

use libsaeos::display::{Display, GpuDisplay, GpuUpdate, Mode, abi};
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
    if let ["--list-gpus"] = args.as_slice() {
        return match list_gpus() {
            Ok(()) => 0,
            Err(error) => coreutils::report("modetest", "/dev/gpu", error),
        };
    }
    if let ["--gpu", path, settings @ .., "--frames", frames] = args.as_slice()
        && let Ok(frames) = frames.parse::<u64>()
        && frames != 0
    {
        return match draw_gpu(path, settings, frames) {
            Ok(()) => 0,
            Err(error) => coreutils::report("modetest", path, error),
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
    eprintln!("usage: modetest --list | --list-gpus");
    eprintln!("       modetest --device PATH --mode WIDTHxHEIGHT --frames N");
    eprintln!("       modetest --gpu PATH --set OUTPUT:WIDTHxHEIGHT [--set ...] --frames N");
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
    let mode = find_mode(info.mode_count, width, height, |id| display.mode(id))?;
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

fn find_mode(
    count: u32,
    width: u32,
    height: u32,
    mut query: impl FnMut(u32) -> Result<Mode>,
) -> Result<u32> {
    for id in 0..count {
        let mode = query(id)?;
        if (mode.width, mode.height) == (width, height) {
            return Ok(id);
        }
    }
    Err(Errno::EINVAL)
}

fn list_gpus() -> Result<()> {
    let mut found = false;
    let mut denied = false;
    for index in 0.. {
        let path = alloc::format!("/dev/gpu/{index}/modeset");
        let gpu = match GpuDisplay::open_query(&path) {
            Ok(gpu) => gpu,
            Err(Errno::ENOENT) => break,
            Err(Errno::EACCES) => {
                coreutils::report("modetest", &path, Errno::EACCES);
                denied = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        found = true;
        let info = gpu.info()?;
        print!("{path} {}", info.name());
        if let Some((bus, device, function)) = info.pci {
            print!(" {bus:02x}:{device:02x}.{function:x}");
        }
        if info.capabilities & abi::CAP_VIRGL != 0 {
            print!(" [VirGL]");
        }
        if info.capabilities & abi::CAP_FAILED != 0 {
            print!(" [failed]");
        }
        println!();
        for ordinal in 0..info.output_count {
            let output = gpu.output(ordinal)?;
            println!("  output {} (/dev/display{})", output.id, output.info.index);
            for id in 0..output.info.mode_count {
                let mode = gpu.mode(output.id, id)?;
                let marker = if output.info.current_mode == id {
                    '*'
                } else {
                    ' '
                };
                println!("    {marker} {}x{}", mode.width, mode.height);
            }
        }
    }
    if !found && !denied {
        println!("No GPUs");
    }
    Ok(())
}

fn draw_gpu(path: &str, settings: &[&str], frames: u64) -> Result<()> {
    const COLORS: [[u32; 2]; 3] = [
        [0x485cca, 0x369461],
        [0xce6931, 0x993390],
        [0x518688, 0x9d8139],
    ];
    let (settings, rest) = settings.as_chunks::<2>();
    if !rest.is_empty() || settings.is_empty() || settings.len() > abi::GPU_MAX_OUTPUTS {
        return Err(Errno::EINVAL);
    }
    let gpu = GpuDisplay::open(path)?;
    let count = gpu.info()?.output_count;
    let mut selected = alloc::vec::Vec::new();
    for [flag, setting] in settings {
        if *flag != "--set" {
            return Err(Errno::EINVAL);
        }
        let (head, size) = setting.split_once(':').ok_or(Errno::EINVAL)?;
        let (width, height) = size.split_once('x').ok_or(Errno::EINVAL)?;
        let head: u32 = head.parse().map_err(|_| Errno::EINVAL)?;
        let width = width.parse().map_err(|_| Errno::EINVAL)?;
        let height = height.parse().map_err(|_| Errno::EINVAL)?;
        if selected.iter().any(|&(other, _)| other == head) {
            return Err(Errno::EINVAL);
        }
        let mut output = None;
        for ordinal in 0..count {
            let candidate = gpu.output(ordinal)?;
            if candidate.id == head {
                output = Some(candidate.info);
                break;
            }
        }
        let output = output.ok_or(Errno::EINVAL)?;
        let mode = find_mode(output.mode_count, width, height, |id| gpu.mode(head, id))?;
        selected.push((head, mode));
    }
    let heads: alloc::vec::Vec<_> = selected.iter().map(|&(head, _)| head).collect();
    gpu.claim(&heads)?;
    let mut batches = [alloc::vec::Vec::new(), alloc::vec::Vec::new()];
    for (index, &(head, mode)) in selected.iter().enumerate() {
        for (batch, color) in batches.iter_mut().zip(COLORS[index % COLORS.len()]) {
            let buffer = gpu.allocate(head, mode)?.info.handle;
            gpu.map_buffer(buffer)?.fill(color);
            batch.push(GpuUpdate {
                output: head,
                mode,
                buffer,
            });
        }
    }
    gpu.test_commit(&batches[0])?;
    for frame in 0..frames {
        gpu.commit(&batches[(frame % 2) as usize], frame)?;
        gpu.wait_completion()?;
        time::sleep(time::NANOS_PER_SECOND / 4);
    }
    gpu.release()?;
    println!(
        "modetest: {path}, presented {frames} batches on {} outputs",
        heads.len()
    );
    Ok(())
}
