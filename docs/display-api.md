# SaeOS native display API

A display server uses `/dev/displayN` to discover an output, acquire it,
choose a resolution, and present CPU-drawn scanout buffers. Each node uses
the same boot index as its legacy `/dev/fbN` counterpart. The number remains
fixed until reboot, including after a driver failure. The API is version 1
of the SaeOS display ABI.

## Adapters and permissions

- VirtIO-GPU 2D and VirtIO-GPU with VirGL support modesetting. Their mode list
  starts with the boot mode and adds 1024×768 and 1280×720, removing
  duplicates. Mode IDs are zero-based indices local to the output.
- UEFI GOP and BIOS Bochs VBE expose one fixed legacy framebuffer mode.
  Query them through the display node and use the corresponding framebuffer
  node to draw. The console's existing handoff still applies to framebuffer
  opens. In BIOS, the reported graphics mode is the mode used when the
  framebuffer is opened.
- `/dev/displayN` starts at mode `0600`, owned by root. A device policy
  entry such as `/dev/display0 video 0660` in `/etc/saeos/devices` grants
  access to the `video` group. Existing framebuffer permissions are
  independent of this rule.
- Read-only descriptors support queries. Use a read-write descriptor to
  acquire an output. While acquired, other sessions can still query it,
  and neither another native session nor a legacy framebuffer opener can
  take control. Acquiring an output with any legacy framebuffer handle
  open also returns `EBUSY`. A forked or duplicated descriptor shares the
  original session, so process exit releases it only after its last
  descriptor closes.
- Release discards the session's buffer handles and unread completion,
  then hands scanout back to the legacy framebuffer and its most recently
  submitted image on a healthy adapter. Acquiring an independent output
  leaves the boot console drawing. Other adapters keep their own owners
  and modes.

## Rust API

Use `libsaeos::display::Display`. Open with `open_query` or `open`, then
call `output` and `mode` to choose an output and mode. `allocate` returns a
`BufferInfo`. `map_buffer` returns a `MappedBuffer` that unmaps on drop.
Use `fill` for a uniform frame, or use `as_ptr` with the returned stride and
pixel format to draw your own pixels. Finish writes before committing the
buffer. `test_commit` validates the mode and buffer, while `commit` actually
presents it. Use `read_completion`, `wait_completion`, or poll `fd()` along
with the rest of your display server's descriptors. The wrappers open
descriptors close-on-exec and nonblocking.

This example finds a 1280×720 mode, displays two different buffers and waits
for each completion before releasing the output.

```rust
use libsaeos::{Errno, Result, display::Display, time};

fn show_frames() -> Result<()> {
    let display = Display::open("/dev/display0")?;
    let info = display.output()?;
    let mut selected = None;
    for id in 0..info.mode_count {
        let mode = display.mode(id)?;
        if (mode.width, mode.height) == (1280, 720) {
            selected = Some(id);
            break;
        }
    }
    let mode = selected.ok_or(Errno::EINVAL)?;
    display.acquire()?;

    let first = display.allocate(mode)?;
    let second = display.allocate(mode)?;
    let mut a = display.map_buffer(first.handle)?;
    let mut b = display.map_buffer(second.handle)?;
    a.fill(0x485cca);
    b.fill(0x369461);

    display.test_commit(mode, first.handle)?;
    display.commit(mode, first.handle, 1)?;
    display.wait_completion()?;
    time::sleep(time::NANOS_PER_SECOND);
    display.commit(mode, second.handle, 2)?;
    let completion = display.wait_completion()?;
    assert_eq!(completion.retired, Some(first.handle));

    display.destroy(first.handle)?;
    time::sleep(time::NANOS_PER_SECOND);
    display.release()
}
```

## Raw ioctl ABI

The third ioctl argument points to the start of the specified fixed-width
record. All numeric fields are little-endian. The kernel copies inputs and
outputs by value. Pass zero for the argument to requests with no record.
The return value is zero on success except for `ALLOCATE`, which returns
the new nonzero handle. The record fields in each row are ordered by byte
offset, with no implicit padding.

| Request | Number | Record | Fields and behavior |
| --- | --- | --- | --- |
| `GET_OUTPUT` | `0x80404700` | 64 bytes out | Eight `u32` fields for ABI version, output index, capabilities, PCI address, mode count, current mode ID, name length in bytes, and reserved zero. A 32-byte driver name follows, zero-padded. |
| `GET_MODE` | `0xc0144701` | 20 bytes in/out | Pass the mode ID in the first `u32`. Returns five `u32` fields for mode ID, width, height, stride in bytes, and pixel format. |
| `ACQUIRE` | `0x00004702` | None | Acquire exclusive control for this open session. |
| `RELEASE` | `0x00004703` | None | Restore legacy scanout and discard the session's buffers and event. |
| `ALLOCATE` | `0x40044704` | 4 bytes in | Pass the mode ID as a `u32`. The ioctl result is the handle. |
| `GET_BUFFER` | `0xc0284705` | 40 bytes in/out | Pass the handle in the first `u32`. Returns six `u32` fields for handle, mode ID, width, height, stride, and format, followed by two `u64` fields for byte size and mmap offset. |
| `DESTROY` | `0x40044706` | 4 bytes in | Pass the handle as a `u32`. This removes the handle and releases its device resources. Existing mappings remain valid. |
| `COMMIT` | `0x40184707` | 24 bytes in | Four `u32` fields for mode ID, buffer handle, flags, and reserved zero, followed by a `u64` cookie. Flags are zero to apply or 1 to test only. |

Capability bits are 1 for modesetting, 2 for the boot console framebuffer,
4 for VirGL, and 8 for a failed adapter. The PCI address is
`(bus << 16) | (device << 8) | function`, or `0xffffffff` when unavailable.

Pixel format 1 is BGRX8888, with B, G, R, unused byte order. Pixel format 2
is RGBX8888, with R, G, B, unused byte order. Both store four bytes per
pixel. The unused byte has no alpha semantics. Use the reported stride to
advance between rows.

### Mappings and completion

- Call `mmap` with `MAP_SHARED`, the exact returned offset, and a length up
  to the page-rounded buffer size. Executable mappings are rejected.
  Mappings share their pixels across fork and remain valid after handle
  destruction, release, and descriptor close. Mapped pages stay charged to
  the output until the last reference is gone. V1 allows 16 buffer handles
  per session and 128 MiB of CPU backing charged per output, rounded to
  allocation block sizes.
- Applied commits synchronously upload the entire frame. A successful
  commit queues one completion. `poll` returns `POLLIN` while it is queued.
  Read at least 16 bytes to consume it. The record is the `u64` cookie,
  the `u32` submitted handle, and the `u32` retired handle, or zero if
  there was no previous buffer or the same buffer was submitted again.
  A test-only commit leaves the visible mode and event queue alone. A
  session that releases its output reports `POLLHUP` until it acquires
  control again.
- Consume the pending event before submitting the next applied commit.
  Completion reports that the device has finished the update and a
  retired buffer can be reused. It carries no refresh timestamp or vblank
  guarantee. Destroying the currently active handle returns `EBUSY`.
- Boot framebuffer geometry and old mappings stay fixed while native
  modes change. On VirtIO, stale legacy mappings address the old CPU
  staging area and cannot write to the native scanout.

### Errors

| Error | Meaning |
| --- | --- |
| `EBADF` | Descriptor access mode does not permit the ioctl. |
| `EACCES` | Device permissions deny opening, or the session lacks output ownership for the operation. |
| `EBUSY` | A legacy or native session owns the output, or a buffer being destroyed is still active. |
| `EINVAL` | Bad mode ID, buffer-mode mismatch, invalid flags, bad mapping bounds or record size. |
| `ENOENT` | Unknown or destroyed buffer handle in this session. |
| `ENOSPC` | Handle or backing budget reached. |
| `ENOMEM` | Kernel could not allocate memory or device backing. |
| `EAGAIN` | The completion slot is full, or a nonblocking read has no completion. |
| `EOPNOTSUPP` | The output provides only legacy framebuffer control. |
| `EFAULT` | A userspace record pointer could not be read or written. |
| `EIO` | The adapter stopped responding or returned an invalid completion. |

A failed adapter remains enumerable with the failure capability set.
Presentation returns `EIO` and event polling reports `POLLERR`. Other
adapters and existing CPU mappings remain usable.

## Try it in QEMU

Run `make dev-gpu` for UEFI or `make dev-gpu-bios` for BIOS. Select the
VirtIO output in the QEMU display window. By default, display 0 is the
plain VirtIO-GPU, display 1 is the VirGL adapter, and display 2 is the
boot display.

```sh
modetest --list
modetest --device /dev/display0 --mode 1280x720 --frames 24
modetest --device /dev/display1 --mode 1024x768 --frames 24
```

Run `make modeset-test` for the headless BIOS and UEFI tests or
`make virtio-gpu-virgl-test` with a host OpenGL display backend to verify
modesetting and offscreen 3D pixel readback on the VirGL adapter. The GL
test checks the host scanout trace and guest completions. The headless
2D test verifies the actual scanout pixels at each resolution.
