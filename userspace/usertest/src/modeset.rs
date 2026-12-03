//! Exercise the native display ABI from ring 3.

use super::fail;
use libsaeos::descriptor::{POLLERR, POLLHUP, POLLIN, PollFd, poll};
use libsaeos::display::{Display, MappedBuffer, abi};
use libsaeos::fb::Framebuffer;
use libsaeos::prelude::*;
use libsaeos::{Errno, process, raw, time};

fn verify(condition: bool, what: &[u8]) {
    if !condition {
        fail(180, what);
    }
}

fn mark(stage: &str) {
    println!("usertest: modeset {stage}");
    time::sleep(500 * time::NANOS_PER_MILLISECOND);
}

fn run_modetest(args: &[&str]) {
    match process::fork().unwrap() {
        process::Fork::Child => {
            process::exec("/bin/modetest", args, &[]);
            process::exit(1);
        }
        process::Fork::Parent(pid) => {
            let (_, status) = process::wait(Some(pid)).unwrap();
            verify(status.success(), b"modetest command");
        }
    }
}

fn paint(framebuffer: &mut Framebuffer, rgb: u32) {
    let (width, height) = (framebuffer.width, framebuffer.height);
    framebuffer.fill_rect(0, 0, width, height, rgb);
    framebuffer.present(0, 0, width, height).unwrap();
}

fn pixel(mapping: &MappedBuffer, offset: usize) -> u32 {
    unsafe { mapping.as_ptr().add(offset).cast::<u32>().read_volatile() }
}

fn mode_id(display: &Display, width: u32, height: u32) -> u32 {
    (0..display.output().unwrap().mode_count)
        .find(|&id| {
            let mode = display.mode(id).unwrap();
            (mode.width, mode.height) == (width, height)
        })
        .unwrap()
}

fn holds_mapping_after_fork(mapping: &MappedBuffer, display: &Display) {
    // The second page survives a protection split. A forked child can
    // unmap a different split and close its descriptor without freeing it.
    let address = mapping.as_ptr() as u64;
    verify(
        libsaeos::mprotect(address + 4096, 4096, raw::PROT_READ) == 0,
        b"protect middle of scanout mapping",
    );
    match process::fork().unwrap() {
        process::Fork::Child => {
            assert_eq!(raw::close(display.fd()), 0);
            assert_eq!(raw::munmap(address, 4096), 0);
            process::exit(i32::from(pixel(mapping, 4096) != 0xff0000));
        }
        process::Fork::Parent(pid) => {
            let (_, status) = process::wait(Some(pid)).unwrap();
            verify(
                status.success(),
                b"inherited mapping after handle removal, split and close",
            );
            verify(
                pixel(mapping, 0) == 0xff0000,
                b"child unmap changed parent mapping",
            );
        }
    }
}

fn check_cleanup(display: &Display, mode: u32) {
    // With mappings live, closing the handle must leave the per-output
    // allocation charge in place. Releasing the pages must return that budget.
    let mut held = alloc::vec::Vec::new();
    loop {
        let allocated = display.allocate(mode);
        let buffer = match allocated {
            Ok(buffer) => buffer,
            Err(Errno::ENOSPC) => break,
            Err(error) => panic!("allocate while checking buffer quota: {error}"),
        };
        let map = display.map_buffer(buffer.handle).unwrap();
        display.destroy(buffer.handle).unwrap();
        held.push(map);
        verify(held.len() <= 64, b"quota for mappings without handles");
    }
    verify(held.len() >= 2, b"budget for two live buffers");
    for map in &held {
        verify(pixel(map, 0) == 0, b"zeroed separate backing");
    }
    drop(held);
    let buffer = display.allocate(mode).unwrap();
    display.destroy(buffer.handle).unwrap();
}

pub(super) fn run(test: Option<&[u8]>) -> i32 {
    let gl = test == Some(b"virgl");
    let fault = test == Some(b"fault");
    let (node, other_node, legacy_node, other_legacy) = if gl {
        ("/dev/display1", "/dev/display0", "/dev/fb1", "/dev/fb0")
    } else {
        ("/dev/display0", "/dev/display1", "/dev/fb0", "/dev/fb1")
    };
    let query = Display::open_query(node).unwrap();
    let info = query.output().unwrap();
    verify(
        info.pci == Some((0, if gl { 6 } else { 5 }, 0)),
        b"display numbering",
    );
    verify(
        info.supports_modeset() && (info.capabilities & abi::CAP_VIRGL != 0) == gl,
        b"display capabilities",
    );
    verify(
        query.acquire() == Err(Errno::EBADF),
        b"read-only device cannot acquire",
    );
    let boot = Display::open("/dev/display2").unwrap();
    let boot_info = boot.output().unwrap();
    verify(
        boot_info.mode_count == 1 && boot_info.capabilities == abi::CAP_CONSOLE,
        b"boot display is a fixed mode",
    );
    verify(
        boot.acquire() == Err(Errno::EOPNOTSUPP),
        b"boot graphics remain on fbdev",
    );

    let display = Display::open(node).unwrap();
    let competitor = Display::open(node).unwrap();
    let other = Display::open(other_node).unwrap();
    let mut other_fb = Framebuffer::open_path(other_legacy).unwrap();
    paint(&mut other_fb, 0x0000ff);
    verify(
        other.acquire() == Err(Errno::EBUSY),
        b"legacy ownership on second GPU",
    );

    let small = mode_id(&display, 1024, 768);
    let wide = mode_id(&display, 1280, 720);
    if !fault {
        let mut fb = Framebuffer::open_path(legacy_node).unwrap();
        verify(
            display.acquire() == Err(Errno::EBUSY),
            b"legacy handle blocks native acquisition",
        );
        paint(&mut fb, 0xffffff);
        drop(fb);
    }
    display.acquire().unwrap();
    verify(
        competitor.acquire() == Err(Errno::EBUSY),
        b"exclusive native owner",
    );
    verify(
        Framebuffer::open_path(legacy_node).err() == Some(Errno::EBUSY),
        b"native ownership blocks legacy opens",
    );
    verify(
        competitor.allocate(small) == Err(Errno::EACCES),
        b"non-owner cannot allocate",
    );

    let a = display.allocate(wide).unwrap();
    let b = display.allocate(wide).unwrap();
    let c = display.allocate(small).unwrap();
    let mut red = display.map_buffer(a.handle).unwrap();
    let mut green = display.map_buffer(b.handle).unwrap();
    let mut yellow = display.map_buffer(c.handle).unwrap();
    red.fill(0xff0000);
    green.fill(0x00ff00);
    yellow.fill(0xffff00);
    display.test_commit(wide, a.handle).unwrap();
    verify(
        display.read_completion() == Err(Errno::EAGAIN),
        b"test-only creates no event",
    );
    verify(
        query.output().unwrap().current_mode == info.current_mode,
        b"test-only preserves mode",
    );
    if fault {
        verify(
            display.commit(wide, a.handle, 1) == Err(Errno::EIO),
            b"faulted native commit reports EIO",
        );
        verify(
            display.commit(wide, b.handle, 2) == Err(Errno::EIO),
            b"faulted GPU rejects new work",
        );
        verify(
            display.read_completion() == Err(Errno::EIO),
            b"faulted GPU wakes event reader",
        );
        let mut entry = [PollFd::new(display.fd() as i32, POLLIN)];
        verify(
            poll(&mut entry, 0) == Ok(1) && entry[0].revents == POLLERR,
            b"faulted GPU poll",
        );
        verify(
            display.release() == Err(Errno::EIO),
            b"closed failed session releases ownership",
        );
        verify(
            query.output().unwrap().capabilities & abi::CAP_FAILED != 0,
            b"failed output still enumerates",
        );
        verify(
            pixel(&red, 0) == 0xff0000,
            b"failure preserves existing buffer mapping",
        );
        paint(&mut other_fb, 0x00ff00);
        mark("fault isolated");
    } else {
        display.commit(wide, a.handle, 101).unwrap();
        verify(
            display.commit(wide, b.handle, 102) == Err(Errno::EAGAIN),
            b"full event slot blocks commit",
        );
        let mut entry = [PollFd::new(display.fd() as i32, POLLIN)];
        verify(
            poll(&mut entry, 0) == Ok(1) && entry[0].revents == POLLIN,
            b"completion poll readiness",
        );
        let event = display.wait_completion().unwrap();
        verify(
            event.buffer == a.handle && event.cookie == 101 && event.retired.is_none(),
            b"first commit event",
        );
        verify(
            query.output().unwrap().current_mode == wide,
            b"active wide mode visible on query fd",
        );
        verify(
            display.destroy(a.handle) == Err(Errno::EBUSY),
            b"active scanout is pinned",
        );
        mark("wide red");
        verify(
            display.commit(small, b.handle, 102) == Err(Errno::EINVAL),
            b"mode and buffer mismatch",
        );
        verify(
            display.commit(u32::MAX, b.handle, 102) == Err(Errno::EINVAL),
            b"unknown mode",
        );
        verify(
            display.read_completion() == Err(Errno::EAGAIN),
            b"invalid commit creates no event",
        );
        verify(
            query.output().unwrap().current_mode == wide,
            b"invalid commit preserves current mode",
        );
        mark("invalid preserved");
        display.commit(wide, b.handle, 103).unwrap();
        let event = display.wait_completion().unwrap();
        verify(
            event.buffer == b.handle && event.cookie == 103 && event.retired == Some(a.handle),
            b"flip retires previous buffer",
        );
        display.destroy(a.handle).unwrap();
        verify(
            display.map_buffer(a.handle).err() == Some(Errno::ENOENT),
            b"destroy hides the handle",
        );
        holds_mapping_after_fork(&red, &display);
        paint(&mut other_fb, 0x00ff00);
        mark("wide green");

        display.commit(small, c.handle, 104).unwrap();
        verify(
            display.wait_completion().unwrap().retired == Some(b.handle),
            b"resolution change retires previous buffer",
        );
        verify(
            query.output().unwrap().current_mode == small,
            b"small mode visible on query fd",
        );
        mark("small yellow");
        let duplicate = libsaeos::dup2(display.fd(), 31);
        verify(duplicate == 31, b"duplicate display descriptor");
        drop(display);
        verify(
            query.output().unwrap().current_mode == small,
            b"duplicate keeps ownership",
        );
        verify(
            raw::close(duplicate as u32) == 0,
            b"close final display descriptor",
        );
        verify(
            query.output().unwrap().current_mode == info.current_mode,
            b"last close restores legacy mode",
        );
        verify(
            pixel(&yellow, 0) == 0xffff00,
            b"mapping survives last close",
        );
        mark("legacy restored");
        drop((red, green, yellow));

        // An explicit release restores the legacy scanout even if the fd
        // stays open. The plain run checks the lifetime-based allocation cap.
        competitor.acquire().unwrap();
        if !gl {
            check_cleanup(&competitor, wide);
        }
        let buffer = competitor.allocate(wide).unwrap();
        competitor.commit(wide, buffer.handle, 105).unwrap();
        competitor.release().unwrap();
        verify(
            query.output().unwrap().current_mode == info.current_mode,
            b"explicit release restores mode",
        );
        verify(
            competitor.read_completion() == Err(Errno::EACCES),
            b"release discards unread completion",
        );
        let mut entry = [PollFd::new(competitor.fd() as i32, POLLIN)];
        verify(
            poll(&mut entry, 0) == Ok(1) && entry[0].revents == POLLHUP,
            b"poll wakes after release",
        );
        let fb = Framebuffer::open_path(legacy_node).unwrap();
        verify(
            (fb.width as u32, fb.height as u32) == {
                let boot_mode = query.mode(0).unwrap();
                (boot_mode.width, boot_mode.height)
            },
            b"legacy geometry remains fixed",
        );
        drop(fb);
        if !gl {
            run_modetest(&["modetest", "--list"]);
            run_modetest(&[
                "modetest", "--device", node, "--mode", "1280x720", "--frames", "2",
            ]);
        }
    }
    println!("usertest: modeset PASS");
    0
}
