//! PCI quirks to apply after the controller starts and before ports are scanned.

use crate::drivers::pci::{self, config::ConfigSpace, device::PciDevice};

pub(super) fn apply_pci_quirks(device: &PciDevice) {
    if (device.vendor, device.device_id) == (0x8086, 0x8c31) {
        route_lynx_point_ports(device);
    }
}

fn route_lynx_point_ports(device: &PciDevice) {
    // Intel 8 Series/C220 Series Chipset Family PCH datasheet, §§ 16.1.36–16.1.39.
    const USB3_ENABLE: u8 = 0xd8;
    const USB3_MASK: u8 = 0xdc;
    const USB2_ROUTE: u8 = 0xd0;
    const USB2_MASK: u8 = 0xd4;

    // Enable SuperSpeed terminations before taking over the USB 2.0 wires.
    // The firmware's masks identify which ports the OS may change.
    let config = pci::config_space();
    let address = device.address;
    for (kind, mask, control, valid_bits) in [
        ("USB3", USB3_MASK, USB3_ENABLE, 0x3f),
        ("USB2", USB2_MASK, USB2_ROUTE, 0x7fff),
    ] {
        let switchable = config.read32(address, mask) & valid_bits;
        let current = config.read32(address, control);
        if current & switchable != switchable {
            config.write32(address, control, current | switchable);
        }
        crate::kdebug!(
            "xhci: {} {} routing mask={:#x}, active={:#x}",
            address,
            kind,
            switchable,
            config.read32(address, control) & valid_bits
        );
    }
}
