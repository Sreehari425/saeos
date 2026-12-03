//! Verify a single card with two heads through the GPU-scoped modesetting ABI.

use super::fail;
use libsaeos::descriptor::{POLLERR, POLLIN, PollFd, poll};
use libsaeos::display::{Display, GpuDisplay, GpuUpdate, MappedBuffer, abi};
use libsaeos::fb::Framebuffer;
use libsaeos::prelude::*;
use libsaeos::{Errno, fs, process, raw, time};

const GPU: &str = "/dev/gpu/0/modeset";
const GPU_B: &str = "/dev/gpu/1/modeset";

fn verify(condition: bool, what: &[u8]) {
    if !condition {
        fail(181, what);
    }
}

fn mark(stage: &str) {
    println!("usertest: gpu modeset {stage}");
    time::sleep(500 * time::NANOS_PER_MILLISECOND);
}

fn paint(fb: &mut Framebuffer, color: u32) {
    fb.fill_rect(0, 0, fb.width, fb.height, color);
    fb.present(0, 0, fb.width, fb.height).unwrap();
}

fn pixel(mapping: &MappedBuffer) -> u32 {
    unsafe { mapping.as_ptr().cast::<u32>().read_volatile() }
}

fn buffer(gpu: &GpuDisplay, output: u32, mode: u32, color: u32) -> (GpuUpdate, MappedBuffer) {
    let buffer = gpu.allocate(output, mode).unwrap();
    verify(
        buffer.output == output && buffer.info.mode.id == mode,
        b"allocated buffer identity",
    );
    let mut mapping = gpu.map_buffer(buffer.info.handle).unwrap();
    mapping.fill(color);
    (
        GpuUpdate {
            output,
            mode,
            buffer: buffer.info.handle,
        },
        mapping,
    )
}

fn run_modetest(args: &[&str]) {
    match process::fork().unwrap() {
        process::Fork::Child => {
            process::exec("/bin/modetest", args, &[]);
            process::exit(1);
        }
        process::Fork::Parent(pid) => {
            let (_, status) = process::wait(Some(pid)).unwrap();
            verify(status.success(), b"modetest GPU command");
        }
    }
}

pub(super) fn run(test: Option<&[u8]>) -> i32 {
    let metadata = fs::metadata(GPU).unwrap();
    verify(
        metadata.uid == 0 && metadata.mode == 0o600,
        b"GPU node starts root-only",
    );
    let gpu = GpuDisplay::open(GPU).unwrap();
    let query = GpuDisplay::open_query(GPU).unwrap();
    let other = GpuDisplay::open_query(GPU_B).unwrap();
    let info = query.info().unwrap();
    let other_info = other.info().unwrap();
    verify(
        info.index == 0 && info.pci == Some((0, 5, 0)) && info.output_count == 2,
        b"card A enumeration",
    );
    verify(
        other_info.index == 1 && other_info.pci == Some((0, 6, 0)) && other_info.output_count == 1,
        b"card B enumeration",
    );
    let head_a = query.output(0).unwrap();
    let head_b = query.output(1).unwrap();
    let head_c = other.output(0).unwrap();
    verify(
        (head_a.id, head_b.id, head_c.id) == (0, 1, 0),
        b"IDs are local to each GPU",
    );
    let indexes = (head_a.info.index, head_b.info.index, head_c.info.index);
    if test == Some(b"boot") || test == Some(b"pci") {
        let expected = if test == Some(b"boot") {
            (1, 2, 3)
        } else {
            (1, 2, 0)
        };
        verify(
            indexes == expected,
            b"GPU numbering is independent of primary framebuffer",
        );
        println!("usertest: gpu modeset PASS");
        return 0;
    }
    verify(indexes == (0, 1, 2), b"default framebuffer numbering");
    verify(
        query.claim(&[0]) == Err(Errno::EBADF),
        b"read-only claim rejected",
    );
    let default_a = gpu.mode(0, 0).unwrap();
    let default_b = gpu.mode(1, 0).unwrap();
    verify(
        (default_a.width, default_a.height) == (1024, 768),
        b"boot geometry of head A",
    );
    verify(
        (default_b.width, default_b.height) == (800, 600),
        b"boot geometry of head B",
    );
    let wide = (0..head_a.info.mode_count)
        .find(|&id| {
            let mode = gpu.mode(0, id).unwrap();
            (mode.width, mode.height) == (1280, 720)
        })
        .unwrap();

    let mut legacy_a = Framebuffer::open_path("/dev/fb0").unwrap();
    let mut legacy_b = Framebuffer::open_path("/dev/fb1").unwrap();
    let mut legacy_c = Framebuffer::open_path("/dev/fb2").unwrap();
    paint(&mut legacy_a, 0xffffff);
    paint(&mut legacy_b, 0x0000ff);
    paint(&mut legacy_c, 0xcc6600);
    drop(legacy_b);
    verify(
        gpu.claim(&[1, 0]) == Err(Errno::EBUSY),
        b"legacy conflict rejects whole claim",
    );
    let alias = Display::open("/dev/display1").unwrap();
    alias.acquire().unwrap();
    drop(legacy_a);
    verify(
        gpu.claim(&[0, 1]) == Err(Errno::EBUSY),
        b"per-output conflict rejects whole claim",
    );
    let can_open_a = Framebuffer::open_path("/dev/fb0").unwrap();
    drop(can_open_a);
    alias.release().unwrap();
    verify(
        gpu.claim(&[0, 2]) == Err(Errno::EINVAL),
        b"unavailable output rejects claim",
    );
    gpu.claim(&[0, 1]).unwrap();
    verify(
        alias.acquire() == Err(Errno::EBUSY),
        b"GPU claim blocks per-output acquire",
    );
    verify(
        Framebuffer::open_path("/dev/fb0").err() == Some(Errno::EBUSY),
        b"GPU claim blocks legacy open on A",
    );
    verify(
        Framebuffer::open_path("/dev/fb1").err() == Some(Errno::EBUSY),
        b"GPU claim blocks legacy open on B",
    );
    let competitor = GpuDisplay::open(GPU).unwrap();
    verify(
        competitor.claim(&[1]) == Err(Errno::EBUSY),
        b"second GPU session cannot take a claimed head",
    );

    let (new_a, wide_mapping) = buffer(&gpu, 0, wide, 0xffff00);
    let (new_b, _) = buffer(&gpu, 1, 0, 0x00ff00);
    let updates = [new_a, new_b];
    gpu.test_commit(&updates).unwrap();
    verify(
        gpu.read_completion() == Err(Errno::EAGAIN),
        b"test-only leaves event slot empty",
    );
    verify(
        gpu.test_commit(&[new_a, new_a]) == Err(Errno::EINVAL),
        b"duplicate updates rejected",
    );

    if test == Some(b"fault") {
        verify(
            gpu.commit(&updates, 1) == Err(Errno::EIO),
            b"second head malformed completion",
        );
        verify(
            gpu.read_completion() == Err(Errno::EIO),
            b"failed batch has no success event",
        );
        let mut fd = [PollFd::new(gpu.fd() as i32, POLLIN)];
        verify(
            poll(&mut fd, 0) == Ok(1) && fd[0].revents == POLLERR,
            b"failed batch readiness",
        );
        for ordinal in 0..2 {
            let output = query.output(ordinal).unwrap().info;
            verify(
                output.current_mode == 0 && output.capabilities & abi::CAP_FAILED != 0,
                b"whole failed card, no new state",
            );
        }
        verify(
            gpu.release() == Err(Errno::EIO),
            b"failed release drops claim",
        );
        verify(pixel(&wide_mapping) == 0xffff00, b"reset preserves mapping");
        paint(&mut legacy_c, 0x9966ff);
        mark("fault isolated");
    } else if test == Some(b"reserve") {
        verify(
            gpu.commit(&updates, 1) == Err(Errno::ENOMEM),
            b"second new backing allocation failure",
        );
        verify(
            gpu.read_completion() == Err(Errno::EAGAIN),
            b"reservation failure has no event",
        );
        verify(
            query.output(0).unwrap().info.current_mode == 0,
            b"reservation failure preserves state",
        );
        mark("reserve preserved");
        gpu.commit(&updates, 2).unwrap();
        verify(
            gpu.wait_completion().unwrap().cookie == 2,
            b"retry after reservation failure",
        );
        mark("reserve retry");
    } else {
        let (old_a, legacy_size_mapping) = buffer(&gpu, 0, 0, 0xff0000);
        let (old_b, _) = buffer(&gpu, 1, 0, 0x0000ff);
        gpu.commit(&[old_a, old_b], 41).unwrap();
        verify(
            gpu.commit(&updates, 42) == Err(Errno::EAGAIN),
            b"one unread batch event",
        );
        let event = gpu.wait_completion().unwrap();
        verify(
            event.cookie == 41 && event.outputs.len() == 2,
            b"initial event cookie and length",
        );
        verify(
            event.outputs[0].output == 0
                && event.outputs[0].buffer == old_a.buffer
                && event.outputs[0].retired.is_none()
                && event.outputs[1].output == 1
                && event.outputs[1].buffer == old_b.buffer
                && event.outputs[1].retired.is_none(),
            b"initial event entries",
        );
        verify(
            gpu.destroy(old_a.buffer) == Err(Errno::EBUSY),
            b"active buffer cannot be destroyed",
        );
        mark("baseline");
        let invalid_b = GpuUpdate {
            mode: u32::MAX,
            ..new_b
        };
        verify(
            gpu.commit(&[new_a, invalid_b], 42) == Err(Errno::EINVAL),
            b"invalid second entry",
        );
        let foreign_b = GpuUpdate {
            buffer: new_a.buffer,
            ..new_b
        };
        verify(
            gpu.commit(&[new_a, foreign_b], 42) == Err(Errno::ENOENT),
            b"buffer cannot cross heads",
        );
        verify(
            gpu.read_completion() == Err(Errno::EAGAIN),
            b"invalid batch has no event",
        );
        mark("invalid preserved");

        gpu.commit(&updates, u64::MAX - 3).unwrap();
        let event = gpu.wait_completion().unwrap();
        verify(
            event.cookie == u64::MAX - 3 && event.outputs.len() == 2,
            b"batch event and 64-bit cookie",
        );
        verify(
            event.outputs[0].output == 0
                && event.outputs[0].buffer == new_a.buffer
                && event.outputs[0].retired == Some(old_a.buffer)
                && event.outputs[1].output == 1
                && event.outputs[1].buffer == new_b.buffer
                && event.outputs[1].retired == Some(old_b.buffer),
            b"batch retired both buffers",
        );
        verify(
            query.output(0).unwrap().info.current_mode == wide
                && query.output(1).unwrap().info.current_mode == 0,
            b"publish batch state together",
        );
        mark("flipped");

        gpu.destroy(old_a.buffer).unwrap();
        match process::fork().unwrap() {
            process::Fork::Child => {
                assert_eq!(raw::close(gpu.fd()), 0);
                process::exit(i32::from(pixel(&legacy_size_mapping) != 0xff0000));
            }
            process::Fork::Parent(pid) => {
                verify(
                    process::wait(Some(pid)).unwrap().1.success(),
                    b"fork mapping survives handle destruction and close",
                );
            }
        }
        let duplicate = raw::dup2(gpu.fd(), 31);
        verify(duplicate == 31, b"duplicate GPU descriptor");
        drop(gpu);
        verify(
            competitor.claim(&[0]) == Err(Errno::EBUSY),
            b"duplicate retains output claims",
        );
        verify(raw::close(31) == 0, b"close last GPU descriptor");
        verify(
            pixel(&wide_mapping) == 0xffff00,
            b"mapping lives beyond session",
        );
        verify(
            query.output(0).unwrap().info.current_mode == 0,
            b"last close restores boot mode",
        );
        mark("restored");

        // Both fds start allocating handles at 1. A release on head 0
        // must leave the other session's scanout and GPU resource alone.
        competitor.claim(&[0]).unwrap();
        alias.acquire().unwrap();
        let (only_a, _) = buffer(&competitor, 0, wide, 0x00ffff);
        let alias_buffer = alias.allocate(0).unwrap().handle;
        alias.map_buffer(alias_buffer).unwrap().fill(0xff00ff);
        verify(
            only_a.buffer == alias_buffer,
            b"exercise equal handles from separate sessions",
        );
        competitor.commit(&[only_a], 7).unwrap();
        competitor.wait_completion().unwrap();
        alias.commit(0, alias_buffer, 8).unwrap();
        verify(
            alias.wait_completion().unwrap().cookie == 8,
            b"per-output ABI still works on sibling head",
        );
        competitor.release().unwrap();
        mark("one released");
        alias.release().unwrap();
        run_modetest(&["modetest", "--list-gpus"]);
        run_modetest(&[
            "modetest",
            "--gpu",
            GPU,
            "--set",
            "0:1280x720",
            "--set",
            "1:800x600",
            "--frames",
            "2",
        ]);
    }
    println!("usertest: gpu modeset PASS");
    0
}
