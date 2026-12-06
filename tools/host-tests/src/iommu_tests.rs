//! Host-side unit tests for the pure IOMMU models:
//! - ACPI `DMAR` parser (Intel VT-d)
//! - ACPI `IVRS` parser (AMD-Vi)
//! - Per-domain `IovaAllocator`
//! - PCI bridge / alias `IommuGroup` resolver
//! - Intel VT-d & AMD-Vi hardware descriptor bitfields

use crate::dma::DmaConstraints;
use crate::iommu::{
    amdvi_tables::{
        AmdCommand, AmdEvent, AmdPte, DeviceTableEntry, dev_tab_base_reg, ring_base_reg,
    },
    dmar::{self, DRHD_INCLUDE_PCI_ALL, DmarError, SCOPE_PCI_ENDPOINT, SCOPE_PCI_SUB_HIERARCHY},
    group::{AliasHint, build_groups},
    iova::{IovaAllocator, MIN_IOVA, MSI_WINDOW_END, MSI_WINDOW_START, PAGE_SIZE},
    ivrs::{
        self, IVHD_TYPE_10, IVHD_TYPE_11, IVHD_TYPE_40, IVMD_FLAG_READ, IVMD_FLAG_UNITY,
        IVMD_FLAG_WRITE, IVMD_TYPE_RANGE, IVMD_TYPE_SPECIFIED, IvhdDeviceEntry, IvmdScope,
        IvrsError,
    },
    vtd_tables::{AddressWidth, ContextEntry, RootEntry, SlptEntry, VtdCaps, VtdFaultRecord},
};
use crate::pci::{
    config::{Address, CAPABILITY_PCIE},
    device::{HEADER_BRIDGE, PciDevice},
};

fn finalize_acpi_checksum(table: &mut [u8]) {
    let len = table.len() as u32;
    table[4..8].copy_from_slice(&len.to_le_bytes());
    table[9] = 0;
    let sum = table.iter().fold(0u8, |acc, &byte| acc.wrapping_add(byte));
    table[9] = 0u8.wrapping_sub(sum);
}

fn make_pci_device(address: Address, bridge_buses: Option<(u8, u8)>, pcie: bool) -> PciDevice {
    PciDevice {
        address,
        vendor: 0x8086,
        device_id: 0x1234,
        class: if bridge_buses.is_some() { 0x06 } else { 0x02 },
        subclass: if bridge_buses.is_some() { 0x04 } else { 0x00 },
        prog_if: 0,
        revision: 0,
        header_type: if bridge_buses.is_some() {
            HEADER_BRIDGE
        } else {
            0
        },
        multifunction: false,
        bars: [None; 6],
        interrupt_line: 0xff,
        interrupt_pin: 0,
        capabilities: if pcie {
            vec![(CAPABILITY_PCIE, 0x40)]
        } else {
            Vec::new()
        },
        bridge_buses,
    }
}

#[test]
fn dmar_parses_drhd_rmrr_and_skips_unknown() {
    let mut table = vec![0u8; 48];
    table[0..4].copy_from_slice(b"DMAR");
    table[36] = 47; // HAW = 48 bits
    table[37] = 0x01; // INTR_REMAP flag

    // DRHD 0 (specific scope: PCI endpoint 00:02.0)
    let mut drhd0 = vec![0u8; 16 + 8];
    let drhd0_len = drhd0.len() as u16;
    drhd0[0..2].copy_from_slice(&0u16.to_le_bytes()); // Type 0 = DRHD
    drhd0[2..4].copy_from_slice(&drhd0_len.to_le_bytes());
    drhd0[4] = 0; // not INCLUDE_PCI_ALL
    drhd0[6..8].copy_from_slice(&0u16.to_le_bytes());
    drhd0[8..16].copy_from_slice(&0xfed9_0000u64.to_le_bytes());
    // Device scope: PCI Endpoint, len 8, bus 0, path (2, 0)
    drhd0[16] = SCOPE_PCI_ENDPOINT;
    drhd0[17] = 8;
    drhd0[21] = 0; // start_bus
    drhd0[22] = 2; // dev
    drhd0[23] = 0; // fn
    table.extend_from_slice(&drhd0);

    // DRHD 1 (INCLUDE_PCI_ALL)
    let mut drhd1 = vec![0u8; 16];
    drhd1[0..2].copy_from_slice(&0u16.to_le_bytes());
    drhd1[2..4].copy_from_slice(&16u16.to_le_bytes());
    drhd1[4] = DRHD_INCLUDE_PCI_ALL;
    drhd1[8..16].copy_from_slice(&0xfed9_1000u64.to_le_bytes());
    table.extend_from_slice(&drhd1);

    // RMRR (0x10000..=0x1ffff for sub-hierarchy 00:1c.0 -> (1, 0))
    let mut rmrr = vec![0u8; 24 + 10];
    let rmrr_len = rmrr.len() as u16;
    rmrr[0..2].copy_from_slice(&1u16.to_le_bytes());
    rmrr[2..4].copy_from_slice(&rmrr_len.to_le_bytes());
    rmrr[8..16].copy_from_slice(&0x0001_0000u64.to_le_bytes());
    rmrr[16..24].copy_from_slice(&0x0001_ffffu64.to_le_bytes());
    rmrr[24] = SCOPE_PCI_SUB_HIERARCHY;
    rmrr[25] = 10;
    rmrr[29] = 0;
    rmrr[30] = 0x1c;
    rmrr[31] = 0;
    rmrr[32] = 1;
    rmrr[33] = 0;
    table.extend_from_slice(&rmrr);

    // Unknown/ATSR structure (Type 2, length 8) must be skipped cleanly.
    let mut atsr = vec![0u8; 8];
    atsr[0..2].copy_from_slice(&2u16.to_le_bytes());
    atsr[2..4].copy_from_slice(&8u16.to_le_bytes());
    table.extend_from_slice(&atsr);

    finalize_acpi_checksum(&mut table);
    let parsed = dmar::parse(&table).expect("valid DMAR table");
    assert_eq!(parsed.host_address_width, 48);
    assert_eq!(parsed.drhds.len(), 2);
    assert!(!parsed.drhds[0].include_pci_all());
    assert_eq!(parsed.drhds[0].register_base, 0xfed9_0000);
    assert_eq!(parsed.drhds[0].scopes[0].path, vec![(2, 0)]);
    assert!(parsed.drhds[1].include_pci_all());
    assert_eq!(parsed.drhds[1].register_base, 0xfed9_1000);
    assert_eq!(parsed.rmrrs.len(), 1);
    assert_eq!(parsed.rmrrs[0].base_address, 0x10000);
    assert_eq!(parsed.rmrrs[0].end_exclusive(), 0x20000);
    assert_eq!(parsed.rmrrs[0].scopes[0].path, vec![(0x1c, 0), (1, 0)]);

    // Corrupt checksum fails.
    table[37] ^= 0xff;
    assert_eq!(dmar::parse(&table), Err(DmarError::BadChecksum));
}

#[test]
fn ivrs_parses_ivhd_precedence_entries_and_ivmd() {
    let mut table = vec![0u8; 48];
    table[0..4].copy_from_slice(b"IVRS");
    // IVinfo: EFRSup=1, PAsize=47 (48-bit), VAsize=47 (48-bit).
    let iv_info: u32 = 1 | (47 << 8) | (47 << 15);
    table[36..40].copy_from_slice(&iv_info.to_le_bytes());

    // IVHD type 0x10 (24-byte header) for dev_id 0x0010, base 0xfeb0_0000
    let mut ivhd10 = vec![0u8; 24 + 4];
    let ivhd10_len = ivhd10.len() as u16;
    ivhd10[0] = IVHD_TYPE_10;
    ivhd10[2..4].copy_from_slice(&ivhd10_len.to_le_bytes());
    ivhd10[4..6].copy_from_slice(&0x0010u16.to_le_bytes());
    ivhd10[8..16].copy_from_slice(&0xfeb0_0000u64.to_le_bytes());
    // Entry: Select 0x0020
    ivhd10[24] = 0x02;
    ivhd10[25..27].copy_from_slice(&0x0020u16.to_le_bytes());
    table.extend_from_slice(&ivhd10);

    // IVHD type 0x40 (40-byte header) for the SAME dev_id 0x0010 -> must replace 0x10!
    let mut ivhd40 = vec![0u8; 40];
    ivhd40[0] = IVHD_TYPE_40;
    ivhd40[4..6].copy_from_slice(&0x0010u16.to_le_bytes());
    ivhd40[8..16].copy_from_slice(&0xfeb0_0000u64.to_le_bytes());
    ivhd40[24..32].copy_from_slice(&0x1234_5678_9abc_def0u64.to_le_bytes());
    // Device entries:
    // 1. All (0x01, 4 bytes)
    ivhd40.extend_from_slice(&[0x01, 0, 0, 0]);
    // 2. Range 0x0100..=0x0107 (0x03 + 0x04)
    ivhd40.extend_from_slice(&[0x03, 0x00, 0x01, 0]);
    ivhd40.extend_from_slice(&[0x04, 0x07, 0x01, 0]);
    // 3. Alias Select: 0x0208 aliases to 0x0100 (0x42, 8 bytes)
    ivhd40.extend_from_slice(&[0x42, 0x08, 0x02, 0, 0, 0x00, 0x01, 0]);
    // 4. Special IOAPIC entry (0x48, 8 bytes)
    ivhd40.extend_from_slice(&[0x48, 0, 0, 0, 1, 0xfa, 0x00, 1]);
    let len40 = ivhd40.len() as u16;
    ivhd40[2..4].copy_from_slice(&len40.to_le_bytes());
    table.extend_from_slice(&ivhd40);

    // Also include IVHD 0x11 AFTER 0x40 for same dev_id -> 0x40 must STILL win!
    let mut ivhd11 = vec![0u8; 40];
    ivhd11[0] = IVHD_TYPE_11;
    ivhd11[2..4].copy_from_slice(&40u16.to_le_bytes());
    ivhd11[4..6].copy_from_slice(&0x0010u16.to_le_bytes());
    ivhd11[8..16].copy_from_slice(&0xfeb0_0000u64.to_le_bytes());
    table.extend_from_slice(&ivhd11);

    // IVMD specified device 0x0018, unity RW
    let mut ivmd1 = vec![0u8; 32];
    ivmd1[0] = IVMD_TYPE_SPECIFIED;
    ivmd1[1] = IVMD_FLAG_UNITY | IVMD_FLAG_READ | IVMD_FLAG_WRITE;
    ivmd1[2..4].copy_from_slice(&32u16.to_le_bytes());
    ivmd1[4..6].copy_from_slice(&0x0018u16.to_le_bytes());
    ivmd1[16..24].copy_from_slice(&0x0008_0000u64.to_le_bytes());
    ivmd1[24..32].copy_from_slice(&0x0000_4000u64.to_le_bytes());
    table.extend_from_slice(&ivmd1);

    // IVMD range 0x0100..=0x01ff
    let mut ivmd2 = vec![0u8; 32];
    ivmd2[0] = IVMD_TYPE_RANGE;
    ivmd2[1] = IVMD_FLAG_UNITY | IVMD_FLAG_READ;
    ivmd2[2..4].copy_from_slice(&32u16.to_le_bytes());
    ivmd2[4..6].copy_from_slice(&0x0100u16.to_le_bytes());
    ivmd2[6..8].copy_from_slice(&0x01ffu16.to_le_bytes());
    ivmd2[16..24].copy_from_slice(&0x0020_0000u64.to_le_bytes());
    ivmd2[24..32].copy_from_slice(&0x0001_0000u64.to_le_bytes());
    table.extend_from_slice(&ivmd2);

    finalize_acpi_checksum(&mut table);
    let parsed = ivrs::parse(&table).expect("valid IVRS table");
    assert!(parsed.efr_supported);
    assert_eq!(parsed.pa_size, 48);
    assert_eq!(parsed.va_size, 48);
    assert_eq!(parsed.ivhds.len(), 1);
    assert_eq!(parsed.ivhds[0].block_type, IVHD_TYPE_40);
    assert_eq!(parsed.ivhds[0].efr_image, Some(0x1234_5678_9abc_def0));
    assert!(parsed.ivhds[0].covers(0x0300));
    assert_eq!(
        parsed.ivhds[0].entries,
        vec![
            IvhdDeviceEntry::All,
            IvhdDeviceEntry::Range {
                start: 0x0100,
                end: 0x0107
            },
            IvhdDeviceEntry::AliasSelect {
                dev_id: 0x0208,
                alias_id: 0x0100
            },
            IvhdDeviceEntry::Special {
                handle: 1,
                dev_id: 0x00fa,
                variety: 1
            },
        ]
    );
    assert_eq!(parsed.ivmds.len(), 2);
    assert_eq!(parsed.ivmds[0].scope, IvmdScope::Device(0x0018));
    assert!(parsed.ivmds[0].applies_to(0x0018));
    assert!(!parsed.ivmds[0].applies_to(0x0019));
    assert!(parsed.ivmds[1].applies_to(0x0155));

    // Unterminated range must be rejected.
    let mut bad = vec![0u8; 48 + 24 + 4];
    bad[0..4].copy_from_slice(b"IVRS");
    bad[48] = IVHD_TYPE_10;
    bad[50..52].copy_from_slice(&28u16.to_le_bytes());
    bad[72] = 0x03; // Start of Range with no matching End of Range
    finalize_acpi_checksum(&mut bad);
    assert_eq!(ivrs::parse(&bad), Err(IvrsError::InvalidDeviceEntry));
}

#[test]
fn iova_allocator_honors_limits_msi_window_rmrr_boundaries_and_coalescing() {
    let mut alloc = IovaAllocator::new(39);
    assert_eq!(alloc.max_iova(), 1u64 << 39);

    // Top-down allocation below 256 MiB (EDU_LIMIT).
    let limit = 1u64 << 28;
    let a = alloc.alloc(1, DmaConstraints::below(limit)).unwrap();
    let b = alloc.alloc(1, DmaConstraints::below(limit)).unwrap();
    assert_eq!(a, limit - PAGE_SIZE);
    assert_eq!(b, limit - 2 * PAGE_SIZE);

    // Freeing coalesces and allows re-allocating the exact top slot.
    alloc.free(b, 1);
    alloc.free(a, 1);
    let combined = alloc.alloc(2, DmaConstraints::below(limit)).unwrap();
    assert_eq!(combined, limit - 2 * PAGE_SIZE);
    alloc.free(combined, 2);

    // MSI aperture [0xFEE0_0000, 0xFEF0_0000) is never handed out.
    let near_msi = alloc
        .alloc(4, DmaConstraints::below(MSI_WINDOW_END))
        .unwrap();
    assert!(near_msi + 4 * PAGE_SIZE <= MSI_WINDOW_START);

    // RMRR reservation is skipped.
    alloc.reserve(0x0fff_0000, 0x1000_0000);
    let below_rmrr = alloc.alloc(1, DmaConstraints::below(limit)).unwrap();
    assert_eq!(below_rmrr, 0x0fff_0000 - PAGE_SIZE);

    // Alignment and 64 KiB boundary constraints.
    let aligned = alloc
        .alloc(
            4,
            DmaConstraints {
                limit: 1 << 32,
                alignment: 64 * 1024,
                boundary: Some(64 * 1024),
            },
        )
        .unwrap();
    assert_eq!(aligned % (64 * 1024), 0);
    assert_eq!(
        aligned / (64 * 1024),
        (aligned + 4 * PAGE_SIZE - 1) / (64 * 1024)
    );

    // Exhaustion below MIN_IOVA returns None.
    assert_eq!(alloc.alloc(1, DmaConstraints::below(MIN_IOVA)), None);
}

#[test]
fn iommu_groups_isolate_pcie_and_alias_conventional_bridges() {
    let pcie_root = make_pci_device(Address::new(0, 0, 0), None, true);
    let edu = make_pci_device(Address::new(0, 4, 0), None, true);
    // Conventional PCI-to-PCI bridge on bus 0 -> secondary bus 1 (no PCIe cap).
    let pci_bridge = make_pci_device(Address::new(0, 3, 0), Some((1, 1)), false);
    let ac97 = make_pci_device(Address::new(1, 1, 0), None, false);
    let sibling = make_pci_device(Address::new(1, 2, 0), None, false);
    // Firmware alias hint: 00:05.0 aliases to 00:06.0.
    let aliased_a = make_pci_device(Address::new(0, 5, 0), None, true);
    let aliased_b = make_pci_device(Address::new(0, 5, 1), None, true);

    let devices = vec![
        pcie_root, edu, pci_bridge, ac97, sibling, aliased_a, aliased_b,
    ];
    let hints = vec![
        AliasHint {
            dev_id: Address::new(0, 5, 0).requester_id(),
            alias_id: Address::new(0, 6, 0).requester_id(),
        },
        AliasHint {
            dev_id: Address::new(0, 5, 1).requester_id(),
            alias_id: Address::new(0, 6, 0).requester_id(),
        },
    ];

    let groups = build_groups(&devices, &hints);
    // `edu` is in its own singleton group.
    let edu_group = groups
        .iter()
        .find(|g| g.contains_device(Address::new(0, 4, 0)))
        .unwrap();
    assert_eq!(edu_group.members, vec![Address::new(0, 4, 0)]);
    assert_eq!(
        edu_group.requester_ids,
        vec![Address::new(0, 4, 0).requester_id()]
    );

    // `ac97` and `sibling` share one group with bridge + secondary 01:00.0 aliases.
    let bridge_group = groups
        .iter()
        .find(|g| g.contains_device(Address::new(1, 1, 0)))
        .unwrap();
    assert!(bridge_group.contains_device(Address::new(1, 2, 0)));
    assert!(
        bridge_group
            .requester_ids
            .contains(&Address::new(0, 3, 0).requester_id())
    );
    assert!(
        bridge_group
            .requester_ids
            .contains(&Address::new(1, 0, 0).requester_id())
    );

    // Firmware-aliased devices share one group.
    let alias_group = groups
        .iter()
        .find(|g| g.contains_device(Address::new(0, 5, 0)))
        .unwrap();
    assert!(alias_group.contains_device(Address::new(0, 5, 1)));
    assert!(
        alias_group
            .requester_ids
            .contains(&Address::new(0, 6, 0).requester_id())
    );
}

#[test]
fn vtd_table_and_fault_encodings() {
    let caps = VtdCaps::new(
        2 | (1 << 7) | (0b00110 << 8) | (47 << 16) | (0x20 << 24) | (3 << 40),
        1 | (1 << 6) | (0x10 << 8),
    );
    assert_eq!(caps.max_domains(), 256);
    assert!(caps.caching_mode());
    assert!(caps.supports_39bit());
    assert!(caps.supports_48bit());
    assert_eq!(caps.mgaw(), 48);
    assert_eq!(caps.fault_reg_offset(), 0x200);
    assert_eq!(caps.num_fault_regs(), 4);
    assert!(caps.coherent());
    assert!(caps.pass_through());
    assert_eq!(caps.iotlb_reg_offset(), 0x100);

    let root = RootEntry::present(0x1234_5000);
    assert!(root.is_present());
    assert_eq!(root.context_table_phys(), 0x1234_5000);

    let ctx = ContextEntry::translated(0x5678_9000, 42, AddressWidth::Bits48);
    assert!(ctx.is_present());
    assert_eq!(ctx.translation_type(), 0);
    assert_eq!(ctx.slpt_phys(), 0x5678_9000);
    assert_eq!(ctx.domain_id(), 42);
    assert_eq!(ctx.aw(), 0b010);

    let pt_ctx = ContextEntry::passthrough(7, AddressWidth::Bits39);
    assert_eq!(pt_ctx.translation_type(), 0b10);
    assert_eq!(pt_ctx.domain_id(), 7);

    let leaf = SlptEntry::leaf(0x9abc_d000, true, false, true);
    assert!(leaf.is_present());
    assert!(leaf.readable());
    assert!(!leaf.writable());
    assert_eq!(leaf.phys(), 0x9abc_d000);

    // Fault record: F=1, T=0 (write), reason=0x05 (write fault), SID=0x0020, FI=0x0fff_f000.
    let high = (1u64 << 63) | (0x05u64 << 32) | 0x0020;
    let record = VtdFaultRecord::decode(0x0fff_f000, high).expect("fault present");
    assert!(record.is_write);
    assert_eq!(record.reason, 0x05);
    assert_eq!(record.source_id, 0x0020);
    assert_eq!(record.fault_info, 0x0fff_f000);
    assert_eq!(VtdFaultRecord::decode(0, 0), None);
}

#[test]
fn amdvi_table_command_and_event_encodings() {
    assert_eq!(dev_tab_base_reg(0x0010_0000, 16 * 1024), 0x0010_0003);
    assert_eq!(ring_base_reg(0x0020_0000, 8), 0x0800_0000_0020_0000);

    let dte = DeviceTableEntry::translated(0x0030_0000, 17, 4);
    assert!(dte.is_valid());
    assert!(dte.translation_valid());
    assert_eq!(dte.mode(), 4);
    assert_eq!(dte.pt_root_phys(), 0x0030_0000);
    assert_eq!(dte.domain_id(), 17);
    assert!(dte.ir());
    assert!(dte.iw());
    assert_eq!(dte.words[1] >> 42, 0); // GCR3 upper bits must stay zero when GV=0
    assert_eq!((dte.words[2] >> 60) & 0x3, 0b01); // IntCtl = forward in words[2]

    let pt = DeviceTableEntry::passthrough(3);
    assert!(pt.is_valid());
    assert_eq!(pt.mode(), 0);
    assert!(pt.ir() && pt.iw());

    let blocked = DeviceTableEntry::blocked(4);
    assert!(blocked.is_valid());
    assert!(!blocked.ir() && !blocked.iw());

    let dir = AmdPte::directory(0x0040_0000, 3);
    assert!(dir.is_present());
    assert_eq!(dir.next_level(), 3);
    assert_eq!(dir.phys(), 0x0040_0000);
    assert!(dir.readable() && dir.writable());

    let leaf = AmdPte::leaf(0x0050_0000, true, false);
    assert!(leaf.is_present());
    assert_eq!(leaf.next_level(), 0);
    assert!(leaf.readable());
    assert!(!leaf.writable());

    let cw = AmdCommand::completion_wait(0x0001_0000_0040_0008, 0x1122_3344_5566_7788);
    assert_eq!(cw.opcode(), AmdCommand::OP_COMPLETION_WAIT);
    assert_eq!(cw.words[0] & 0x7, 0x5); // S=1, F=1
    assert_eq!(cw.words[1] & 0x000f_ffff, 0x0001_0000);
    assert_eq!(cw.words[2], 0x5566_7788);
    assert_eq!(cw.words[3], 0x1122_3344);

    let inv = AmdCommand::invalidate_domain_pages(17);
    assert_eq!(inv.opcode(), AmdCommand::OP_INVALIDATE_IOMMU_PAGES);
    assert_eq!(inv.words[1] & 0xffff, 17);
    assert_eq!(inv.words[2] & 0x3, 0x3); // S=1, PDE=1

    // IO_PAGE_FAULT: dev=0x0020, domain=5, PR=1, RW=1 (write), addr=0x0fff_f000.
    let words = [
        0x0020,
        (u32::from(AmdEvent::CODE_IO_PAGE_FAULT) << 28) | (1 << 21) | (1 << 20) | 5,
        0x0fff_f000,
        0,
    ];
    assert_eq!(
        AmdEvent::decode(words),
        AmdEvent::IoPageFault {
            device_id: 0x0020,
            domain_id: 5,
            address: 0x0fff_f000,
            is_write: true,
            present: true,
            flags: (1 << 5) | (1 << 4),
        }
    );
}
