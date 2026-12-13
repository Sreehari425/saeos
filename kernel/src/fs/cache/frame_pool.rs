//! 4 KiB cache frame backing: `PhysFrame` via the direct map in the kernel,
//! or heap-boxed `[u8; 4096]` in the host model (Miri-safe).

pub const CACHE_PAGE_SIZE: usize = 4096;

#[cfg(not(host_model))]
mod inner {
    use super::CACHE_PAGE_SIZE;
    use crate::fs::errno::{Errno, FsResult};
    use crate::mm::paging::phys_to_virt;
    use crate::mm::{PhysAddr, PhysFrame, frame};

    pub struct CacheFrame {
        frame: PhysFrame,
    }

    impl CacheFrame {
        pub fn alloc_zeroed() -> FsResult<Self> {
            let frame = frame::alloc_frame_zeroed().ok_or(Errno::ENOMEM)?;
            Ok(Self { frame })
        }

        pub fn as_bytes(&self) -> &[u8; CACHE_PAGE_SIZE] {
            let va = phys_to_virt(PhysAddr(self.frame.0)).0 as *const [u8; CACHE_PAGE_SIZE];
            unsafe { &*va }
        }

        pub fn as_bytes_mut(&mut self) -> &mut [u8; CACHE_PAGE_SIZE] {
            let va = phys_to_virt(PhysAddr(self.frame.0)).0 as *mut [u8; CACHE_PAGE_SIZE];
            unsafe { &mut *va }
        }

        /// Retain a reference to the underlying physical frame for `mmap` /
        /// demand-paged `execve` page-table mappings.
        pub fn retain_phys_frame(&self) -> Option<PhysFrame> {
            frame::frame_get(self.frame).ok()?;
            Some(self.frame)
        }

        /// True if no page table or other owner holds an extra reference to
        /// this frame (safe to reclaim from the cache).
        pub fn is_exclusively_owned(&self) -> bool {
            frame::frame_refcount(self.frame) == Some(1)
        }
    }

    impl Drop for CacheFrame {
        fn drop(&mut self) {
            frame::free_frame(self.frame);
        }
    }
}

#[cfg(host_model)]
mod inner {
    use super::CACHE_PAGE_SIZE;
    use crate::fs::errno::FsResult;
    use alloc::boxed::Box;

    pub struct CacheFrame {
        data: Box<[u8; CACHE_PAGE_SIZE]>,
    }

    impl CacheFrame {
        pub fn alloc_zeroed() -> FsResult<Self> {
            Ok(Self {
                data: Box::new([0u8; CACHE_PAGE_SIZE]),
            })
        }

        pub fn as_bytes(&self) -> &[u8; CACHE_PAGE_SIZE] {
            &self.data
        }

        pub fn as_bytes_mut(&mut self) -> &mut [u8; CACHE_PAGE_SIZE] {
            &mut self.data
        }

        pub fn is_exclusively_owned(&self) -> bool {
            true
        }
    }
}

pub use inner::CacheFrame;
