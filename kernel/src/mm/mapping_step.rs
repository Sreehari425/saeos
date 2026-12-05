// Shared executable expressions for the mapping planner and its Verus proof.
macro_rules! mapping_address {
    ($physical:expr, $direct:expr) => {
        if $direct {
            KERNEL_VIRT_BASE + $physical
        } else {
            $physical
        }
    };
}

macro_rules! mapping_step {
    ($physical:expr, $end:expr, $direct:expr, $mmio:expr, $gigabyte_pages:expr,
     $gigabyte:expr, $two_mib:expr, $base:expr) => {{
        let remaining = $end - $physical;
        let (size, page_size) =
            if !$mmio && $gigabyte_pages && $physical % GIGABYTE == 0 && remaining >= GIGABYTE {
                (GIGABYTE, $gigabyte)
            } else if !$mmio && $physical % TWO_MIB == 0 && remaining >= TWO_MIB {
                (TWO_MIB, $two_mib)
            } else {
                (PAGE_SIZE, $base)
            };
        let virtual_start = mapping_address!($physical, $direct);
        ($physical + size, virtual_start, size, page_size)
    }};
}
