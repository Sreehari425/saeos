//! Framebuffers are numbered once at boot, after display drivers have probed.
//!
//! ```text
//! UEFI: the GOP framebuffer the firmware set up (registered at boot)
//! BIOS: QEMU's VGA through Bochs VBE (drivers/bochs_vbe.rs), switched to
//!       its graphics mode when /dev/fb0 is first opened
//! QEMU: an optional VirtIO GPU, a separate scanout from the boot console
//! ```
//!
//! While the boot display's framebuffer is open, the console stops drawing
//! ([`crate::drivers::console::take_screen`]); after the last close it
//! clears it and draws again, and a Bochs VBE display goes back to VGA text
//! mode. **Keep the descriptor open while drawing**, also through a
//! mapping: the screen belongs to whoever has it open (a forked child
//! shares the parent's open file).
//!
//! The device file supports byte I/O, shared mappings (including across fork),
//! the two fbdev info queries, and explicit presentation. The mode is fixed per
//! boot. Pixels are 32-bit; [`PixelOrder`] says where each colour is.

mod gop;
pub(crate) mod gop_pixels;
mod gpu;
mod native;

pub use gpu::start as start_workers;

use super::pci::config::Address;
use crate::fs::{Errno, FsResult, Inode, InodeKind, Stat, inode::DeviceMapping};
use crate::sync::IrqSpinMutex;
use crate::syscall::abi::{
    FB_PRESENT_SIZE, FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, SAEOS_FB_PRESENT, ScreenInfo,
    encode_fix_screeninfo, encode_var_screeninfo,
};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
pub(crate) use gpu::open as open_gpu;
pub(crate) use native::open as open_native;
pub(crate) use native::{ScanoutMode, ScanoutPixels};

/// Where the colours are in a pixel's little-endian `u32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelOrder {
    /// `0x00RRGGBB` (bytes B, G, R, x): VGA, Bochs, most GOP modes.
    Bgrx,
    /// `0x00BBGGRR` (bytes R, G, B, x).
    Rgbx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    /// Physical address of the first pixel (page-aligned).
    pub physical: u64,
    /// Kernel address of the first pixel.
    pub mapped: u64,
    pub width: usize,
    pub height: usize,
    /// Bytes per row.
    pub stride: usize,
    pub order: PixelOrder,
    pub write_combining: bool,
}

impl Mode {
    pub fn size(&self) -> usize {
        self.stride * self.height
    }

    fn screen_info(&self) -> ScreenInfo {
        let (red, blue) = match self.order {
            PixelOrder::Bgrx => (16, 0),
            PixelOrder::Rgbx => (0, 16),
        };
        ScreenInfo {
            width: self.width as u32,
            height: self.height as u32,
            stride: self.stride as u32,
            size: self.size() as u32,
            physical: self.physical,
            red_offset: red,
            green_offset: 8,
            blue_offset: blue,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// A display a driver found.
pub(crate) trait Display: Send {
    fn name(&self) -> &'static str;
    fn mode(&self) -> Mode;
    fn shares_console(&self) -> bool;
    fn firmware_gop(&self) -> bool {
        false
    }
    /// The first open: switch the display to `mode()` if it is not.
    fn activate(&mut self) {}
    /// The last close: give the screen back to the text console.
    fn deactivate(&mut self) {}
}

#[cfg_attr(not(feature = "virtio-gpu"), allow(dead_code))]
pub(crate) struct ScanoutUpdate<'a> {
    pub head: u32,
    pub handle: u32,
    pub mode: ScanoutMode,
    pub pixels: &'a ScanoutPixels,
    pub damage: Option<Rect>,
}

pub(crate) trait GpuDriver: Send {
    fn render_driver(&self) -> Option<&'static str> {
        None
    }
    fn failed(&self) -> bool;
    fn enabled_heads(&self) -> u32;
    fn topology(&mut self) -> FsResult<Option<HostOutputs>>;
    #[cfg(feature = "user-test")]
    fn delay_async(&mut self) {}
    fn present(&mut self, head: u32, rect: Rect) -> FsResult<()>;
    fn commit(&mut self, updates: &[ScanoutUpdate<'_>]) -> FsResult<()> {
        self.apply(updates, &[])
    }
    fn apply(&mut self, updates: &[ScanoutUpdate<'_>], disabled: &[u32]) -> FsResult<()>;
    fn destroy_scanout(&mut self, head: u32, handle: u32) -> FsResult<()>;
    fn release_scanout(&mut self, head: u32) -> FsResult<()>;
}

enum Backend {
    Fixed(Box<dyn Display>),
    #[cfg_attr(not(feature = "virtio-gpu"), allow(dead_code))]
    Gpu(Box<dyn GpuDriver>),
    Busy {
        render: Option<&'static str>,
        enabled: u32,
    },
}

impl Backend {
    fn gpu(&mut self) -> FsResult<&mut dyn GpuDriver> {
        match self {
            Self::Fixed(_) => Err(Errno::EOPNOTSUPP),
            Self::Busy { .. } => Err(Errno::EAGAIN),
            Self::Gpu(driver) => Ok(driver.as_mut()),
        }
    }

    fn failed(&self) -> bool {
        matches!(self, Self::Gpu(driver) if driver.failed())
    }

    fn enabled_heads(&self) -> u32 {
        match self {
            Self::Fixed(_) => 0,
            Self::Gpu(driver) => driver.enabled_heads(),
            Self::Busy { enabled, .. } => *enabled,
        }
    }

    fn render_driver(&self) -> Option<&'static str> {
        match self {
            Self::Gpu(driver) => driver.render_driver(),
            Self::Fixed(_) => None,
            Self::Busy { render, .. } => *render,
        }
    }
}

pub(crate) type HostOutputs = [Option<(u32, u32)>; crate::syscall::abi::display::GPU_MAX_OUTPUTS];

#[derive(Default)]
struct DisplayState {
    shares_console: bool,
    head: u32,
    users: usize,
    owner: Option<native::Owner>,
}

struct ControllerState {
    backend: Backend,
    outputs: Vec<DisplayState>,
    pending: alloc::collections::VecDeque<gpu::Submission>,
    host: HostOutputs,
    generation: u64,
    parked: Vec<(usize, native::Owner)>,
}

impl ControllerState {
    fn idle(&self) -> bool {
        !matches!(self.backend, Backend::Busy { .. }) && self.pending.is_empty()
    }
}

struct Controller {
    // The worker takes the backend out while it performs a queued transaction.
    state: IrqSpinMutex<ControllerState>,
}

impl Controller {
    fn idle(&self) -> impl core::ops::DerefMut<Target = ControllerState> + '_ {
        loop {
            let state = self.state.lock();
            if state.idle() {
                return state;
            }
            drop(state);
            crate::scheduler::wait_io(|| {
                if self.state.lock().idle() {
                    core::ops::ControlFlow::Break(())
                } else {
                    core::ops::ControlFlow::Continue(None)
                }
            });
        }
    }

    fn new(backend: Backend, outputs: usize) -> Arc<Self> {
        Arc::new(Self {
            state: IrqSpinMutex::new(ControllerState {
                backend,
                pending: alloc::collections::VecDeque::new(),
                host: Default::default(),
                generation: 1,
                parked: Vec::new(),
                outputs: (0..outputs).map(|_| DisplayState::default()).collect(),
            }),
        })
    }
}

struct Registered {
    address: Option<Address>,
    name: &'static str,
    mode: Mode,
    frames: Option<Arc<[u64]>>,
    shares_console: bool,
    head: u32,
    slot: usize,
    native: native::Output,
    controller: Arc<Controller>,
}

impl Registered {
    fn screen_info(&self) -> ScreenInfo {
        self.mode.screen_info()
    }
}

struct Registry {
    displays: Vec<Arc<Registered>>,
    gpus: Vec<(Option<Address>, Arc<Controller>)>,
    finalized: bool,
}

// Keep the displays and their mappings alive for the boot, even after the
// last file closes or a device stops responding.
static DISPLAYS: IrqSpinMutex<Registry> = IrqSpinMutex::new(Registry {
    displays: Vec::new(),
    gpus: Vec::new(),
    finalized: false,
});

/// Whether firmware already supplied the console's framebuffer.
#[cfg(feature = "bochs-vbe")]
pub fn boot_display() -> Option<&'static str> {
    DISPLAYS
        .lock()
        .displays
        .iter()
        .find_map(|registered| registered.shares_console.then_some(registered.name))
}

pub(crate) fn register(address: Option<Address>, display: Box<dyn Display>) -> bool {
    let mut registry = DISPLAYS.lock();
    let shares_console = display.shares_console();
    if registry.finalized
        || registry.displays.iter().any(|registered| {
            (shares_console && registered.shares_console)
                || (address.is_some() && registered.address == address)
        })
    {
        return false;
    }
    let mode = display.mode();
    registry.displays.push(Arc::new(Registered {
        address,
        name: display.name(),
        mode,
        frames: None,
        shares_console,
        head: 0,
        slot: 0,
        native: native::Output::new(mode, &[]),
        controller: Controller::new(Backend::Fixed(display), 1),
    }));
    true
}

#[cfg(feature = "virtio-gpu")]
pub(crate) type GpuScanoutMode = (u32, Mode, Option<Arc<[u64]>>);

#[cfg(feature = "virtio-gpu")]
pub(crate) fn register_gpu(
    address: Address,
    name: &'static str,
    modes: &[GpuScanoutMode],
    extra: &[(u32, u32)],
    driver: Box<dyn GpuDriver>,
    host: HostOutputs,
) -> bool {
    use crate::syscall::abi::display::GPU_MAX_OUTPUTS;
    let mut heads = 0;
    for &(head, _, _) in modes {
        if head as usize >= GPU_MAX_OUTPUTS || heads & (1 << head) != 0 {
            return false;
        }
        heads |= 1 << head;
    }

    let mut registry = DISPLAYS.lock();
    if registry.finalized
        || modes.is_empty()
        || registry
            .displays
            .iter()
            .any(|display| display.address == Some(address))
    {
        return false;
    }
    let controller = Controller::new(Backend::Gpu(driver), modes.len());
    {
        let mut state = controller.state.lock();
        state.host = host;
        for (output, (head, _, _)) in state.outputs.iter_mut().zip(modes) {
            output.head = *head;
        }
    }
    registry.gpus.push((Some(address), controller.clone()));
    for (slot, (head, mode, frames)) in modes.iter().enumerate() {
        registry.displays.push(Arc::new(Registered {
            address: Some(address),
            name,
            mode: *mode,
            frames: frames.clone(),
            shares_console: false,
            head: *head,
            slot,
            native: native::Output::new(*mode, extra),
            controller: controller.clone(),
        }));
    }
    true
}

pub(crate) fn open_seat_gpu(index: usize, stat: Stat, seat: u64) -> FsResult<Arc<dyn Inode>> {
    gpu::open_for_seat(index, stat, seat)
}

pub(crate) fn legacy_gpu_in_use() -> bool {
    let gpus = DISPLAYS.lock().gpus.clone();
    gpus.iter().any(|(_, controller)| {
        controller.state.lock().outputs.iter().any(|output| {
            output.users > 0 || output.owner.as_ref().is_some_and(|owner| owner.seat == 0)
        })
    })
}

pub(crate) fn prune_parked_seats(live: &[u64]) {
    let gpus = DISPLAYS.lock().gpus.clone();
    for (_, controller) in gpus {
        controller
            .state
            .lock()
            .parked
            .retain(|(_, owner)| live.contains(&owner.seat));
    }
}

pub(crate) fn switch_seat(active: u64, live: &[u64]) {
    let gpus = DISPLAYS.lock().gpus.clone();
    for (_, controller) in gpus {
        let mut state = controller.idle();
        let ControllerState {
            backend,
            outputs,
            parked,
            ..
        } = &mut *state;
        parked.retain(|(_, owner)| live.contains(&owner.seat));
        for (slot, output) in outputs.iter_mut().enumerate() {
            if output
                .owner
                .as_ref()
                .is_some_and(|owner| owner.seat != 0 && owner.seat != active)
            {
                let mut owner = output.owner.take().unwrap();
                let head = output.head;
                let _ = backend.gpu().and_then(|gpu| gpu.release_scanout(head));
                owner.activate(0);
                owner.clear_event();
                if live.contains(&owner.seat) {
                    parked.push((slot, owner));
                }
            }
        }
        if active != 0 {
            let mut index = 0;
            while index < parked.len() {
                if parked[index].1.seat == active {
                    let (slot, owner) = parked.swap_remove(index);
                    outputs[slot].owner = Some(owner);
                } else {
                    index += 1;
                }
            }
        }
    }
}

pub(crate) fn gpu_count() -> usize {
    let registry = DISPLAYS.lock();
    assert!(registry.finalized);
    registry.gpus.len()
}

pub(super) fn parse_address(value: &str) -> Option<Address> {
    let (bus, rest) = value.split_once(':')?;
    let (device, function) = rest.split_once('.')?;
    if bus.len() != 2
        || device.len() != 2
        || function.len() != 1
        || ![bus, device, function]
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let bus = u8::from_str_radix(bus, 16).ok()?;
    let device = u8::from_str_radix(device, 16).ok()?;
    let function = u8::from_str_radix(function, 16).ok()?;
    (device < 32 && function < 8).then(|| Address::new(bus, device, function))
}

/// Publish stable indices immediately before devfs creates the device nodes.
pub fn finalize(selection: Option<&str>) {
    let mut registry = DISPLAYS.lock();
    assert!(!registry.finalized);
    if registry.gpus.is_empty()
        && let Some(entry) = registry.displays.iter_mut().find(
            |d| matches!(&d.controller.state.lock().backend, Backend::Fixed(f) if f.firmware_gop()),
        )
    {
        let display = Arc::get_mut(entry).expect("display not yet published");
        let mode = display.mode;
        let controller = Controller::new(Backend::Gpu(Box::new(gop::Presenter(mode))), 1);
        controller.state.lock().outputs[0].shares_console = true;
        controller.state.lock().host[0] = Some((mode.width as u32, mode.height as u32));
        display.controller = controller.clone();
        display.native = native::Output::new(
            Mode {
                order: PixelOrder::Bgrx,
                stride: mode.width * 4,
                ..mode
            },
            &[],
        );
        display.native.modeset = true;
        registry.gpus.push((None, controller));
        crate::kinfo!(
            "GOP software presentation {}x{} stride={} {:?} wc={}",
            mode.width,
            mode.height,
            mode.stride,
            mode.order,
            mode.write_combining
        );
    }
    registry.gpus.sort_by_key(|(address, _)| *address);
    let displays = &mut registry.displays;
    displays.sort_by_key(|display| {
        (
            display.shares_console,
            display.address.is_none(),
            display.address,
            display.head,
        )
    });
    if let Some(selection) = selection {
        let primary = if selection == "boot" {
            displays.iter().position(|display| display.shares_console)
        } else {
            parse_address(selection).and_then(|address| {
                displays
                    .iter()
                    .position(|display| display.address == Some(address))
            })
        };
        if let Some(index) = primary {
            displays[..=index].rotate_right(1);
        } else {
            crate::kwarn!("fb: saeos.fb={selection} unavailable, using default display");
        }
    }
    for (index, display) in displays.iter().enumerate() {
        crate::kinfo!(
            "fb: {} {}x{} is /dev/fb{index}",
            display.name,
            display.mode.width,
            display.mode.height
        );
    }
    registry.finalized = true;
}

pub fn count() -> usize {
    let registry = DISPLAYS.lock();
    assert!(registry.finalized);
    registry.displays.len()
}

/// The firmware's GOP framebuffer (UEFI boots).
struct Gop {
    firmware: bool,
    mode: Mode,
}

impl Display for Gop {
    fn firmware_gop(&self) -> bool {
        self.firmware
    }
    fn name(&self) -> &'static str {
        if self.firmware {
            "UEFI GOP"
        } else {
            "Bochs VBE fallback"
        }
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn shares_console(&self) -> bool {
        true
    }
}

pub fn register_gop(info: crate::boot::boot_info::FramebufferInfo) {
    use crate::boot::boot_info::PixelFormat;
    let order = match info.pixel_format {
        PixelFormat::Rgb => PixelOrder::Rgbx,
        PixelFormat::Bgr | PixelFormat::Unknown => PixelOrder::Bgrx,
    };
    let physical = crate::mm::PhysAddr(info.base_addr);
    register(
        None,
        Box::new(Gop {
            firmware: info.firmware_gop,
            mode: Mode {
                physical: info.base_addr,
                mapped: crate::mm::paging::phys_to_virt(physical).0,
                width: info.width,
                height: info.height,
                // GOP counts the stride in pixels.
                stride: info.stride * 4,
                order,
                write_combining: true,
            },
        }),
    );
}

/// `/proc/fb`.
#[cfg(feature = "procfs")]
pub fn proc_text() -> Vec<u8> {
    use core::fmt::Write;

    let displays = DISPLAYS.lock().displays.clone();
    if displays.is_empty() {
        return b"no framebuffer\n".to_vec();
    }
    let mut report = alloc::string::String::new();
    for (index, registered) in displays.iter().enumerate() {
        let mode = registered.mode;
        let (users, renderer) = {
            let state = registered.controller.state.lock();
            (
                state.outputs[registered.slot].users,
                state.backend.render_driver().unwrap_or("none"),
            )
        };
        if index != 0 {
            report.push('\n');
        }
        let _ = writeln!(
            report,
            "device: /dev/fb{index}\ndisplay: {}",
            registered.name
        );
        if let Some(address) = registered.address {
            let _ = writeln!(report, "pci: {address}");
        }
        let _ = writeln!(
            report,
            "mode: {}x{} 32 bpp ({:?})\nstride: {} bytes\nmemory: {:#x}+{:#x}\nconsole: {}\nrender: {renderer}\nopen: {users}",
            mode.width,
            mode.height,
            mode.order,
            mode.stride,
            mode.physical,
            mode.size(),
            registered.shares_console,
        );
    }
    report.into_bytes()
}

fn registered(index: usize) -> FsResult<Arc<Registered>> {
    DISPLAYS
        .lock()
        .displays
        .get(index)
        .cloned()
        .ok_or(Errno::ENODEV)
}

/// Describes the numbered legacy framebuffer without opening it.
pub(crate) fn screen_info(index: usize) -> FsResult<ScreenInfo> {
    Ok(registered(index)?.screen_info())
}

/// The first opener takes this display and clears its framebuffer.
pub fn open(index: usize, ino: u64, fs_id: u64) -> FsResult<Arc<dyn Inode>> {
    let registered = registered(index)?;
    let mode = registered.mode;
    {
        let mut controller = registered.controller.state.lock();
        let ControllerState {
            backend, outputs, ..
        } = &mut *controller;
        if !matches!(backend, Backend::Fixed(_)) && !super::seat::permits(0) {
            return Err(Errno::EACCES);
        }
        let state = &mut outputs[registered.slot];
        if state.owner.is_some() {
            return Err(Errno::EBUSY);
        }
        if state.users == 0 {
            if registered.shares_console {
                crate::drivers::console::take_screen();
            }
            if let Backend::Fixed(display) = backend {
                display.activate();
            }
            unsafe { core::ptr::write_bytes(mode.mapped as *mut u8, 0, mode.size()) };
        }
        state.users += 1;
    }
    Ok(Arc::new_cyclic(|handle| FbHandle {
        handle: handle.clone(),
        ino,
        fs_id,
        mode,
        registered,
    }))
}

/// One independent open of an indexed framebuffer.
struct FbHandle {
    handle: alloc::sync::Weak<Self>,
    ino: u64,
    fs_id: u64,
    mode: Mode,
    registered: Arc<Registered>,
}

impl FbHandle {
    /// The part of `offset..offset + length` inside the framebuffer.
    fn range(&self, offset: u64, length: usize) -> core::ops::Range<usize> {
        let size = self.mode.size();
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(size);
        start..start.saturating_add(length).min(size)
    }
}

impl Inode for FbHandle {
    fn stat(&self) -> Stat {
        Stat {
            ino: self.ino,
            fs_id: self.fs_id,
            kind: InodeKind::CharDevice,
            size: self.mode.size() as u64,
            nlink: 1,
            mtime_ns: 0,
            permissions: crate::fs::credentials::Permissions::root(0o600),
        }
    }

    fn kind(&self) -> InodeKind {
        InodeKind::CharDevice
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let range = self.range(offset, buf.len());
        let count = range.len();
        unsafe {
            core::ptr::copy_nonoverlapping(
                (self.mode.mapped as usize + range.start) as *const u8,
                buf.as_mut_ptr(),
                count,
            )
        };
        Ok(count)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> FsResult<usize> {
        let range = self.range(offset, buf.len());
        if range.is_empty() && !buf.is_empty() {
            return Err(Errno::ENOSPC);
        }
        unsafe {
            core::ptr::copy_nonoverlapping(
                buf.as_ptr(),
                (self.mode.mapped as usize + range.start) as *mut u8,
                range.len(),
            )
        };
        Ok(range.len())
    }

    fn truncate(&self, _size: u64) -> FsResult<()> {
        Err(Errno::EINVAL)
    }

    fn seekable(&self) -> bool {
        true
    }

    fn ioctl_out(&self, request: u64) -> FsResult<Option<Vec<u8>>> {
        let info = self.registered.screen_info();
        Ok(match request {
            FBIOGET_VSCREENINFO => Some(encode_var_screeninfo(&info).to_vec()),
            FBIOGET_FSCREENINFO => Some(encode_fix_screeninfo(&info).to_vec()),
            _ => None,
        })
    }

    fn ioctl_in(&self, request: u64, bytes: &[u8]) -> FsResult<()> {
        if request != SAEOS_FB_PRESENT {
            return Err(Errno::ENOTTY);
        }
        let bytes: &[u8; FB_PRESENT_SIZE] = bytes.try_into().map_err(|_| Errno::EINVAL)?;
        let [x, y, width, height] = core::array::from_fn(|i| {
            u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()) as usize
        });
        if x.checked_add(width)
            .is_none_or(|right| right > self.mode.width)
            || y.checked_add(height)
                .is_none_or(|bottom| bottom > self.mode.height)
        {
            return Err(Errno::EINVAL);
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        let result = match &mut self.registered.controller.idle().backend {
            Backend::Busy { .. } => unreachable!(),
            Backend::Gpu(_) if !super::seat::permits(0) => Err(Errno::EACCES),
            Backend::Fixed(_) => Ok(()),
            Backend::Gpu(driver) => driver.present(
                self.registered.head,
                Rect {
                    x,
                    y,
                    width,
                    height,
                },
            ),
        };
        if result == Err(Errno::EIO) {
            crate::scheduler::wake_io();
        }
        result
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        let size = (self.mode.size() as u64).next_multiple_of(4096);
        if !offset.is_multiple_of(4096) || offset.checked_add(length).is_none_or(|end| end > size) {
            return Err(Errno::EINVAL);
        }
        if let Some(frames) = &self.registered.frames {
            let start_page = (offset / 4096) as usize;
            let page_count = usize::try_from(length.div_ceil(4096)).map_err(|_| Errno::EINVAL)?;
            let slice = frames
                .get(start_page..start_page.saturating_add(page_count))
                .ok_or(Errno::EINVAL)?;
            return Ok(DeviceMapping {
                physical: slice.first().copied().unwrap_or(self.mode.physical),
                frames: Some(slice.to_vec()),
                write_combining: self.mode.write_combining,
                uncacheable: false,
                dontfork: false,
                owner: None,
            });
        }
        Ok(DeviceMapping {
            physical: self.mode.physical + offset,
            frames: None,
            write_combining: self.mode.write_combining,
            uncacheable: false,
            dontfork: false,
            // Keep a shared GOP display leased even after the raw fd closes.
            // A mapped framebuffer must block graphical seat acquisition.
            owner: if self.registered.shares_console && self.registered.native.modeset {
                Some(self.handle.upgrade().ok_or(Errno::ENODEV)?)
            } else {
                None
            },
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for FbHandle {
    fn drop(&mut self) {
        let mut controller = self.registered.controller.state.lock();
        let ControllerState {
            backend, outputs, ..
        } = &mut *controller;
        let state = &mut outputs[self.registered.slot];
        state.users -= 1;
        if state.users == 0 {
            if let Backend::Fixed(display) = backend {
                display.deactivate();
            }
            if self.registered.shares_console {
                crate::drivers::console::release_screen();
            }
        }
    }
}

/// For the fatal path: back to a screen the console can draw on.
pub fn reclaim_for_panic() {
    if let Some(registry) = DISPLAYS.try_lock()
        && let Some(console) = registry.displays.iter().find(|entry| entry.shares_console)
        && let Some(mut state) = console.controller.state.try_lock()
        && state.outputs[console.slot].users > 0
        && let Backend::Fixed(display) = &mut state.backend
    {
        display.deactivate();
    }
}
