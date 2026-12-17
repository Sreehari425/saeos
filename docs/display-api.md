# SaeOS native display API

A display server uses `/dev/gpu/N/modeset` to claim several outputs on a
GPU and set their modes or present CPU-drawn buffers in one commit.
`/dev/displayN` controls a single output and uses the same boot index as
its legacy `/dev/fbN` counterpart. Both interfaces use the same output
ownership and keep their numbering for the boot.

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

## GPU-wide modesetting

`/dev/gpu/N/modeset` is a character device owned by root with mode `0600`.
The existing device policy accepts rules such as
`/dev/gpu/0/modeset video 0660` in `/etc/saeos/devices`. Card numbers
are assigned in PCI address order for the boot. `saeos.fb=boot` or a PCI
primary selection can change the per-output indices without changing card
numbers. On a card with several enabled heads, the PCI selection picks
its first head. GOP and Bochs VBE stay available through their per-output
nodes. Read-only GPU descriptors can query the card, outputs, and modes.
Claims and changes require a read-write descriptor.

Use `libsaeos::display::GpuDisplay` to query a GPU and enumerate its outputs.
`output(ordinal)` returns a GPU-local output ID and an `OutputInfo` whose
`index` names the matching `/dev/displayN`. Output IDs are the boot-detected
VirtIO scanout indices and can have gaps. `mode(output_id, mode_id)` uses
mode IDs scoped to that output.

`claim(&[output_id, ...])` adds a set of outputs to the session. A conflict
with a framebuffer opener, a per-output session, or a second GPU session
returns `EBUSY` without changing any claims. The same session can claim
an output it already holds. Therefore, two sessions can drive separate
heads of one card. `release()` or the last descriptor close restores the
previous legacy image on every claimed head and drops the session's handles
and unread event.

Allocate a buffer with `allocate(output_id, mode_id)`. A handle is unique
to the open session and works on its original output and mode. The
per-output limit of 16 handles and 128 MiB of pinned CPU backing applies
to these buffers as well. Use `map_buffer(handle)` to draw and `destroy(handle)`
to release a retired buffer. The mapping can outlive the handle or the
descriptor, including across fork.

Submit a slice of `GpuUpdate { output, mode, buffer }` entries to
`test_commit` or `commit`. Each output may appear once. A test-only commit
checks the batch and leaves scanout and the event slot alone. Apply checks all
entries and reserves guest backing before sending the first device command.
An invalid entry or an unsuccessful guest allocation leaves every output as
it was. After the final fenced update, `read_completion` or `wait_completion`
returns one `GpuCompletion` with the request's cookie and each output's
submitted and retired handles. Drain that event before applying the next
batch. If it is still queued, the next apply returns `EAGAIN`.

VirtIO programs individual heads. A batch can become visible on different
heads at different times. If the device fails during application, the GPU
is reset, the batch returns `EIO` without a success event, and the adapter
stays enumerable with `CAP_FAILED`. Existing mappings and separate GPUs
remain usable. The event reports completion of the update, with no physical
vblank timestamp.

### GPU ioctl records

These requests use the same little-endian encoding as the per-output ABI,
with distinct request numbers. GPU records and events are version 1.
The kernel reads only the selector fields on query input, then writes the
whole reply. The existing word-sized `DESTROY` and argument-free `RELEASE`
requests work on this node with GPU-session semantics.

| Request | Number | Record | Fields and behavior |
| --- | --- | --- | --- |
| `GPU_INFO` | `0x80404710` | 64 bytes out | Eight `u32` values for version, GPU index, capabilities, PCI address, output count, reserved zero, name length, and reserved zero, followed by the driver name in 32 bytes. |
| `GPU_OUTPUT` | `0xc0484711` | 72 bytes in/out | Pass the enumeration ordinal in the first `u32`. Returns local output ID and reserved zero as two `u32` values, followed by the 64-byte `GET_OUTPUT` record for that output. |
| `GPU_MODE` | `0xc0184712` | 24 bytes in/out | Pass output ID and mode ID as the first two `u32` values. The reply is output ID followed by the 20-byte `GET_MODE` record. |
| `GPU_CLAIM` | `0x40044713` | 4 bytes in | Output bitmask as a `u32`, with bit N selecting output ID N. A zero mask or unavailable bit returns `EINVAL`. |
| `GPU_ALLOCATE` | `0x40084714` | 8 bytes in | Two `u32` values for output ID and mode ID. The ioctl return value is the new handle. |
| `GPU_BUFFER` | `0xc0304715` | 48 bytes in/out | Pass the handle in the first `u32`. Returns output ID and reserved zero as two `u32` values, followed by the 40-byte `GET_BUFFER` record. |
| `GPU_COMMIT` | `0x41104716` | 272 bytes in | A `u32` flags field, `u32` entry count, and `u64` cookie, followed by room for 16 entries. Each entry is four `u32` values for output ID, mode ID, handle, and reserved zero. Pass 1–16 entries and use flags zero to apply or 1 to test only. |

GPU completion events are 272 bytes. The header is a `u64` cookie,
`u32` entry count, and `u32` reserved zero. It is followed by room for
16 entries in request order. Each entry is four `u32` values for output
ID, submitted handle, retired handle, and reserved zero. A retired handle
of zero means there was no previous buffer or the same buffer was submitted
again. Each read consumes one complete event. `poll` reports `POLLIN` when
an event is queued, `POLLERR` on device failure, and `POLLHUP` after a healthy
session releases its claims until it claims an output again.

## Try it in QEMU

Run `make dev IMAGE=gpu GPU=virgl` for UEFI or `make dev IMAGE=gpu GPU=virgl BOOT=bios` for BIOS. Select the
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

### Two outputs on one GPU

Enable **Drivers → VirtIO GPU 2D** through `make menuconfig`. This QEMU
11.1 example explicitly enables both heads with their own boot resolutions.
Use `make run BUILD=debug` with the same arguments for UEFI.

```sh
gpu='{"driver":"virtio-gpu-pci","id":"saeos-gpu","disable-legacy":"on","max_outputs":2,"outputs":[{"name":"Head A","xres":1024,"yres":768},{"name":"Head B","xres":800,"yres":600}]}'
make run BOOT=bios BUILD=debug GPU=none CMDLINE='saeos.tty=shared init=/bin/sh' \
  QEMU_ARGS="-vga std -display gtk -device '$gpu'"
```

From the guest shell, list the heads and change head 0 to 1280×720 while
alternating frames on both outputs. Select the VirtIO heads in QEMU's View
menu.

```sh
modetest --list-gpus
modetest --gpu /dev/gpu/0/modeset --set 0:1280x720 --set 1:800x600 --frames 24
```

Run `make gpu-modeset-test` with a QEMU build that supports the `outputs`
property. It captures both heads on BIOS and UEFI before and after an
applied commit, a rejected request, and an allocation failure.
The test also checks recovery from allocation failure and per-GPU isolation
after a malformed completion.

## Asynchronous presentation and output changes

Use `GpuDisplay::topology` to read the host output state and its generation.
After the first snapshot, `POLLPRI` signals a newer generation on that file.
Reading another snapshot acknowledges it. The fixed VirtIO scanout IDs stay
enumerable when disconnected. A connected head exposes its preferred size
through `GPU_HOST_MODE` in addition to its boot mode list. The enabled flag
reports whether a scanout is attached. A newly connected head becomes enabled
after its first modeset or legacy framebuffer present. The preferred mode
ID stays fixed as its geometry changes, so allocate a new buffer when the
preferred geometry changes. Mode information for the current VirtIO backend
contains pixel dimensions. A fixed virtual machine can identify a head by
PCI address and scanout ID.

Pass the snapshot generation to `GpuDisplay::submit` with a batch of frame
updates and output disables. Select an output and a mode again to enable
it. Output arrangement, rotation, scaling, and mirroring are display-server
policy. A stale generation returns `EAGAIN` during validation or in a
completion if it changes after admission. `test_submit` validates without
queuing or applying the transaction.

A GPU admits up to four outstanding transactions including the transaction
being applied. A file also reserves one result slot per accepted submission
until it reads the result. `POLLOUT` means a claimed active file has room
to submit. `POLLIN` signals an available result. Use `read_present_result`
or `wait_present_result` to consume it. The result contains the original
cookie, a monotonic device-completion time in nanoseconds, an errno status,
and per-head submitted and retired handles. The retired handle fields are
zero on failure. A device failure also sets `POLLERR`. Release drains
admitted operations and restores the legacy scanout. Unread asynchronous
results remain available through the same open file after release. Once they
are drained, reading another result returns `EACCES` until the file claims
an output again.

Damage is one nonempty rectangle relative to the selected buffer's last
upload. A new or recreated backing receives the full frame. Keep each
submitted buffer stable until the operation completes, and use retired
handles to track the buffers that have stopped scanning out. An output
disable returns its previous active handle through the same retirement
mechanism.

The asynchronous path signals device completion. Physical vblank timestamps
and fixed refresh rates require backend support. VirtIO updates heads in
device command order. The synchronous ioctl and its existing event format
remain available. Use one completion interface at a time on a GPU file.

### Native records

| Request | Bytes | Fields |
| --- | ---: | --- |
| `GPU_TOPOLOGY` | 264 out | Generation as `u64`. Each 16-byte entry contains head ID, connection/enable flags, preferred width, and preferred height as `u32`. Use `GPU_INFO` for the number of entries. |
| `GPU_SUBMIT` | 536 in | `u32` flags and count followed by `u64` cookie and generation. Each 32-byte entry contains head, mode, handle, update flags, x, y, width, and height as `u32`. |
| `GPU_RESULT` | 280 out | `u64` cookie and completion time followed by `u32` errno and entry count. The remaining entries use the original GPU completion format. |

Use `CAP_ASYNC` to discover the interface. The same little-endian encoding
and test-only flag apply. A disable entry uses `UPDATE_DISABLE` and zero
mode, handle, and rectangle. A damaged frame uses `UPDATE_DAMAGE`; a full
frame uses zero flags and a zero rectangle.

## Graphical virtual terminals

In split console mode, `tty1` and `tty2` have separate foreground jobs
and text histories. Switch with **Ctrl+Alt+F1** and **Ctrl+Alt+F2**. Serial
I/O stays on `ttyS0`. The foreground process on either local VT can call
`GraphicalSeat::acquire(tty_fd)`, then call `open_gpu(0)` on the returned
seat. Wait for activation before claiming outputs. The seat can also be
opened by a second foreground job on the other VT while the first compositor
is running. Only the active seat lease can submit frames or read new
physical input.

Poll the seat descriptor for activation, deactivation, keyboard, pointer,
and input-loss events. If the input queue fills, the latest pending
activation or deactivation remains available. Reset keyboard and pointer
state on deactivation or input loss. Key codes use Set 1 with bit 8 set for E0-prefixed keys. Pointer
events carry signed relative movement and a button mask. On reactivation,
reuse the CPU mappings and resubmit the frame. Pending submissions drain
before the kernel hands the GPU to the next session. Closing the seat or
losing the foreground job returns control to the VT console.

The two tty ioctls return close-on-exec descriptors.
`VT_ACQUIRE` (request `0x4730`) opens a seat stream.
`VT_OPEN_GPU` (request `0x4731`) takes a scalar GPU index on that stream.
Each 24-byte seat event has a `u64` monotonic timestamp followed by four
`u32` values. Event types 1 and 2 are activation and deactivation.
Type 3 carries a key code and press flag. Type 4 carries signed x and y
motion and a button mask. Type 5 requests an input-state reset.

## Local client buffers

Use `libsaeos::local::LocalListener` and `LocalStream` with a pathname in a
private directory owned by the compositor's user. Use a distinct pathname
for each graphical session. A client allocates a fixed-length
`SharedMemory` object, maps it, and sends its descriptor on the stream.
The server can map it read-only. Mappings retain the backing after the
descriptor closes. Clients wait for a release message before modifying
submitted pixels. A client retains access to its own shared mappings
without acquiring output control.

The kernel uses pathname AF_UNIX stream sockets and the x86-64
`sendmsg`/`recvmsg` layouts for SCM_RIGHTS. The local data path accepts
regular file, directory, and pipe descriptors. The shared-memory syscall is
`0x53410001` and takes length and flags (zero or `O_CLOEXEC`). The native
wrapper opens close-on-exec descriptors. Shared memory is capped at 32 MiB
per object and 128 MiB system-wide, including mapped backing.

Run `make compositor-test` to switch between two graphical test servers
on BIOS and UEFI. The test also runs two independently executed
unprivileged clients and checks their scanout pixels before and after a
client disconnects. Run `make gpu-topology-test` with QEMU D-Bus display
support, `dbus-run-session`, and `gdbus` to verify host-driven resize.
