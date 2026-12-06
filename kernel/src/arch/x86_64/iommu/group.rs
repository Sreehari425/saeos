//! PCI IOMMU group & requester-ID alias resolution.
//!
//! Native PCIe endpoints are isolated in singleton groups (one domain per
//! function). Devices behind a conventional PCI-to-PCI bridge (lacking PCIe
//! capability `0x10`) can present the bridge's requester ID or `(secondary, 0, 0)`
//! to the IOMMU, so all functions behind such a bridge share a single IOMMU
//! group whose alias list covers both the endpoint BDFs and the bridge alias BDFs.

use alloc::vec::Vec;

#[cfg(not(host_model))]
use crate::drivers::pci::{
    config::{Address, CAPABILITY_PCIE},
    device::PciDevice,
};
#[cfg(host_model)]
use crate::pci::{
    config::{Address, CAPABILITY_PCIE},
    device::PciDevice,
};

/// One IOMMU isolation group: all `members` and `aliases` share a single domain
/// within PCI segment `segment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IommuGroup {
    pub id: u16,
    pub segment: u16,
    /// PCI devices belonging to this group.
    pub members: Vec<Address>,
    /// All 16-bit Requester IDs (member BDFs + bridge/firmware aliases) that
    /// must point to this group's translation tables.
    pub requester_ids: Vec<u16>,
}

impl IommuGroup {
    pub fn contains_device(&self, address: Address) -> bool {
        self.members.contains(&address)
    }
}

/// Firmware-provided requester-ID alias (`dev_id` presents as `alias_id`)
/// within PCI `segment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AliasHint {
    pub segment: u16,
    pub dev_id: u16,
    pub alias_id: u16,
}

fn push_unique<T: PartialEq>(vec: &mut Vec<T>, value: T) {
    if !vec.contains(&value) {
        vec.push(value);
    }
}

/// Find the outermost conventional (non-PCIe) bridge above `(segment, bus)`, if any.
/// Returns `(bridge_address, secondary_bus)`.
fn conventional_ancestor(devices: &[PciDevice], segment: u16, bus: u8) -> Option<(Address, u8)> {
    let mut current_bus = bus;
    let mut outermost = None;
    // Guard against cyclic firmware bridge numbering.
    for _ in 0..32 {
        let parent = devices.iter().find(|dev| {
            dev.address.segment == segment
                && dev.is_bridge()
                && dev.bridge_buses.is_some_and(|(sec, sub)| {
                    sec != 0 && sub >= sec && (sec..=sub).contains(&current_bus)
                })
        });
        let Some(bridge) = parent else {
            break;
        };
        let (secondary, _) = bridge.bridge_buses?;
        if bridge.has_capability(CAPABILITY_PCIE).is_none() {
            outermost = Some((bridge.address, secondary));
        }
        if bridge.address.bus == current_bus {
            break;
        }
        current_bus = bridge.address.bus;
    }
    outermost
}

/// Partition discovered PCI devices into per-segment IOMMU isolation groups.
///
/// Group IDs start at 1 (0 is reserved as invalid/unassigned).
pub fn build_groups(devices: &[PciDevice], alias_hints: &[AliasHint]) -> Vec<IommuGroup> {
    let mut groups: Vec<IommuGroup> = Vec::new();
    // Track conventional bridge groups by `(segment, outermost bridge RID)`.
    let mut bridge_group_map: Vec<(u16, u16, usize)> = Vec::new();

    for device in devices {
        let segment = device.address.segment;
        let req_id = device.address.requester_id();
        // Check firmware alias hints first (e.g. AMD-Vi IVHD Alias Select/Range).
        let firmware_alias = alias_hints
            .iter()
            .find(|hint| hint.segment == segment && hint.dev_id == req_id)
            .map(|hint| hint.alias_id);

        if let Some((bridge_addr, secondary_bus)) =
            conventional_ancestor(devices, segment, device.address.bus)
        {
            let bridge_rid = bridge_addr.requester_id();
            let secondary_rid =
                Address::new_in_segment(segment, secondary_bus, 0, 0).requester_id();
            let group_index = if let Some(&(_, _, idx)) = bridge_group_map
                .iter()
                .find(|&&(seg, rid, _)| seg == segment && rid == bridge_rid)
            {
                idx
            } else {
                let idx = groups.len();
                let id = (idx + 1) as u16;
                groups.push(IommuGroup {
                    id,
                    segment,
                    members: Vec::new(),
                    requester_ids: Vec::new(),
                });
                bridge_group_map.push((segment, bridge_rid, idx));
                idx
            };
            let group = &mut groups[group_index];
            push_unique(&mut group.members, device.address);
            push_unique(&mut group.requester_ids, req_id);
            push_unique(&mut group.requester_ids, bridge_rid);
            push_unique(&mut group.requester_ids, secondary_rid);
            if let Some(alias) = firmware_alias {
                push_unique(&mut group.requester_ids, alias);
            }
        } else if let Some(alias) = firmware_alias {
            // Merge devices sharing the same firmware alias requester ID in the same segment.
            if let Some(group) = groups
                .iter_mut()
                .find(|group| group.segment == segment && group.requester_ids.contains(&alias))
            {
                push_unique(&mut group.members, device.address);
                push_unique(&mut group.requester_ids, req_id);
            } else {
                let id = (groups.len() + 1) as u16;
                let mut rids = alloc::vec![req_id];
                push_unique(&mut rids, alias);
                groups.push(IommuGroup {
                    id,
                    segment,
                    members: alloc::vec![device.address],
                    requester_ids: rids,
                });
            }
        } else {
            let id = (groups.len() + 1) as u16;
            groups.push(IommuGroup {
                id,
                segment,
                members: alloc::vec![device.address],
                requester_ids: alloc::vec![req_id],
            });
        }
    }

    groups
}
