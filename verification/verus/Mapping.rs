use vstd::prelude::*;

include!("../../kernel/src/mm/mapping_step.rs");

verus! {

const PAGE_SIZE: u64 = 4096;
const TWO_MIB: u64 = 2097152;
const GIGABYTE: u64 = 1073741824;
const FOUR_LEVEL_LIMIT: u64 = 140737488355328;
const KERNEL_VIRT_BASE: u64 = 0xffff_8000_0000_0000;

// The byte sizes corresponding to choosePage in the Lean mapping specification.
spec fn specified_leaf(physical: int, remaining: int, mmio: bool, gigabyte_pages: bool) -> int {
    if mmio {
        4096
    } else if gigabyte_pages && physical % 1073741824 == 0 && remaining >= 1073741824 {
        1073741824
    } else if physical % 2097152 == 0 && remaining >= 2097152 {
        2097152
    } else {
        4096
    }
}

fn verify_mapping_step(physical: u64, end: u64, direct: bool, mmio: bool, gigabyte_pages: bool)
    -> (step: (u64, u64, u64, ()))
    requires
        physical < end,
        end <= FOUR_LEVEL_LIMIT,
        physical % PAGE_SIZE == 0,
        end % PAGE_SIZE == 0,
    ensures
        step.2 as int == specified_leaf(physical as int, end as int - physical as int,
            mmio, gigabyte_pages),
        step.0 as int == physical as int + step.2 as int,
        physical < step.0 && step.0 <= end && step.0 % PAGE_SIZE == 0,
        step.2 > 0 && physical % step.2 == 0 && step.1 % step.2 == 0,
        direct ==> step.1 as int == KERNEL_VIRT_BASE as int + physical as int
            && step.1 as int + step.2 as int <= 18446744073709551616int,
        !direct ==> step.1 == physical && step.1 as int + step.2 as int <= FOUR_LEVEL_LIMIT,
{
    mapping_step!(physical, end, direct, mmio, gigabyte_pages, (), (), ())
}

} // verus!
