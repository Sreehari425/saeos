#![cfg(kani)]

// Import the production mapping planner and its real input types, rather than
// maintaining a verification-only copy of either implementation.
#[path = "../../../kernel/src/boot/boot_info.rs"]
pub mod boot_info;

pub mod boot {
    pub use crate::boot_info;
}

#[path = "../../../kernel/src/mm/mapping_model.rs"]
mod mapping_model;

use boot_info::PhysicalMemoryKind;
use mapping_model::{
    FOUR_LEVEL_LIMIT, GIGABYTE, MappingError, PAGE_SIZE, PageSize, TWO_MIB, boot_usable_frames,
    direct_virtual_address, identity_virtual_address, range_chunks,
};

#[kani::proof]
fn direct_and_identity_addresses_respect_four_level_limit() {
    let physical: u64 = kani::any();
    kani::assume(physical < FOUR_LEVEL_LIMIT);

    assert_eq!(identity_virtual_address(physical), Some(physical));
    assert_eq!(
        direct_virtual_address(physical),
        Some(0xffff_8000_0000_0000 + physical)
    );
    assert_eq!(identity_virtual_address(FOUR_LEVEL_LIMIT), None);
    assert_eq!(direct_virtual_address(FOUR_LEVEL_LIMIT), None);
}

#[kani::proof]
#[kani::unwind(4)]
fn plans_cover_bounded_ranges_without_gaps() {
    let start: u64 = kani::any();
    let length: u16 = kani::any();
    let direct: bool = kani::any();
    let mmio: bool = kani::any();
    let gigabyte_pages: bool = kani::any();

    // Keep every symbolic range short enough for tractable loop unwinding,
    // while allowing starts near both huge-page alignment boundaries.
    kani::assume(start <= FOUR_LEVEL_LIMIT - 8192);
    kani::assume(start % PAGE_SIZE == 0);
    kani::assume(length > 0 && length <= 8192 && length % PAGE_SIZE as u16 == 0);
    let end = start + length as u64;
    let kind = if mmio {
        PhysicalMemoryKind::Mmio
    } else {
        PhysicalMemoryKind::Usable
    };

    let mut chunks = range_chunks(start, end, direct, kind, gigabyte_pages).unwrap();
    let mut cursor = start;
    for chunk in chunks.by_ref().take(2) {
        assert_eq!(chunk.physical_start, cursor);
        assert!(chunk.size > 0);
        assert!(chunk.size <= end - cursor);
        assert_eq!(
            chunk.virtual_start,
            if direct {
                0xffff_8000_0000_0000 + cursor
            } else {
                cursor
            }
        );
        match chunk.page_size {
            PageSize::OneGiB => {
                assert!(!mmio && gigabyte_pages);
                assert_eq!(chunk.size, GIGABYTE);
                assert_eq!(cursor % GIGABYTE, 0);
                assert!(end - cursor >= GIGABYTE);
            }
            PageSize::TwoMiB => {
                assert!(!mmio);
                assert_eq!(chunk.size, TWO_MIB);
                assert_eq!(cursor % TWO_MIB, 0);
                assert!(end - cursor >= TWO_MIB);
                assert!(!gigabyte_pages || cursor % GIGABYTE != 0 || end - cursor < GIGABYTE);
            }
            PageSize::FourKiB => {
                assert_eq!(chunk.size, PAGE_SIZE);
                if mmio {
                    assert_eq!(chunk.page_size, PageSize::FourKiB);
                }
            }
        }
        cursor += chunk.size;
    }
    assert_eq!(cursor, end);
    assert!(chunks.next().is_none());
}

#[kani::proof]
#[kani::unwind(4)]
fn aligned_ranges_select_eligible_large_pages() {
    let mut two_mib =
        range_chunks(TWO_MIB, 2 * TWO_MIB, true, PhysicalMemoryKind::Usable, true).unwrap();
    let leaf = two_mib.next().unwrap();
    assert_eq!(leaf.page_size, PageSize::TwoMiB);
    assert_eq!(leaf.size, TWO_MIB);
    assert!(two_mib.next().is_none());

    let mut one_gib = range_chunks(0, GIGABYTE, false, PhysicalMemoryKind::Usable, true).unwrap();
    let leaf = one_gib.next().unwrap();
    assert_eq!(leaf.page_size, PageSize::OneGiB);
    assert_eq!(leaf.size, GIGABYTE);
    assert!(one_gib.next().is_none());
    let mut no_one_gib =
        range_chunks(0, GIGABYTE, false, PhysicalMemoryKind::Usable, false).unwrap();
    assert_eq!(no_one_gib.next().unwrap().page_size, PageSize::TwoMiB);
}

#[kani::proof]
#[kani::unwind(4)]
fn planner_rejects_invalid_range_endpoints() {
    assert!(matches!(
        range_chunks(0, 0, true, PhysicalMemoryKind::Usable, false),
        Err(MappingError::EmptyRange)
    ));
    assert!(matches!(
        range_chunks(
            FOUR_LEVEL_LIMIT - 1,
            FOUR_LEVEL_LIMIT + 1,
            false,
            PhysicalMemoryKind::Usable,
            false
        ),
        Err(MappingError::NonCanonicalRange)
    ));
}

#[kani::proof]
#[kani::unwind(5)]
fn shared_iterator_covers_mixed_sizes_at_four_level_endpoint() {
    let direct = kani::any();
    let end = FOUR_LEVEL_LIMIT;
    let start = end - TWO_MIB - PAGE_SIZE;
    let mut chunks = range_chunks(start, end, direct, PhysicalMemoryKind::Usable, false).unwrap();
    let first = chunks.next().unwrap();
    let last = chunks.next().unwrap();
    assert!(chunks.next().is_none());

    assert_eq!(first.physical_start, start);
    assert_eq!(first.page_size, PageSize::FourKiB);
    assert_eq!(last.physical_start, start + first.size);
    assert_eq!(last.page_size, PageSize::TwoMiB);
    assert_eq!(last.physical_start + last.size, end);
    let base = if direct { 0xffff_8000_0000_0000 } else { 0 };
    assert_eq!(first.virtual_start, base + first.physical_start);
    assert_eq!(last.virtual_start, base + last.physical_start);
    if direct {
        assert_eq!(last.virtual_start + (last.size - 1), u64::MAX);
    }
}

#[kani::proof]
fn shared_iterator_selects_base_pages_for_large_mmio_ranges() {
    let start = kani::any::<u64>();
    kani::assume(start <= FOUR_LEVEL_LIMIT - GIGABYTE && start % GIGABYTE == 0);
    let mut chunks = range_chunks(
        start,
        start + GIGABYTE,
        true,
        PhysicalMemoryKind::Mmio,
        true,
    )
    .unwrap();
    let first = chunks.next().unwrap();
    assert_eq!(first.page_size, PageSize::FourKiB);
    assert_eq!(first.size, PAGE_SIZE);
}

#[kani::proof]
fn first_leaf_preserves_aligned_range_invariant() {
    let start = kani::any::<u64>();
    let end = kani::any::<u64>();
    let direct = kani::any::<bool>();
    let mmio = kani::any::<bool>();
    let gigabyte_pages = kani::any::<bool>();
    kani::assume(start < end && end <= FOUR_LEVEL_LIMIT);
    kani::assume(start % PAGE_SIZE == 0 && end % PAGE_SIZE == 0);
    let kind = if mmio {
        PhysicalMemoryKind::Mmio
    } else {
        PhysicalMemoryKind::Usable
    };
    let chunk = range_chunks(start, end, direct, kind, gigabyte_pages)
        .unwrap()
        .next()
        .unwrap();
    let remaining = end - start;
    let can_use_gigabyte =
        !mmio && gigabyte_pages && start % GIGABYTE == 0 && remaining >= GIGABYTE;
    let can_use_two_mib = !mmio && start % TWO_MIB == 0 && remaining >= TWO_MIB;
    let expected = if can_use_gigabyte {
        (PageSize::OneGiB, GIGABYTE)
    } else if can_use_two_mib {
        (PageSize::TwoMiB, TWO_MIB)
    } else {
        (PageSize::FourKiB, PAGE_SIZE)
    };
    assert_eq!((chunk.page_size, chunk.size), expected);
    assert!(chunk.size <= remaining);
    assert_eq!(chunk.physical_start, start);
    assert_eq!(chunk.physical_start % chunk.size, 0);
    assert_eq!((chunk.physical_start + chunk.size) % PAGE_SIZE, 0);
    assert_eq!(chunk.virtual_start % chunk.size, 0);
    let virtual_start = if direct {
        0xffff_8000_0000_0000 + start
    } else {
        start
    };
    assert_eq!(chunk.virtual_start, virtual_start);
    assert!(chunk.virtual_start.checked_add(chunk.size - 1).is_some());
}

#[kani::proof]
fn boot_usable_frame_membership_matches_full_page_containment() {
    let start = kani::any::<u64>();
    let end = kani::any::<u64>();
    let frame_count = kani::any::<u64>();
    let frame = kani::any::<u64>();
    let fits = frame.checked_mul(PAGE_SIZE).is_some_and(|physical| {
        physical >= start
            && physical
                .checked_add(PAGE_SIZE)
                .is_some_and(|next| next <= end)
    });
    let expected = frame != 0 && frame < frame_count && fits;
    assert_eq!(
        boot_usable_frames(start, end, frame_count).contains(&frame),
        expected
    );
}
