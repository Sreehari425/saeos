//! Host-side unit tests for the pure IOMMU models:
//! - ACPI `DMAR` parser (Intel VT-d)
//! - ACPI `IVRS` parser (AMD-Vi)
//! - Per-domain `IovaAllocator`
//! - PCI bridge / alias `IommuGroup` resolver
//! - Intel VT-d & AMD-Vi hardware descriptor bitfields

use crate::dma::DmaConstraints;
use crate::iommu::{
    amdvi_tables::{
        AmdCommand, AmdEvent, AmdIrte, AmdIrte128, AmdPte, DeviceTableEntry, dev_tab_base_reg,
        ring_base_reg,
    },
    dmar::{
        self, DRHD_INCLUDE_PCI_ALL, DeviceScope, DmarError, SCOPE_IOAPIC, SCOPE_MSI_CAPABLE_HPET,
        SCOPE_PCI_ENDPOINT, SCOPE_PCI_SUB_HIERARCHY, resolve_scope_sid,
    },
    group::{AliasHint, build_groups},
    iova::{IovaAllocator, MIN_IOVA, MSI_WINDOW_END, MSI_WINDOW_START, PAGE_SIZE},
    ivrs::{
        self, IVHD_TYPE_10, IVHD_TYPE_11, IVHD_TYPE_40, IVMD_FLAG_READ, IVMD_FLAG_UNITY,
        IVMD_FLAG_WRITE, IVMD_TYPE_RANGE, IVMD_TYPE_SPECIFIED, IvhdDeviceEntry, IvmdScope,
        IvrsError,
    },
    vtd_tables::{
        AddressWidth, ContextEntry, QiDescriptor, RootEntry, SlptEntry, VtdCaps, VtdFaultRecord,
        VtdIrte, iqa_reg, irta_reg, remappable_ioapic_rte, remappable_msi_address,
    },
};
use crate::pci::{
    config::{Address, CAPABILITY_MSIX, CAPABILITY_PCIE, ConfigSpace},
    device::{HEADER_BRIDGE, PciDevice},
    mcfg::{self, ECAM_BUS_BYTES, McfgError},
    msix::MsixCapability,
};
use crate::vmap::VmapAllocator;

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
            segment: 0,
            dev_id: Address::new(0, 5, 0).requester_id(),
            alias_id: Address::new(0, 6, 0).requester_id(),
        },
        AliasHint {
            segment: 0,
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

#[test]
fn vtd_qi_ir_and_2m_encodings() {
    // Capabilities: 2M SLLPS (bit 34), MAMV=9 (bits 53:48), ECAP.QI (bit 1), ECAP.IR (bit 3), EIM (bit 4).
    let caps = VtdCaps::new((1 << 34) | (9 << 48), (1 << 1) | (1 << 3) | (1 << 4));
    assert!(caps.supports_2m_pages());
    assert_eq!(caps.mamv(), 9);
    assert!(caps.qi());
    assert!(caps.ir());
    assert!(caps.eim());

    // 2 MiB SLPT super-page leaf.
    let huge = SlptEntry::leaf_2m(0x0040_0000, true, true, true);
    assert!(huge.is_present());
    assert!(huge.is_superpage());
    assert_eq!(huge.phys_2m(), 0x0040_0000);
    assert!(huge.readable() && huge.writable());
    assert!(!SlptEntry::leaf(0x0040_0000, true, true, false).is_superpage());

    // IQA & IRTA register encodings.
    assert_eq!(iqa_reg(0x0012_3000, 0), 0x0012_3000);
    assert_eq!(irta_reg(0x0023_4000, 7, false), 0x0023_4007);
    assert_eq!(irta_reg(0x0023_4000, 7, true), 0x0023_4807);

    // QI descriptors.
    let cc = QiDescriptor::context_domain(12);
    assert_eq!(cc.descriptor_type(), QiDescriptor::TYPE_CONTEXT as u8);
    assert_eq!((cc.low >> 4) & 0x3, 0b10);
    assert_eq!((cc.low >> 16) & 0xffff, 12);

    let iotlb_2m = QiDescriptor::iotlb_page(5, 0x0080_0000, 9);
    assert_eq!(iotlb_2m.descriptor_type(), QiDescriptor::TYPE_IOTLB as u8);
    assert_eq!((iotlb_2m.low >> 16) & 0xffff, 5);
    assert_eq!(iotlb_2m.high, 0x0080_0009);

    let iec_g = QiDescriptor::iec_global();
    assert_eq!(iec_g.descriptor_type(), QiDescriptor::TYPE_IEC as u8);
    assert_eq!(iec_g.low & (1 << 4), 0);

    let iec_i = QiDescriptor::iec_index(0x2a, 0);
    assert_eq!(iec_i.low & (1 << 4), 1 << 4);
    assert_eq!((iec_i.low >> 32) & 0xffff, 0x2a);

    let wait = QiDescriptor::wait(0x0050_0004, 0xdead_beef);
    assert_eq!(wait.descriptor_type(), QiDescriptor::TYPE_WAIT as u8);
    assert_eq!(wait.low & (1 << 5), 1 << 5); // SW
    assert_eq!(wait.low & (1 << 6), 1 << 6); // FN
    assert_eq!(wait.low >> 32, 0xdead_beef);
    assert_eq!(wait.high, 0x0050_0004);

    // VT-d IRTE (xAPIC mode, SVT=0b01 exact SID match).
    let irte = VtdIrte::remapped(0x03, 0x45, true, 0x00f8);
    assert!(irte.is_present());
    assert_eq!(irte.dest_apic_id(), 0x03);
    assert_eq!(irte.vector(), 0x45);
    assert!(irte.level_triggered());
    assert_eq!(irte.source_id(), 0x00f8);
    assert_eq!(irte.svt(), 0b01);

    // Remappable MSI address & IOAPIC RTE encodings (including bit 15 of handle).
    let msi_addr = remappable_msi_address(0x0015);
    assert_eq!(msi_addr & 0xfff0_0000, 0xfee0_0000);
    assert_ne!(msi_addr & (1 << 4), 0); // remappable format
    assert_eq!((msi_addr >> 5) & 0x7fff, 0x0015);
    assert_eq!(msi_addr & (1 << 2), 0);

    let msi_addr_hi = remappable_msi_address(0x8003);
    assert_eq!((msi_addr_hi >> 5) & 0x7fff, 0x0003);
    assert_ne!(msi_addr_hi & (1 << 2), 0); // handle bit 15

    let (rte_lo, rte_hi) = remappable_ioapic_rte(0x8007, 0x24, true, true, false);
    assert_eq!(rte_lo & 0xff, 0x24);
    assert_ne!(rte_lo & (1 << 11), 0); // handle bit 15
    assert_ne!(rte_lo & (1 << 13), 0); // active low
    assert_ne!(rte_lo & (1 << 15), 0); // level
    assert_eq!(rte_lo & (1 << 16), 0); // unmasked
    assert_ne!(rte_hi & (1 << 16), 0); // remappable bit 48
    assert_eq!((rte_hi >> 17) & 0x7fff, 0x0007);

    // Multi-hop DMAR SCOPE_IOAPIC SID resolution.
    let scope = DeviceScope {
        scope_type: SCOPE_IOAPIC,
        enumeration_id: 0,
        start_bus: 0,
        path: vec![(0x1e, 0), (0x1f, 0)],
    };
    let sid = resolve_scope_sid(&scope, |bus, dev, func| {
        (bus == 0 && dev == 0x1e && func == 0).then_some(2)
    });
    assert_eq!(sid, Some((2u16 << 8) | (0x1fu16 << 3)));
}

#[test]
fn amdvi_ir_and_2m_encodings() {
    let base_dte = DeviceTableEntry::translated(0x0030_0000, 9, 4);
    let ir_dte = base_dte.with_interrupt_table(0x0050_0000, 9);
    assert!(ir_dte.interrupt_valid());
    assert_eq!(ir_dte.int_ctl(), 0b10); // remap
    assert_eq!(ir_dte.int_tab_len(), 9); // 512 entries
    assert_eq!(ir_dte.irt_root_phys(), 0x0050_0000);
    // DMA translation fields preserved untouched.
    assert_eq!(ir_dte.pt_root_phys(), 0x0030_0000);
    assert_eq!(ir_dte.domain_id(), 9);

    let irte = AmdIrte::remapped(0x02, 0x41, true);
    assert!(irte.is_enabled());
    assert!(irte.request_eoi());
    assert_eq!(irte.destination(), 0x02);
    assert_eq!(irte.vector(), 0x41);

    let inv_irt = AmdCommand::invalidate_interrupt_table(0x00fa);
    assert_eq!(inv_irt.opcode(), AmdCommand::OP_INVALIDATE_INTERRUPT_TABLE);
    assert_eq!(inv_irt.words[0], 0x00fa);

    let huge = AmdPte::leaf_2m(0x0060_0000, true, true);
    assert!(huge.is_present());
    assert!(huge.is_leaf());
    assert_eq!(huge.next_level(), 0);
    assert_eq!(huge.phys_2m(), 0x0060_0000);
    assert!(!AmdPte::directory(0x0060_0000, 1).is_leaf());

    // Table 58 size-encoded invalidation: 2 MiB sets bits 19:12 = 0xff, bit 20 = 0.
    let inv_2m = AmdCommand::invalidate_pages_sized(7, 0x0080_0000, 2 * 1024 * 1024);
    assert_eq!(inv_2m.opcode(), AmdCommand::OP_INVALIDATE_IOMMU_PAGES);
    assert_eq!(inv_2m.words[1] & 0xffff, 7);
    assert_eq!(inv_2m.words[2], 0x008f_f003); // 0x0080_0000 | 0x000f_f000 | S(1) | PDE(2)
    assert_eq!(inv_2m.words[3], 0);

    // 8 KiB sets bit 12 = 0, S = 1, PDE = 1.
    let inv_8k = AmdCommand::invalidate_pages_sized(7, 0x0001_0000, 8192);
    assert_eq!(inv_8k.words[2], 0x0001_0003);
}

#[test]
fn vmap_allocator_splits_coalesces_and_recovers() {
    let base = 0xffff_c000_8000_0000u64;
    let mut alloc = VmapAllocator::new(base, 16 * PAGE_SIZE);
    assert_eq!(alloc.free_pages(), 16);

    let a = alloc.alloc(4).unwrap();
    let b = alloc.alloc(6).unwrap();
    let c = alloc.alloc(6).unwrap();
    assert_eq!(a, base);
    assert_eq!(b, base + 4 * PAGE_SIZE);
    assert_eq!(c, base + 10 * PAGE_SIZE);
    assert_eq!(alloc.free_pages(), 0);
    assert_eq!(alloc.alloc(1), None);

    // Free middle and first -> must coalesce into a 10-page span.
    alloc.free(b, 6);
    alloc.free(a, 4);
    assert_eq!(alloc.free_pages(), 10);
    let big = alloc.alloc(10).unwrap();
    assert_eq!(big, base);

    // Free all -> single 16-page span recovered.
    alloc.free(c, 6);
    alloc.free(big, 10);
    assert_eq!(alloc.free_pages(), 16);
    assert_eq!(alloc.alloc(16), Some(base));
    assert_eq!(alloc.alloc(0), None);
}

#[test]
fn x2apic_irte_and_1g_huge_page_encodings() {
    // VT-d 1 GiB SLLPS (bit 35) + 2 MiB SLLPS (bit 34).
    let caps = VtdCaps::new(
        (1 << 34) | (1 << 35) | (18 << 48),
        (1 << 1) | (1 << 3) | (1 << 4),
    );
    assert!(caps.supports_2m_pages());
    assert!(caps.supports_1g_pages());
    assert_eq!(caps.mamv(), 18);

    // VT-d 1 GiB SLPT PDPT leaf.
    let vtd_1g = SlptEntry::leaf_1g(0x0000_0001_4000_0000, true, false, true);
    assert!(vtd_1g.is_present());
    assert!(vtd_1g.is_superpage());
    assert!(vtd_1g.readable() && !vtd_1g.writable());
    assert_eq!(vtd_1g.phys_1g(), 0x0000_0001_4000_0000);

    // VT-d x2APIC IRTE places the full 32-bit x2APIC ID in low[63:32].
    let vtd_x2 = VtdIrte::remapped_x2apic(0x1234_5678, 0x51, false, 0x0108);
    assert!(vtd_x2.is_present());
    assert_eq!(vtd_x2.dest_apic_id_x2apic(), 0x1234_5678);
    assert_eq!(vtd_x2.vector(), 0x51);
    assert!(!vtd_x2.level_triggered());
    assert_eq!(vtd_x2.source_id(), 0x0108);
    assert_eq!(vtd_x2.svt(), 0b01);

    // AMD-Vi 128-bit x2APIC IRTE (`GAEn = 1`, Spec Table 22):
    // low[31:8] = dest[23:0], high[7:0] = vector, high[63:56] = dest[31:24].
    let amd_x2 = AmdIrte128::remapped_x2apic(0xab12_3456, 0x62, true);
    assert!(amd_x2.is_enabled());
    assert!(amd_x2.request_eoi());
    assert_eq!(amd_x2.destination(), 0xab12_3456);
    assert_eq!(amd_x2.vector(), 0x62);
    assert_eq!(amd_x2.high & 0xff, 0x62);
    assert_eq!(amd_x2.high >> 56, 0xab);

    // AMD-Vi 1 GiB leaf PTE (`NextLevel = 0`) + Table 58 1 GiB invalidation mask.
    let amd_1g = AmdPte::leaf_1g(0x0000_0002_0000_0000, true, true);
    assert!(amd_1g.is_present());
    assert!(amd_1g.is_leaf());
    assert_eq!(amd_1g.phys_1g(), 0x0000_0002_0000_0000);

    // 1 GiB = 2^30 bytes -> Table 58 sets bits 28:12 = 1 (0x1fff_f000), bit 29 = 0, S=1, PDE=1.
    let inv_1g = AmdCommand::invalidate_pages_sized(11, 0x0000_0001_4000_0000, 1 << 30);
    assert_eq!(inv_1g.opcode(), AmdCommand::OP_INVALIDATE_IOMMU_PAGES);
    assert_eq!(inv_1g.words[1] & 0xffff, 11);
    assert_eq!(inv_1g.words[2], 0x5fff_f003);
    assert_eq!(inv_1g.words[3], 1);
}

#[test]
fn msix_capability_parse_and_control() {
    use core::cell::RefCell;

    struct FakeConfig(RefCell<[u8; 256]>);
    impl ConfigSpace for FakeConfig {
        fn read32(&self, _addr: Address, offset: u8) -> u32 {
            let idx = (offset & !3) as usize;
            let bytes = self.0.borrow();
            u32::from_le_bytes(bytes[idx..idx + 4].try_into().unwrap())
        }
        fn write32(&self, _addr: Address, offset: u8, value: u32) {
            let idx = (offset & !3) as usize;
            self.0.borrow_mut()[idx..idx + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    let mut raw = [0u8; 256];
    let cap_off = 0xa0usize;
    raw[cap_off] = CAPABILITY_MSIX;
    raw[cap_off + 1] = 0; // next = 0
    // Message Control: table size = 4 (5 entries -> encoded N-1 = 4), enable=0, mask=0.
    raw[cap_off + 2..cap_off + 4].copy_from_slice(&4u16.to_le_bytes());
    // Table Offset/BIR: BAR 3, offset 0x0000.
    raw[cap_off + 4..cap_off + 8].copy_from_slice(&3u32.to_le_bytes());
    // PBA Offset/BIR: BAR 3, offset 0x2000.
    raw[cap_off + 8..cap_off + 12].copy_from_slice(&(0x2000u32 | 3).to_le_bytes());

    let cfg = FakeConfig(RefCell::new(raw));
    let addr = Address::new(0, 2, 0);
    let cap = MsixCapability::read(&cfg, addr, cap_off as u8);
    assert_eq!(cap.table_size, 5);
    assert_eq!(cap.table_bar, 3);
    assert_eq!(cap.table_offset, 0);
    assert_eq!(cap.pba_bar, 3);
    assert_eq!(cap.pba_offset, 0x2000);
    assert!(!cap.is_enabled(&cfg, addr));
    assert_eq!(cap.table_bytes(), 5 * 16);

    crate::pci::msix::set_control(&cfg, addr, &cap, true, false);
    assert!(cap.is_enabled(&cfg, addr));
    crate::pci::msix::set_control(&cfg, addr, &cap, false, false);
    assert!(!cap.is_enabled(&cfg, addr));
}

#[test]
fn mcfg_parse_and_ecam_address_math() {
    let mut raw = vec![0u8; 44 + 32];
    raw[0..4].copy_from_slice(b"MCFG");
    // Entry 0: base 0xb000_0000, seg 0, buses 0..=255
    raw[44..52].copy_from_slice(&0xb000_0000u64.to_le_bytes());
    raw[52..54].copy_from_slice(&0u16.to_le_bytes());
    raw[54] = 0;
    raw[55] = 255;
    // Entry 1: base 0xc000_0000, seg 1, buses 0..=15
    raw[60..68].copy_from_slice(&0xc000_0000u64.to_le_bytes());
    raw[68..70].copy_from_slice(&1u16.to_le_bytes());
    raw[70] = 0;
    raw[71] = 15;
    finalize_acpi_checksum(&mut raw);

    let segs = mcfg::parse(&raw).unwrap();
    assert_eq!(segs.len(), 2);
    assert!(segs[0].covers(0, 0x20));
    assert!(!segs[0].covers(1, 0));
    assert_eq!(
        segs[0].bus_phys_base(0x20),
        Some(0xb000_0000 + 0x20 * ECAM_BUS_BYTES)
    );
    assert!(segs[1].covers(1, 15));
    assert!(!segs[1].covers(1, 16));
    assert_eq!(segs[1].bus_phys_base(16), None);
    assert_eq!(
        mcfg::McfgSegment::in_bus_offset(0x1f, 7, 0x3c),
        (0x1f << 15) | (7 << 12) | 0x3c
    );

    // Address display: segment 0 omits prefix, non-zero segment includes 4-hex prefix.
    assert_eq!(format!("{}", Address::new(0, 2, 0)), "00:02.0");
    assert_eq!(
        format!("{}", Address::new_in_segment(1, 0, 2, 0)),
        "0001:00:02.0"
    );

    // Bad checksum & bad signature rejected.
    let mut bad_ck = raw.clone();
    bad_ck[50] ^= 1;
    assert_eq!(mcfg::parse(&bad_ck), Err(McfgError::BadChecksum));
    let mut bad_sig = raw;
    bad_sig[0] = b'X';
    finalize_acpi_checksum(&mut bad_sig);
    assert_eq!(mcfg::parse(&bad_sig), Err(McfgError::BadSignature));
}

#[test]
fn multi_segment_iommu_groups_and_hpet_scope() {
    let seg0_dev = make_pci_device(Address::new_in_segment(0, 0, 4, 0), None, true);
    let seg1_dev = make_pci_device(Address::new_in_segment(1, 0, 4, 0), None, true);
    let groups = build_groups(&[seg0_dev, seg1_dev], &[]);
    assert_eq!(groups.len(), 2);
    assert_ne!(groups[0].id, groups[1].id);
    assert_eq!(groups[0].segment, 0);
    assert_eq!(groups[1].segment, 1);
    assert!(groups[0].contains_device(Address::new_in_segment(0, 0, 4, 0)));
    assert!(!groups[0].contains_device(Address::new_in_segment(1, 0, 4, 0)));
    assert!(groups[1].contains_device(Address::new_in_segment(1, 0, 4, 0)));

    // DMAR MSI-capable HPET scope resolves to its requester ID.
    let hpet_scope = DeviceScope {
        scope_type: SCOPE_MSI_CAPABLE_HPET,
        enumeration_id: 0,
        start_bus: 0,
        path: vec![(0x1f, 0)],
    };
    let hpet_sid = resolve_scope_sid(&hpet_scope, |_, _, _| None);
    assert_eq!(hpet_sid, Some(0x00f8));
}

#[test]
fn pcie_ats_extended_capability_and_dev_tlb_descriptors() {
    use crate::pci::ats::{
        ATS_CAP_PAGE_ALIGNED, ATS_CTRL_ENABLE, AtsCapability, EXT_CAP_ID_ATS,
        find_extended_capability, set_enabled,
    };
    use core::cell::RefCell;

    struct FakeEcam(RefCell<[u8; 4096]>);
    impl ConfigSpace for FakeEcam {
        fn read32(&self, _addr: Address, offset: u8) -> u32 {
            self.read32_ext(_addr, u16::from(offset)).unwrap()
        }
        fn write32(&self, _addr: Address, offset: u8, value: u32) {
            self.write32_ext(_addr, u16::from(offset), value);
        }
        fn read32_ext(&self, _addr: Address, offset: u16) -> Option<u32> {
            let idx = (offset & !3) as usize;
            let bytes = self.0.borrow();
            Some(u32::from_le_bytes(bytes[idx..idx + 4].try_into().ok()?))
        }
        fn write32_ext(&self, _addr: Address, offset: u16, value: u32) -> bool {
            let idx = (offset & !3) as usize;
            self.0.borrow_mut()[idx..idx + 4].copy_from_slice(&value.to_le_bytes());
            true
        }
    }

    let mut raw = [0u8; 4096];
    // Cap 0 at 0x100: dummy AER (0x0001), version 1, next = 0x140.
    let aer_hdr: u32 = 0x0001 | (1 << 16) | (0x140 << 20);
    raw[0x100..0x104].copy_from_slice(&aer_hdr.to_le_bytes());
    // Cap 1 at 0x140: ATS (0x000F), version 1, next = 0.
    let ats_hdr: u32 = u32::from(EXT_CAP_ID_ATS) | (1 << 16);
    raw[0x140..0x144].copy_from_slice(&ats_hdr.to_le_bytes());
    // ATS Cap (+4): raw queue depth = 0 (encodes 32), Page-Aligned Request = 1.
    raw[0x144..0x146].copy_from_slice(&ATS_CAP_PAGE_ALIGNED.to_le_bytes());
    // ATS Ctrl (+6): initially 0 (disabled).
    raw[0x146..0x148].copy_from_slice(&0u16.to_le_bytes());

    let cfg = FakeEcam(RefCell::new(raw));
    let addr = Address::new(0, 5, 0);
    assert_eq!(
        find_extended_capability(&cfg, addr, EXT_CAP_ID_ATS),
        Some(0x140)
    );
    let cap = AtsCapability::find(&cfg, addr).unwrap();
    assert_eq!(cap.offset, 0x140);
    assert_eq!(cap.raw_queue_depth, 0);
    assert_eq!(cap.invalidate_queue_depth, 32);
    assert_eq!(cap.max_invs_pend(), 0);
    assert!(cap.page_aligned_request);
    assert!(!cap.is_enabled(&cfg, addr));

    assert!(set_enabled(&cfg, addr, &cap, true, 0));
    assert!(cap.is_enabled(&cfg, addr));
    assert_eq!(cfg.read16_ext(addr, 0x146), Some(ATS_CTRL_ENABLE));
    assert!(set_enabled(&cfg, addr, &cap, false, 0));
    assert!(!cap.is_enabled(&cfg, addr));

    // VT-d ECAP.DI (bit 2), ContextEntry::translated_ats (`T = 0b01`), and QI Dev-TLB (type 0x03).
    let caps = VtdCaps::new(0, 1 << 2);
    assert!(caps.device_iotlb());
    let ctx_ats = ContextEntry::translated_ats(0x2000_0000, 7, AddressWidth::Bits48);
    assert!(ctx_ats.is_present());
    assert_eq!(ctx_ats.translation_type(), 0b01);
    assert_eq!(ctx_ats.slpt_phys(), 0x2000_0000);
    assert_eq!(ctx_ats.domain_id(), 7);

    let dtlb_4k = QiDescriptor::dev_tlb_page(0x0028, 0, 0x1234_5000);
    assert_eq!(
        u64::from(dtlb_4k.descriptor_type()),
        QiDescriptor::TYPE_DEV_TLB
    );
    assert_eq!((dtlb_4k.low >> 32) & 0xffff, 0x0028);
    assert_eq!(dtlb_4k.high, 0x1234_5000);

    let dtlb_2m = QiDescriptor::dev_tlb_sized(0x0028, 16, 0x0040_0000, 2 * 1024 * 1024);
    assert_eq!(
        u64::from(dtlb_2m.descriptor_type()),
        QiDescriptor::TYPE_DEV_TLB
    );
    assert_eq!((dtlb_2m.low >> 16) & 0x1f, 16);
    assert_eq!(dtlb_2m.high, 0x004f_f000 | (1 << 11));

    let dtlb_all = QiDescriptor::dev_tlb_all(0x0028, 0);
    assert_eq!(dtlb_all.high, 0x7fff_ffff_ffff_f000 | (1 << 11));

    // AMD-Vi DTE.I (bit 96) & INVALIDATE_IOTLB_PAGES (opcode 0x04).
    let dte_ats = DeviceTableEntry::translated(0x3000_0000, 5, 4).with_iotlb();
    assert!(dte_ats.iotlb_enabled());
    assert_eq!(dte_ats.words[1] & (1 << 32), 1 << 32);

    let amd_4k = AmdCommand::invalidate_iotlb_page(0x0028, 0, 0x1234_5000);
    assert_eq!(amd_4k.opcode(), AmdCommand::OP_INVALIDATE_IOTLB_PAGES);
    assert_eq!(amd_4k.words[0], 0x0028);
    assert_eq!(amd_4k.words[2], 0x1234_5000);
    assert_eq!(amd_4k.words[3], 0);

    let amd_2m = AmdCommand::invalidate_iotlb_sized(0x0028, 8, 0x0040_0000, 2 * 1024 * 1024);
    assert_eq!(amd_2m.opcode(), AmdCommand::OP_INVALIDATE_IOTLB_PAGES);
    assert_eq!(amd_2m.words[0], 0x0028 | (8 << 24));
    assert_eq!(amd_2m.words[2], 0x004f_f001);

    let amd_all = AmdCommand::invalidate_iotlb_all(0x0028, 0);
    assert_eq!(amd_all.words[2], 0xffff_f001);
    assert_eq!(amd_all.words[3], 0x7fff_ffff);
}

#[test]
fn iommu_groups_union_find_merges_bridges_and_aliases_in_any_scan_order() {
    let mk_dev = |bus: u8, dev: u8, func: u8, bridge: Option<(u8, u8)>| PciDevice {
        address: Address::new(bus, dev, func),
        vendor: 0x1234,
        device_id: 0x5678,
        class: if bridge.is_some() { 0x06 } else { 0x00 },
        subclass: if bridge.is_some() { 0x04 } else { 0xff },
        prog_if: 0,
        revision: 0,
        header_type: u8::from(bridge.is_some()),
        multifunction: false,
        bridge_buses: bridge,
        bars: [None; 6],
        interrupt_line: 0,
        interrupt_pin: 1,
        capabilities: vec![],
    };

    // Conventional bridge B1 (00:03.0 -> bus 1..2) + nested conventional bridge
    // B2 (01:00.0 -> bus 2..2) + endpoint E (02:00.0) + standalone alias pair D1->D2.
    let b1 = mk_dev(0, 3, 0, Some((1, 2)));
    let b2 = mk_dev(1, 0, 0, Some((2, 2)));
    let ep = mk_dev(2, 0, 0, None);
    let d1 = mk_dev(0, 8, 0, None);
    let d2 = mk_dev(0, 9, 0, None);
    let hints = vec![AliasHint {
        segment: 0,
        dev_id: d1.address.requester_id(),
        alias_id: d2.address.requester_id(),
    }];

    // Test both scan orders (D1 before D2, and D2 before D1) and assert groups
    // have pairwise-disjoint requester_ids and merge B1/B2/E and D1/D2 cleanly.
    for devices in [
        vec![b1.clone(), b2.clone(), ep.clone(), d1.clone(), d2.clone()],
        vec![d2.clone(), ep.clone(), d1.clone(), b2.clone(), b1.clone()],
    ] {
        let groups = build_groups(&devices, &hints);
        assert_eq!(groups.len(), 2);
        // Pairwise-disjoint requester_ids invariant!
        for i in 0..groups.len() {
            for j in (i + 1)..groups.len() {
                assert!(
                    !groups[i]
                        .requester_ids
                        .iter()
                        .any(|rid| groups[j].requester_ids.contains(rid)),
                    "overlapping requester_ids across groups {:?} and {:?}",
                    groups[i],
                    groups[j]
                );
            }
        }
        let bridge_group = groups
            .iter()
            .find(|g| g.contains_device(ep.address))
            .unwrap();
        assert!(bridge_group.contains_device(b1.address));
        assert!(bridge_group.contains_device(b2.address));
        let alias_group = groups
            .iter()
            .find(|g| g.contains_device(d1.address))
            .unwrap();
        assert!(alias_group.contains_device(d2.address));
    }
}

#[test]
fn amdvi_non_device_scoped_command_errors_are_flagged() {
    assert!(AmdEvent::is_device_scoped(AmdEvent::CODE_IO_PAGE_FAULT));
    assert!(AmdEvent::is_device_scoped(
        AmdEvent::CODE_ILLEGAL_DEV_TAB_ENTRY
    ));
    assert!(AmdEvent::is_device_scoped(AmdEvent::CODE_DEV_TAB_HW_ERROR));
    assert!(AmdEvent::is_device_scoped(AmdEvent::CODE_PAGE_TAB_HW_ERROR));
    assert!(!AmdEvent::is_device_scoped(
        AmdEvent::CODE_ILLEGAL_COMMAND_ERROR
    ));
    assert!(!AmdEvent::is_device_scoped(AmdEvent::CODE_COMMAND_HW_ERROR));
}
