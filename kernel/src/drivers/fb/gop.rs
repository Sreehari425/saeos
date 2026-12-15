//! Fixed firmware mode. Only the kernel copies private scanouts into video memory.
use super::*;

pub(super) struct Presenter(pub Mode);

impl GpuDriver for Presenter {
    fn failed(&self) -> bool {
        false
    }
    fn enabled_heads(&self) -> u32 {
        1
    }
    fn topology(&mut self) -> FsResult<Option<HostOutputs>> {
        Ok(None)
    }
    fn present(&mut self, _: u32, _: Rect) -> FsResult<()> {
        fence();
        Ok(())
    }
    fn destroy_scanout(&mut self, _: u32, _: u32) -> FsResult<()> {
        // No device-side resources. The session owns the backing pages.
        Ok(())
    }
    fn release_scanout(&mut self, _: u32) -> FsResult<()> {
        let m = self.0;
        for y in 0..m.height {
            unsafe {
                core::ptr::write_bytes((m.mapped as *mut u8).add(y * m.stride), 0, m.width * 4)
            };
        }
        fence();
        Ok(())
    }
    fn apply(&mut self, updates: &[ScanoutUpdate<'_>], disabled: &[u32]) -> FsResult<()> {
        if updates.is_empty() && disabled == [0] {
            return self.release_scanout(0);
        }
        let [u] = updates else {
            return Err(Errno::EINVAL);
        };
        let m = self.0;
        if !disabled.is_empty()
            || u.head != 0
            || u.mode.width as usize != m.width
            || u.mode.height as usize != m.height
            || u.mode.stride as usize != m.width * 4
        {
            return Err(Errno::EINVAL);
        }
        let r = u.damage.unwrap_or(Rect {
            x: 0,
            y: 0,
            width: m.width,
            height: m.height,
        });
        if r.width > m.width
            || r.height > m.height
            || r.x > m.width - r.width
            || r.y > m.height - r.height
        {
            return Err(Errno::EINVAL);
        }
        // The submission pins source pages throughout the copy. Never borrow
        // userspace-mutable memory as a Rust slice.
        for y in r.y..r.y + r.height {
            unsafe {
                let src = u.pixels.source().add(y * u.mode.stride as usize + r.x * 4);
                let dst = (m.mapped as *mut u8).add(y * m.stride + r.x * 4);
                gop_pixels::row(src, dst, r.width, m.order == PixelOrder::Rgbx);
            }
        }
        fence();
        Ok(())
    }
}

fn fence() {
    // Drain write-combining stores before reporting presentation complete.
    unsafe { core::arch::x86_64::_mm_sfence() }
}
