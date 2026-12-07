//! Pure bit-packed `(refcount: u16, pin_count: u16)` frame counter math.
//!
//! Low 16 bits store total references (`mapcount + pin_count`); high 16 bits
//! store DMA pin count (`pin_count <= refcount`). Keeping both in one 32-bit
//! word lets `frame_pin`, `frame_unpin`, `frame_get`, and `free_frame` update
//! them atomically without extra locks or cachelines.

pub struct PackedFrameCount;

impl PackedFrameCount {
    pub const fn pack(refcount: u16, pin_count: u16) -> u32 {
        (refcount as u32) | ((pin_count as u32) << 16)
    }

    pub const fn refcount(raw: u32) -> u16 {
        (raw & 0xffff) as u16
    }

    pub const fn pin_count(raw: u32) -> u16 {
        (raw >> 16) as u16
    }

    pub const fn mapcount(raw: u32) -> u16 {
        Self::refcount(raw).saturating_sub(Self::pin_count(raw))
    }

    pub const fn try_get(raw: u32) -> Option<u32> {
        let refs = Self::refcount(raw);
        let pins = Self::pin_count(raw);
        if refs == 0 || refs == u16::MAX {
            None
        } else {
            Some(Self::pack(refs + 1, pins))
        }
    }

    pub const fn try_put(raw: u32) -> Option<(u32, bool)> {
        let refs = Self::refcount(raw);
        let pins = Self::pin_count(raw);
        if refs == 0 || refs <= pins {
            None
        } else {
            let next = refs - 1;
            Some((Self::pack(next, pins), next == 0))
        }
    }

    pub const fn try_pin(raw: u32) -> Option<u32> {
        let refs = Self::refcount(raw);
        let pins = Self::pin_count(raw);
        if refs == 0 || refs == u16::MAX || pins == u16::MAX {
            None
        } else {
            Some(Self::pack(refs + 1, pins + 1))
        }
    }

    pub const fn try_unpin(raw: u32) -> Option<(u32, bool)> {
        let refs = Self::refcount(raw);
        let pins = Self::pin_count(raw);
        if refs == 0 || pins == 0 {
            None
        } else {
            let next_refs = refs - 1;
            Some((Self::pack(next_refs, pins - 1), next_refs == 0))
        }
    }
}
