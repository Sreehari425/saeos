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
/// Any two devices in the same PCI segment that share at least one Requester ID
/// (direct BDF, conventional bridge alias, or firmware `AliasHint`) are merged
/// transitively via union-find so every returned group's `requester_ids` set is
/// pairwise disjoint regardless of PCI scan order or bridge nesting depth.
///
/// Group IDs start at 1 (0 is reserved as invalid/unassigned).
pub fn build_groups(devices: &[PciDevice], alias_hints: &[AliasHint]) -> Vec<IommuGroup> {
    if devices.is_empty() {
        return Vec::new();
    }

    // 1. Compute each device's initial requester-ID set (its own BDF + any
    //    outermost conventional bridge alias + any firmware alias hints).
    let mut per_dev_rids: Vec<Vec<u16>> = Vec::with_capacity(devices.len());
    for device in devices {
        let segment = device.address.segment;
        let req_id = device.address.requester_id();
        let mut rids = alloc::vec![req_id];
        if let Some((bridge_addr, secondary_bus)) =
            conventional_ancestor(devices, segment, device.address.bus)
        {
            push_unique(&mut rids, bridge_addr.requester_id());
            let secondary_rid =
                Address::new_in_segment(segment, secondary_bus, 0, 0).requester_id();
            push_unique(&mut rids, secondary_rid);
        }
        for hint in alias_hints {
            if hint.segment == segment && hint.dev_id == req_id {
                push_unique(&mut rids, hint.alias_id);
            }
        }
        per_dev_rids.push(rids);
    }

    // 2. Union-find across devices in the same segment sharing any requester ID.
    let mut parent: Vec<usize> = (0..devices.len()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            // Keep the smaller index as root for deterministic group ordering.
            if ra < rb {
                parent[rb] = ra;
            } else {
                parent[ra] = rb;
            }
        }
    }

    for i in 0..devices.len() {
        let seg_i = devices[i].address.segment;
        for j in (i + 1)..devices.len() {
            if devices[j].address.segment != seg_i {
                continue;
            }
            if per_dev_rids[i]
                .iter()
                .any(|rid| per_dev_rids[j].contains(rid))
            {
                union(&mut parent, i, j);
            }
        }
    }

    // 3. Assemble groups in deterministic first-seen root order.
    let mut groups: Vec<IommuGroup> = Vec::new();
    let mut root_to_group: Vec<(usize, usize)> = Vec::new();
    for (idx, device) in devices.iter().enumerate() {
        let root = find(&mut parent, idx);
        let group_idx = if let Some(&(_, g)) = root_to_group.iter().find(|&&(r, _)| r == root) {
            g
        } else {
            let g = groups.len();
            groups.push(IommuGroup {
                id: (g + 1) as u16,
                segment: device.address.segment,
                members: Vec::new(),
                requester_ids: Vec::new(),
            });
            root_to_group.push((root, g));
            g
        };
        let group = &mut groups[group_idx];
        push_unique(&mut group.members, device.address);
        for &rid in &per_dev_rids[idx] {
            push_unique(&mut group.requester_ids, rid);
        }
    }

    groups
}
