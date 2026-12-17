//! Checked geometry and row conversion shared by firmware discovery and scanout.
#[cfg(any(feature = "framebuffer", test))]
pub(crate) fn valid(base: u64, size: usize, width: usize, height: usize, stride: usize) -> bool {
    base != 0
        && base.is_multiple_of(4096)
        && base.checked_add(size as u64).is_some()
        && width > 0
        && height > 0
        && stride >= width
        && stride
            .checked_mul(4)
            .and_then(|n| n.checked_mul(height))
            .is_some_and(|bytes| bytes <= size && bytes <= u32::MAX as usize)
}

/// Both ranges must be aligned, disjoint and valid for `width` pixels.
/// The caller pins the shared source and fences the completed frame.
pub(crate) unsafe fn row(src: *const u8, dst: *mut u8, width: usize, rgb: bool) {
    unsafe {
        if !rgb {
            core::ptr::copy_nonoverlapping(src, dst, width * 4);
        } else {
            for x in 0..width {
                let p = src.cast::<u32>().add(x).read_volatile();
                dst.cast::<u32>()
                    .add(x)
                    .write_volatile(p.swap_bytes().rotate_right(8));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_invalid_extents() {
        assert!(valid(4096, 24, 2, 2, 3));
        assert!(!valid(4096, 23, 2, 2, 3));
        assert!(!valid(4096, 24, 4, 2, 3));
        assert!(!valid(4096, 24, 2, usize::MAX, 3));
        assert!(!valid(u64::MAX - 4095, 4096, 1, 1, 1));
    }
    #[test]
    fn padded_scanlines() {
        let src = [0xff112233u32, 0xff00ff00, 0xffff0000, 0xff0000ff];
        for rgb in [true, false] {
            let mut dst = [42u32; 6];
            for y in 0..2 {
                unsafe {
                    row(
                        src.as_ptr().add(y * 2).cast(),
                        dst.as_mut_ptr().add(y * 3).cast(),
                        2,
                        rgb,
                    )
                };
            }
            assert_eq!(
                dst,
                if rgb {
                    [0xff332211, src[1], 42, src[3], src[2], 42]
                } else {
                    [src[0], src[1], 42, src[2], src[3], 42]
                }
            );
        }
    }
}
