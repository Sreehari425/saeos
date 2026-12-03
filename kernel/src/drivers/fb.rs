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

mod native;

use super::pci::config::Address;
use crate::fs::{Errno, FsResult, Inode, InodeKind, Stat, inode::DeviceMapping};
use crate::sync::SpinMutex;
use crate::syscall::abi::{
    FB_PRESENT_SIZE, FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, SAEOS_FB_PRESENT, ScreenInfo,
    encode_fix_screeninfo, encode_var_screeninfo,
};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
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
    fn render_driver(&self) -> Option<&'static str> {
        None
    }
    fn additional_modes(&self) -> &'static [(u32, u32)] {
        &[]
    }
    fn failed(&self) -> bool {
        false
    }
    fn commit_scanout(
        &mut self,
        _handle: u32,
        _mode: ScanoutMode,
        _pixels: &ScanoutPixels,
    ) -> FsResult<()> {
        Err(Errno::EOPNOTSUPP)
    }
    fn destroy_scanout(&mut self, _handle: u32) -> FsResult<()> {
        Err(Errno::EOPNOTSUPP)
    }
    fn release_scanout(&mut self) -> FsResult<()> {
        Err(Errno::EOPNOTSUPP)
    }
    fn present(&mut self, _rect: Rect) -> FsResult<()> {
        Ok(())
    }
    /// The first open: switch the display to `mode()` if it is not.
    fn activate(&mut self) {}
    /// The last close: give the screen back to the text console.
    fn deactivate(&mut self) {}
}

struct DisplayState {
    display: Box<dyn Display>,
    users: usize,
    owner: Option<native::Owner>,
}

struct Registered {
    address: Option<Address>,
    name: &'static str,
    mode: Mode,
    shares_console: bool,
    native: native::Output,
    // Serialize presentation with open and close for this display only.
    state: SpinMutex<DisplayState>,
}

struct Registry {
    displays: Vec<Arc<Registered>>,
    finalized: bool,
}

// Keep the displays and their mappings alive for the boot, even after the
// last file closes or a device stops responding.
static DISPLAYS: SpinMutex<Registry> = SpinMutex::new(Registry {
    displays: Vec::new(),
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
    registry.displays.push(Arc::new(Registered {
        address,
        name: display.name(),
        mode: display.mode(),
        shares_console,
        native: native::Output::new(display.mode(), display.additional_modes()),
        state: SpinMutex::new(DisplayState {
            display,
            users: 0,
            owner: None,
        }),
    }));
    true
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
    let displays = &mut registry.displays;
    displays.sort_by_key(|display| {
        (
            display.shares_console,
            display.address.is_none(),
            display.address,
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
    mode: Mode,
}

impl Display for Gop {
    fn name(&self) -> &'static str {
        "UEFI GOP"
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
            let state = registered.state.lock();
            (state.users, state.display.render_driver().unwrap_or("none"))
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

/// The first opener takes this display and clears its framebuffer.
pub fn open(index: usize, ino: u64, fs_id: u64) -> FsResult<Arc<dyn Inode>> {
    let registered = registered(index)?;
    let mode = registered.mode;
    {
        let mut state = registered.state.lock();
        if state.owner.is_some() {
            return Err(Errno::EBUSY);
        }
        if state.users == 0 {
            if registered.shares_console {
                crate::drivers::console::take_screen();
            }
            state.display.activate();
            unsafe { core::ptr::write_bytes(mode.mapped as *mut u8, 0, mode.size()) };
        }
        state.users += 1;
    }
    Ok(Arc::new(FbHandle {
        ino,
        fs_id,
        mode,
        registered,
    }))
}

/// One independent open of an indexed framebuffer.
struct FbHandle {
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
        let info = self.mode.screen_info();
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
        let result = self.registered.state.lock().display.present(Rect {
            x,
            y,
            width,
            height,
        });
        if result == Err(Errno::EIO) {
            crate::scheduler::wake_io();
        }
        result
    }

    fn mmap(&self, offset: u64, length: u64) -> FsResult<DeviceMapping> {
        let size = (self.mode.size() as u64).next_multiple_of(4096);
        if offset.checked_add(length).is_none_or(|end| end > size) {
            return Err(Errno::EINVAL);
        }
        Ok(DeviceMapping {
            physical: self.mode.physical + offset,
            write_combining: self.mode.write_combining,
            owner: None,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for FbHandle {
    fn drop(&mut self) {
        let mut state = self.registered.state.lock();
        state.users -= 1;
        if state.users == 0 {
            state.display.deactivate();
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
        && let Some(mut state) = console.state.try_lock()
        && state.users > 0
    {
        state.display.deactivate();
    }
}
