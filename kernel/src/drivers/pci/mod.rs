//! PCI: finding devices, so drivers can claim them.
//!
//! ```text
//! pci::init()  scan (config.rs over port I/O, scan.rs, device.rs)
//!   -> DEVICES: every function, its class, BARs, interrupt, capabilities
//!   -> DRIVERS: each driver's `matches` / `probe` (AC'97, HD Audio, Bochs VBE)
//!   -> boot log, /proc/pci, lspci
//! drivers:     pci::find(...), pci::enable(...), pci::map_bar(...),
//!              pci::enable_msi(...) for interrupts
//! ```
//!
//! `config`, `device`, `scan` and `msi` are pure and tested in the host
//! model against a fake configuration space. Interrupts are MSI only:
//! legacy INTx would need ACPI `_PRT` routing. MSI-X and PCIe extended
//! configuration space (ECAM) come later.

pub mod ats;
pub mod config;
pub mod device;
pub mod mcfg;
pub mod msi;
pub mod msix;
pub mod scan;

/// True if `device` is a regular PCI endpoint assignable to `/dev/vfio`.
/// Rejects bridges (header type 1 / class `0x06`: host, ISA, PCI-to-PCI) and
/// IOMMU system peripherals (`class 0x08, subclass 0x06`).
pub fn is_vfio_assignable(device: &device::PciDevice) -> bool {
    if device.is_bridge() {
        return false;
    }
    if device.class == 0x06 {
        return false;
    }
    if device.class == 0x08 && device.subclass == 0x06 {
        return false;
    }
    true
}

/// Clear Bus Master, Memory, and I/O decoding, mask legacy `INTx#`, and disable
/// MSI / MSI-X enable bits on `device` through `config`.
pub fn disable_device_on(config: &dyn config::ConfigSpace, device: &device::PciDevice) {
    let address = device.address;
    if let Some(msi_off) = device.has_capability(config::CAPABILITY_MSI) {
        let cap = msi::MsiCapability::read(config, address, msi_off);
        msi::disable(config, address, &cap);
    }
    if let Some(msix_off) = device.has_capability(config::CAPABILITY_MSIX) {
        let cap = msix::MsixCapability::read(config, address, msix_off);
        msix::set_control(config, address, &cap, false, true);
    }
    let mut cmd = config.read16(address, config::COMMAND);
    cmd &= !(config::COMMAND_BUS_MASTER | config::COMMAND_MEMORY | config::COMMAND_IO);
    cmd |= config::COMMAND_INTX_DISABLE;
    config.write16(address, config::COMMAND, cmd);
    let _ = config.read16(address, config::COMMAND);
}

/// Quiesce `device` and run PCIe Function Level Reset (FLR) per PCIe Base Spec
/// §6.6.2 through `config`, returning `true` if hardware FLR ran.
///
/// - Never disables or clobbers PCI-to-PCI bridges (`device.is_bridge()`).
/// - Guards `pcie_cap` offset against `u8` overflow (`pcie_cap <= 0xf4`).
/// - Saves/restores Type-0 BARs (`BAR0..BAR5`), `PCIE_DEV_CTL`, and PCIe ATS
///   Control Enable so IOMMU `ats_rids` stay synchronized with hardware.
pub fn reset_device_flr_on(
    config: &dyn config::ConfigSpace,
    device: &device::PciDevice,
    mut sleep_ms: impl FnMut(u64),
) -> bool {
    if device.is_bridge() {
        return false;
    }
    disable_device_on(config, device);
    let address = device.address;
    let Some(pcie_cap) = device.has_capability(config::CAPABILITY_PCIE) else {
        return false;
    };
    let Some(dev_cap_off) = pcie_cap.checked_add(config::PCIE_DEV_CAP) else {
        return false;
    };
    let Some(dev_ctl_off) = pcie_cap.checked_add(config::PCIE_DEV_CTL) else {
        return false;
    };
    let Some(dev_sts_off) = pcie_cap.checked_add(config::PCIE_DEV_STS) else {
        return false;
    };
    if pcie_cap > 0xf4 {
        return false;
    }

    let dev_cap = config.read32(address, dev_cap_off);
    if (dev_cap & config::PCIE_DEV_CAP_FLR) == 0 {
        return false;
    }

    // Wait up to 100 ms for in-flight PCIe transactions to drain prior to FLR.
    for _ in 0..100 {
        if config.read16(address, dev_sts_off) & config::PCIE_DEV_STS_TRANS_PENDING == 0 {
            break;
        }
        sleep_ms(1);
    }

    // Save Type-0 BARs, PCIe Device Control, and ATS Control Enable across FLR.
    let mut saved_bars = [0u32; 6];
    for (i, slot) in saved_bars.iter_mut().enumerate() {
        *slot = config.read32(address, config::BAR0 + (i as u8) * 4);
    }
    let saved_dev_ctl = config.read16(address, dev_ctl_off) & !config::PCIE_DEV_CTL_INITIATE_FLR;
    let saved_ats =
        ats::AtsCapability::find(config, address).filter(|cap| cap.is_enabled(config, address));

    config.write16(
        address,
        dev_ctl_off,
        saved_dev_ctl | config::PCIE_DEV_CTL_INITIATE_FLR,
    );

    // PCIe Base Spec §6.6.2 requires at least 100 ms before touching config space.
    sleep_ms(100);
    for _ in 0..100 {
        let vendor = config.read16(address, config::VENDOR_ID);
        let pending = config.read16(address, dev_sts_off) & config::PCIE_DEV_STS_TRANS_PENDING;
        if vendor != config::NO_DEVICE && pending == 0 {
            break;
        }
        sleep_ms(1);
    }

    for (i, &val) in saved_bars.iter().enumerate() {
        config.write32(address, config::BAR0 + (i as u8) * 4, val);
    }
    config.write16(address, dev_ctl_off, saved_dev_ctl);
    if let Some(ats_cap) = saved_ats {
        let _ = ats::set_enabled(config, address, &ats_cap, true, 0);
    }
    disable_device_on(config, device);
    true
}

#[cfg(not(host_model))]
mod kernel {
    use super::ats::{self, AtsCapability};
    use super::config::{
        Address, CAPABILITY_MSI, CAPABILITY_MSIX, COMMAND, COMMAND_BUS_MASTER,
        COMMAND_INTX_DISABLE, COMMAND_IO, COMMAND_MEMORY, ConfigSpace, EcamConfig,
    };
    use super::device::{Bar, PciDevice};
    use super::mcfg;
    use super::msi::{self, MsiCapability};
    use super::msix::{self, MsixCapability};
    use crate::arch::x86_64::{acpi, interrupt_controller, vectors};
    use crate::sync::SpinMutex;
    use alloc::vec::Vec;
    use core::fmt::Write;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PciOwner {
        Kernel(&'static str),
        Vfio(u64),
    }

    static CONFIG: EcamConfig = EcamConfig::new();
    static DEVICES: SpinMutex<Vec<PciDevice>> = SpinMutex::new(Vec::new());
    static CLAIMED: SpinMutex<Vec<(Address, PciOwner)>> = SpinMutex::new(Vec::new());

    /// Parse ACPI `MCFG` (if present) so PCI configuration space uses
    /// multi-segment ECAM MMIO with automatic port `0xCF8`/`0xCFC` fallback.
    pub fn init_ecam(rsdp_addr: Option<u64>) {
        let Some(rsdp) = rsdp_addr else {
            return;
        };
        if let Some(mcfg_bytes) = unsafe { acpi::find_table(rsdp, b"MCFG") } {
            match mcfg::parse(&mcfg_bytes) {
                Ok(segments) if !segments.is_empty() => {
                    crate::kinfo!("pci: MCFG ECAM active ({} segment(s))", segments.len());
                    CONFIG.set_segments(segments);
                }
                Ok(_) => {}
                Err(error) => {
                    crate::kwarn!("pci: MCFG parse failed: {:?}", error);
                }
            }
        }
    }

    pub fn ecam_segment_count() -> usize {
        CONFIG.segments().len()
    }

    #[cfg(any(
        feature = "usb-keyboard",
        feature = "usb-mouse",
        feature = "virtio-gpu",
        feature = "virtio-rng"
    ))]
    pub fn config_space() -> &'static impl ConfigSpace {
        &CONFIG
    }

    /// A driver for some PCI devices.
    pub struct PciDriver {
        pub name: &'static str,
        pub matches: fn(&PciDevice) -> bool,
        pub probe: fn(&PciDevice) -> Result<(), &'static str>,
    }

    /// Drivers, tried in order; the first that matches claims a device.
    static DRIVERS: &[PciDriver] = &[
        #[cfg(any(feature = "usb-keyboard", feature = "usb-mouse"))]
        PciDriver {
            name: "xhci",
            matches: crate::drivers::xhci::matches,
            probe: crate::drivers::xhci::probe,
        },
        #[cfg(feature = "virtio-blk")]
        PciDriver {
            name: "virtio-blk",
            matches: crate::drivers::virtio_blk::matches,
            probe: crate::drivers::virtio_blk::probe,
        },
        #[cfg(feature = "virtio-gpu")]
        PciDriver {
            name: "virtio-gpu",
            matches: crate::drivers::virtio_gpu::matches,
            probe: crate::drivers::virtio_gpu::probe,
        },
        #[cfg(feature = "virtio-rng")]
        PciDriver {
            name: "virtio-rng",
            matches: crate::drivers::virtio_rng::matches,
            probe: crate::drivers::virtio_rng::probe,
        },
        #[cfg(feature = "e1000")]
        PciDriver {
            name: "e1000",
            matches: crate::drivers::e1000::matches,
            probe: crate::drivers::e1000::probe,
        },
        #[cfg(feature = "ac97")]
        PciDriver {
            name: "ac97",
            matches: crate::drivers::ac97::matches,
            probe: crate::drivers::ac97::probe,
        },
        #[cfg(feature = "hda")]
        PciDriver {
            name: "hda",
            matches: crate::drivers::hda::matches,
            probe: crate::drivers::hda::probe,
        },
        #[cfg(feature = "bochs-vbe")]
        PciDriver {
            name: "bochs-vbe",
            matches: crate::drivers::bochs_vbe::matches,
            probe: crate::drivers::bochs_vbe::probe,
        },
    ];

    /// Scan every PCI segment (from ACPI `MCFG`, or segment 0 fallback) and
    /// record every PCI function without probing drivers yet.
    pub fn scan_bus() {
        let segments = CONFIG.segments();
        let mut devices = if segments.is_empty() {
            super::scan::scan(&CONFIG)
        } else {
            let mut all = Vec::new();
            for entry in segments {
                all.extend(super::scan::scan_segment(
                    &CONFIG,
                    entry.segment,
                    entry.start_bus,
                    entry.end_bus,
                ));
            }
            all.sort_by_key(|device| device.address);
            all.dedup_by_key(|device| device.address);
            all
        };
        if devices.is_empty() {
            devices = super::scan::scan(&CONFIG);
        }
        crate::kinfo!("pci: {} functions", devices.len());
        *DEVICES.lock() = devices;
    }

    /// Log discovered PCI devices and hand each to the first matching driver.
    pub fn probe_drivers() {
        let devices = DEVICES.lock().clone();
        for device in &devices {
            let driver = DRIVERS.iter().find(|driver| (driver.matches)(device));
            let mut line = alloc::format!("pci: {device}");
            for bar in device.bars.iter().flatten() {
                let _ = write!(line, " {bar}");
            }
            match driver {
                Some(driver) => {
                    crate::kinfo!("{} -> {}", line, driver.name);
                    match (driver.probe)(device) {
                        Ok(()) => {
                            CLAIMED
                                .lock()
                                .push((device.address, PciOwner::Kernel(driver.name)));
                        }
                        Err(error) => {
                            crate::kerror!("pci: {} {}: {}", device.address, driver.name, error);
                        }
                    }
                }
                None => crate::kinfo!("{} (no driver)", line),
            }
        }
    }

    /// Scan the buses, log what is there, and hand devices to drivers.
    pub fn init() {
        scan_bus();
        probe_drivers();
    }

    pub fn devices() -> Vec<PciDevice> {
        DEVICES.lock().clone()
    }

    pub fn find(predicate: impl Fn(&PciDevice) -> bool) -> Option<PciDevice> {
        DEVICES
            .lock()
            .iter()
            .find(|device| predicate(device))
            .cloned()
    }

    pub fn by_id(vendor: u16, device_id: u16) -> Option<PciDevice> {
        find(|device| device.vendor == vendor && device.device_id == device_id)
    }

    pub fn by_class(class: u8, subclass: u8) -> Option<PciDevice> {
        find(|device| device.class == class && device.subclass == subclass)
    }

    pub fn by_address(address: Address) -> Option<PciDevice> {
        find(|device| device.address == address)
    }

    /// Record that a built-in kernel subsystem (e.g. `amd-vi`) owns `address`
    /// so `/dev/vfio` refuses to bind or reset it.
    pub fn claim_kernel_device(address: Address, driver: &'static str) {
        let mut claimed = CLAIMED.lock();
        if !claimed.iter().any(|(a, _)| *a == address) {
            claimed.push((address, PciOwner::Kernel(driver)));
        }
    }

    /// Atomically claim every PCI function in `members` for VFIO session
    /// `session_id`, failing with `EBUSY` if any member is already owned by a
    /// kernel driver or another VFIO session.
    pub fn claim_group_for_vfio(
        members: &[Address],
        session_id: u64,
    ) -> Result<(), crate::fs::Errno> {
        let mut claimed = CLAIMED.lock();
        for &addr in members {
            if claimed.iter().any(|(a, _)| *a == addr) {
                return Err(crate::fs::Errno::EBUSY);
            }
        }
        for &addr in members {
            claimed.push((addr, PciOwner::Vfio(session_id)));
        }
        Ok(())
    }

    /// Release all PCI functions previously claimed by VFIO session `session_id`.
    pub fn release_group_from_vfio(members: &[Address], session_id: u64) {
        let mut claimed = CLAIMED.lock();
        claimed.retain(|&(addr, owner)| {
            !(members.contains(&addr) && owner == PciOwner::Vfio(session_id))
        });
    }

    /// Clear Bus Master, Memory, and I/O decoding, mask legacy INTx#, and
    /// disable MSI / MSI-X so a PCI function cannot initiate further DMA or
    /// interrupts.
    pub fn disable_device(address: Address) {
        if let Some(device) = by_address(address) {
            super::disable_device_on(&CONFIG, &device);
        } else {
            let mut cmd = CONFIG.read16(address, COMMAND);
            cmd &= !(COMMAND_BUS_MASTER | COMMAND_MEMORY | COMMAND_IO);
            cmd |= COMMAND_INTX_DISABLE;
            CONFIG.write16(address, COMMAND, cmd);
            let _ = CONFIG.read16(address, COMMAND);
        }
    }

    /// Quiesce a PCI endpoint and execute PCIe Function Level Reset (FLR) if
    /// supported by its PCIe capability. Skips PCI-to-PCI bridges. Returns
    /// `true` if hardware FLR ran.
    pub fn reset_device_flr(address: Address) -> bool {
        let Some(device) = by_address(address) else {
            return false;
        };
        super::reset_device_flr_on(&CONFIG, &device, crate::scheduler::sleep_ms)
    }

    /// Which decoders to turn on.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Enable {
        pub io: bool,
        pub memory: bool,
        /// Let the device do DMA (read and write RAM itself).
        pub bus_master: bool,
    }

    /// Turn on a device's I/O and/or memory decoding and bus mastering.
    /// Returns the command register as read back.
    pub fn enable(device: &PciDevice, enable: Enable) -> u16 {
        let mut command = CONFIG.read16(device.address, COMMAND);
        if enable.io {
            command |= COMMAND_IO;
        }
        if enable.memory {
            command |= COMMAND_MEMORY;
        }
        if enable.bus_master {
            command |= COMMAND_BUS_MASTER;
        }
        CONFIG.write16(device.address, COMMAND, command);
        CONFIG.read16(device.address, COMMAND)
    }

    /// Where a driver reaches a BAR's registers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MappedBar {
        Io {
            port: u16,
            size: u32,
        },
        /// Mapped uncached at `address` (kernel virtual).
        Memory {
            address: u64,
            size: u64,
        },
    }

    pub fn map_bar(device: &PciDevice, index: usize) -> Result<MappedBar, &'static str> {
        match device.bars.get(index).copied().flatten() {
            None => Err("no such BAR"),
            Some(Bar::Io { port, size }) => Ok(MappedBar::Io { port, size }),
            Some(Bar::Memory { address, size, .. }) => {
                let mapped = crate::mm::paging::map_mmio(crate::mm::PhysAddr(address), size)?;
                Ok(MappedBar::Memory {
                    address: mapped.0,
                    size,
                })
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MsiError {
        /// The device has no MSI capability.
        NoCapability,
        /// The legacy PIC is in use: nothing would deliver the message.
        NotApicMode,
        NoFreeVector,
    }

    /// A device's MSI, switched on. Dropping it switches MSI off on the
    /// device, releases any IOMMU Interrupt Remapping entry, then frees the vector.
    pub struct Msi {
        address: Address,
        capability: MsiCapability,
        vector: u8,
        #[cfg(feature = "iommu")]
        ir_handle: Option<crate::arch::x86_64::iommu::IrHandle>,
    }

    impl Msi {
        pub fn vector(&self) -> u8 {
            self.vector
        }

        /// Whether this MSI is routed through an IOMMU Interrupt Remapping entry.
        pub fn is_remapped(&self) -> bool {
            #[cfg(feature = "iommu")]
            {
                self.ir_handle.is_some()
            }
            #[cfg(not(feature = "iommu"))]
            {
                false
            }
        }

        /// Retarget this active MSI to online logical CPU `cpu_index`.
        ///
        /// When routed through an IOMMU IRTE, updates the IRTE and flushes the
        /// interrupt cache in place (supporting 32-bit x2APIC destinations);
        /// otherwise reprograms the device's physical MSI message address.
        pub fn set_affinity(&mut self, cpu_index: usize) -> Result<(), &'static str> {
            let destination = interrupt_controller::msi_destination_for_cpu(cpu_index)
                .ok_or("target CPU not online or not in APIC mode")?;
            #[cfg(feature = "iommu")]
            if let Some(handle) = self.ir_handle {
                crate::arch::x86_64::iommu::set_irte_affinity(handle, destination, self.vector)?;
                vectors::set_target_cpu(self.vector, cpu_index);
                return Ok(());
            }
            if destination > u32::from(u8::MAX) {
                return Err("APIC ID exceeds 8-bit physical MSI destination without IR");
            }
            msi::program(
                &CONFIG,
                self.address,
                &self.capability,
                destination as u8,
                self.vector,
            );
            vectors::set_target_cpu(self.vector, cpu_index);
            Ok(())
        }
    }

    impl Msi {
        /// Disable device MSI and release its IRTE while keeping the IDT vector
        /// reserved until `Drop`. Lets callers disarm per-vector handler slots
        /// before `vectors::free` can recycle the vector to another owner.
        pub fn quiesce(&mut self) {
            msi::disable(&CONFIG, self.address, &self.capability);
            #[cfg(feature = "iommu")]
            if let Some(handle) = self.ir_handle.take() {
                crate::arch::x86_64::iommu::free_irte(handle);
            }
        }
    }

    impl Drop for Msi {
        fn drop(&mut self) {
            // Off first: a vector or IRTE freed while the device can still send
            // it would land on its next owner.
            self.quiesce();
            vectors::free(self.vector);
        }
    }

    /// Give `device` a vector of its own and have it interrupt with MSI;
    /// `handler` runs in interrupt context (no allocation, no blocking:
    /// acknowledge the device and wake a task).
    pub fn enable_msi(
        device: &PciDevice,
        owner: &'static str,
        handler: vectors::Handler,
    ) -> Result<Msi, MsiError> {
        enable_msi_inner(device, owner, handler, 0, true, |_| {})
    }

    /// Like [`enable_msi`], targeting online logical CPU `cpu_index`.
    pub fn enable_msi_on_cpu(
        device: &PciDevice,
        owner: &'static str,
        handler: vectors::Handler,
        cpu_index: usize,
    ) -> Result<Msi, MsiError> {
        enable_msi_inner(device, owner, handler, cpu_index, true, |_| {})
    }

    /// Like [`enable_msi_on_cpu`], invoking `before_program(vector)` after the
    /// IDT vector is allocated and BEFORE MSI is enabled on the PCI device.
    pub fn enable_msi_on_cpu_with_setup(
        device: &PciDevice,
        owner: &'static str,
        handler: vectors::Handler,
        cpu_index: usize,
        before_program: impl FnOnce(u8),
    ) -> Result<Msi, MsiError> {
        enable_msi_inner(device, owner, handler, cpu_index, true, before_program)
    }

    /// Same as [`enable_msi`], but always programs a direct physical-format MSI
    /// bypassing Interrupt Remapping (used by the IOMMU's own event MSI).
    pub fn enable_msi_unremapped(
        device: &PciDevice,
        owner: &'static str,
        handler: vectors::Handler,
    ) -> Result<Msi, MsiError> {
        enable_msi_inner(device, owner, handler, 0, false, |_| {})
    }

    fn enable_msi_inner(
        device: &PciDevice,
        owner: &'static str,
        handler: vectors::Handler,
        cpu_index: usize,
        allow_remap: bool,
        before_program: impl FnOnce(u8),
    ) -> Result<Msi, MsiError> {
        let offset = device
            .has_capability(CAPABILITY_MSI)
            .ok_or(MsiError::NoCapability)?;
        let destination = interrupt_controller::msi_destination_for_cpu(cpu_index)
            .ok_or(MsiError::NotApicMode)?;
        let capability = MsiCapability::read(&CONFIG, device.address, offset);
        let vector = vectors::allocate(owner, handler).ok_or(MsiError::NoFreeVector)?;
        vectors::set_target_cpu(vector, cpu_index);
        before_program(vector);

        #[cfg(feature = "iommu")]
        let ir_handle = if allow_remap {
            if let Some(remapped) =
                crate::arch::x86_64::iommu::alloc_msi_irte(device.address, destination, vector)
            {
                msi::program_raw(
                    &CONFIG,
                    device.address,
                    &capability,
                    remapped.address_low,
                    remapped.address_high,
                    remapped.data,
                );
                Some(remapped.handle)
            } else {
                msi::program(
                    &CONFIG,
                    device.address,
                    &capability,
                    destination as u8,
                    vector,
                );
                None
            }
        } else {
            msi::program(
                &CONFIG,
                device.address,
                &capability,
                destination as u8,
                vector,
            );
            None
        };

        #[cfg(not(feature = "iommu"))]
        {
            let _ = allow_remap;
            msi::program(
                &CONFIG,
                device.address,
                &capability,
                destination as u8,
                vector,
            );
        }

        Ok(Msi {
            address: device.address,
            capability,
            vector,
            #[cfg(feature = "iommu")]
            ir_handle,
        })
    }

    /// Read back the raw `(address_low, data)` programmed in a device's MSI capability.
    pub fn read_msi_message(device: &PciDevice) -> Option<(u32, u16)> {
        let offset = device.has_capability(CAPABILITY_MSI)?;
        let cap = MsiCapability::read(&CONFIG, device.address, offset);
        let addr = CONFIG.read32(device.address, cap.address_low());
        let data = CONFIG.read16(device.address, cap.data());
        Some((addr, data))
    }

    /// Program an explicit raw MSI message `(addr_low, addr_high, data)` directly
    /// onto a device without allocating an IRTE (used by boot tests to verify IR
    /// spoofing and unmapped-handle blocking).
    pub fn reprogram_msi_raw(device: &PciDevice, addr_low: u32, addr_high: u32, data: u16) -> bool {
        let Some(offset) = device.has_capability(CAPABILITY_MSI) else {
            return false;
        };
        let cap = MsiCapability::read(&CONFIG, device.address, offset);
        msi::program_raw(&CONFIG, device.address, &cap, addr_low, addr_high, data);
        true
    }

    /// Active multi-vector MSI-X configuration on a PCI device. Dropping it
    /// masks and disables MSI-X on the device, frees any IOMMU IRTEs, then
    /// frees all allocated CPU vectors.
    pub struct Msix {
        address: Address,
        capability: MsixCapability,
        table_virt: u64,
        vectors: Vec<u8>,
        #[cfg(feature = "iommu")]
        ir_handles: Vec<Option<crate::arch::x86_64::iommu::IrHandle>>,
    }

    impl Msix {
        pub fn vector(&self, index: usize) -> Option<u8> {
            self.vectors.get(index).copied()
        }

        pub fn vector_count(&self) -> usize {
            self.vectors.len()
        }

        pub fn is_remapped(&self, index: usize) -> bool {
            #[cfg(feature = "iommu")]
            {
                self.ir_handles
                    .get(index)
                    .is_some_and(|handle| handle.is_some())
            }
            #[cfg(not(feature = "iommu"))]
            {
                let _ = index;
                false
            }
        }

        pub fn read_entry(&self, index: usize) -> Option<(u32, u32, u32, u32)> {
            if index >= usize::from(self.capability.table_size) {
                return None;
            }
            Some(msix::read_entry(self.table_virt, index as u16))
        }

        /// Retarget MSI-X table entry `index` to online logical CPU `cpu_index`.
        pub fn set_affinity(&mut self, index: usize, cpu_index: usize) -> Result<(), &'static str> {
            let vector = *self.vectors.get(index).ok_or("MSI-X index out of range")?;
            let destination = interrupt_controller::msi_destination_for_cpu(cpu_index)
                .ok_or("target CPU not online or not in APIC mode")?;
            #[cfg(feature = "iommu")]
            if let Some(Some(handle)) = self.ir_handles.get(index).copied() {
                crate::arch::x86_64::iommu::set_irte_affinity(handle, destination, vector)?;
                vectors::set_target_cpu(vector, cpu_index);
                return Ok(());
            }
            if destination > u32::from(u8::MAX) {
                return Err("APIC ID exceeds 8-bit physical MSI-X destination without IR");
            }
            msix::write_entry(
                self.table_virt,
                index as u16,
                msi::message_address(destination as u8),
                0,
                u32::from(vector),
                false,
            );
            vectors::set_target_cpu(vector, cpu_index);
            Ok(())
        }
    }

    impl Drop for Msix {
        fn drop(&mut self) {
            // Mask function & disable MSI-X before freeing IRTEs or vectors.
            msix::set_control(&CONFIG, self.address, &self.capability, false, true);
            for index in 0..self.vectors.len() {
                msix::write_entry(self.table_virt, index as u16, 0, 0, 0, true);
            }
            #[cfg(feature = "iommu")]
            for handle in self.ir_handles.drain(..).flatten() {
                crate::arch::x86_64::iommu::free_irte(handle);
            }
            for vector in self.vectors.drain(..) {
                vectors::free(vector);
            }
        }
    }

    /// Configure multi-vector MSI-X on `device`, programming one table entry
    /// (and IOMMU Interrupt Remapping entry when IR is active) per handler.
    pub fn enable_msix(
        device: &PciDevice,
        handlers: &[(&'static str, vectors::Handler)],
    ) -> Result<Msix, MsiError> {
        let with_cpu: Vec<(&'static str, vectors::Handler, usize)> = handlers
            .iter()
            .map(|&(owner, handler)| (owner, handler, 0usize))
            .collect();
        enable_msix_with_affinity(device, &with_cpu)
    }

    /// Configure multi-vector MSI-X on `device`, routing each `(owner, handler,
    /// cpu_index)` tuple to its requested online logical CPU.
    pub fn enable_msix_with_affinity(
        device: &PciDevice,
        handlers: &[(&'static str, vectors::Handler, usize)],
    ) -> Result<Msix, MsiError> {
        if handlers.is_empty() {
            return Err(MsiError::NoCapability);
        }
        let offset = device
            .has_capability(CAPABILITY_MSIX)
            .ok_or(MsiError::NoCapability)?;
        // Validate every target CPU is online and in APIC mode up front.
        let mut destinations = Vec::with_capacity(handlers.len());
        for &(_, _, cpu_index) in handlers {
            let dest = interrupt_controller::msi_destination_for_cpu(cpu_index)
                .ok_or(MsiError::NotApicMode)?;
            destinations.push(dest);
        }
        let capability = MsixCapability::read(&CONFIG, device.address, offset);
        if handlers.len() > usize::from(capability.table_size) {
            return Err(MsiError::NoFreeVector);
        }

        // Map the MSI-X table region inside its memory BAR.
        let Some(Some(Bar::Memory {
            address: bar_phys,
            size: bar_size,
            ..
        })) = device.bars.get(usize::from(capability.table_bar))
        else {
            return Err(MsiError::NoCapability);
        };
        let table_end = u64::from(capability.table_offset).saturating_add(capability.table_bytes());
        if table_end > *bar_size {
            return Err(MsiError::NoCapability);
        }
        let table_virt = crate::mm::paging::map_mmio(
            crate::mm::PhysAddr(*bar_phys + u64::from(capability.table_offset)),
            capability.table_bytes().max(4096),
        )
        .map_err(|_| MsiError::NoCapability)?
        .0;

        // Disable legacy MSI if present, then switch MSI-X on while masked.
        if let Some(msi_off) = device.has_capability(CAPABILITY_MSI) {
            let msi_cap = MsiCapability::read(&CONFIG, device.address, msi_off);
            msi::disable(&CONFIG, device.address, &msi_cap);
        }
        msix::set_control(&CONFIG, device.address, &capability, true, true);

        // Ensure every entry starts masked.
        for idx in 0..capability.table_size {
            msix::write_entry(table_virt, idx, 0, 0, 0, true);
        }

        let mut allocated_vectors = Vec::with_capacity(handlers.len());
        #[cfg(feature = "iommu")]
        let mut ir_handles = Vec::with_capacity(handlers.len());

        for (index, &(owner, handler, cpu_index)) in handlers.iter().enumerate() {
            let destination = destinations[index];
            let Some(vector) = vectors::allocate(owner, handler) else {
                msix::set_control(&CONFIG, device.address, &capability, false, true);
                #[cfg(feature = "iommu")]
                for handle in ir_handles.into_iter().flatten() {
                    crate::arch::x86_64::iommu::free_irte(handle);
                }
                for vec in allocated_vectors {
                    vectors::free(vec);
                }
                return Err(MsiError::NoFreeVector);
            };
            vectors::set_target_cpu(vector, cpu_index);
            allocated_vectors.push(vector);

            #[cfg(feature = "iommu")]
            if let Some(remapped) =
                crate::arch::x86_64::iommu::alloc_msi_irte(device.address, destination, vector)
            {
                msix::write_entry(
                    table_virt,
                    index as u16,
                    remapped.address_low,
                    remapped.address_high,
                    u32::from(remapped.data),
                    false,
                );
                ir_handles.push(Some(remapped.handle));
            } else {
                msix::write_entry(
                    table_virt,
                    index as u16,
                    msi::message_address(destination as u8),
                    0,
                    u32::from(vector),
                    false,
                );
                ir_handles.push(None);
            }

            #[cfg(not(feature = "iommu"))]
            msix::write_entry(
                table_virt,
                index as u16,
                msi::message_address(destination as u8),
                0,
                u32::from(vector),
                false,
            );
        }

        // Unmask function now that every requested vector entry is programmed.
        msix::set_control(&CONFIG, device.address, &capability, true, false);

        Ok(Msix {
            address: device.address,
            capability,
            table_virt,
            vectors: allocated_vectors,
            #[cfg(feature = "iommu")]
            ir_handles,
        })
    }

    /// Discover the PCIe ATS extended capability (`0x000F`) on `address`, if ECAM
    /// and ATS are present.
    pub fn ats_capability(address: Address) -> Option<AtsCapability> {
        AtsCapability::find(&CONFIG, address)
    }

    /// Enable PCIe ATS (Device-TLB, `STU = 0` = 4 KiB) on `address`.
    pub fn enable_ats(address: Address) -> Option<AtsCapability> {
        let cap = AtsCapability::find(&CONFIG, address)?;
        ats::set_enabled(&CONFIG, address, &cap, true, 0).then_some(cap)
    }

    /// Disable PCIe ATS on `address`.
    pub fn disable_ats(address: Address) -> bool {
        AtsCapability::find(&CONFIG, address)
            .is_some_and(|cap| ats::set_enabled(&CONFIG, address, &cap, false, 0))
    }

    /// Whether PCIe ATS is currently enabled on `address`.
    pub fn ats_enabled(address: Address) -> bool {
        AtsCapability::find(&CONFIG, address).is_some_and(|cap| cap.is_enabled(&CONFIG, address))
    }

    /// Whether MSI-X is enabled on `device`.
    pub fn msix_enabled(device: &PciDevice) -> bool {
        device
            .has_capability(CAPABILITY_MSIX)
            .is_some_and(|offset| {
                MsixCapability::read(&CONFIG, device.address, offset)
                    .is_enabled(&CONFIG, device.address)
            })
    }

    /// Whether MSI is on for `device` (read from the device itself).
    pub fn msi_enabled(device: &PciDevice) -> bool {
        device.has_capability(CAPABILITY_MSI).is_some_and(|offset| {
            MsiCapability::read(&CONFIG, device.address, offset).is_enabled(&CONFIG, device.address)
        })
    }

    /// `/proc/pci`: one line per function, then its BARs indented.
    #[cfg(feature = "procfs")]
    pub fn proc_text() -> Vec<u8> {
        format_proc_text(false)
    }

    /// `/proc/pci-drivers`: PCI inventory with the current driver on each line.
    #[cfg(feature = "procfs")]
    pub fn proc_text_with_drivers() -> Vec<u8> {
        format_proc_text(true)
    }

    #[cfg(feature = "procfs")]
    fn format_proc_text(show_drivers: bool) -> Vec<u8> {
        let claimed = show_drivers.then(|| CLAIMED.lock().clone());
        let mut text = alloc::string::String::new();
        for device in DEVICES.lock().iter() {
            let _ = write!(text, "{device}");
            if device.has_capability(CAPABILITY_MSI).is_some() {
                text.push_str(if msi_enabled(device) {
                    " msi on"
                } else {
                    " msi"
                });
            }
            if device.has_capability(CAPABILITY_MSIX).is_some() {
                text.push_str(if msix_enabled(device) {
                    " msix on"
                } else {
                    " msix"
                });
            }
            if let Some(cap) = ats_capability(device.address) {
                text.push_str(if cap.is_enabled(&CONFIG, device.address) {
                    " ats on"
                } else {
                    " ats"
                });
            }
            if let Some(claimed) = &claimed {
                let owner = claimed
                    .iter()
                    .find(|(address, _)| *address == device.address);
                match owner {
                    Some((_, PciOwner::Kernel(name))) => {
                        let _ = write!(text, " (driver found: {name})");
                    }
                    Some((_, PciOwner::Vfio(_))) => text.push_str(" (driver found: vfio)"),
                    None => text.push_str(" (no driver)"),
                }
            }
            text.push('\n');
            for (index, bar) in device.bars.iter().enumerate() {
                if let Some(bar) = bar {
                    let _ = writeln!(text, "    bar{index} {bar}");
                }
            }
        }
        text.into_bytes()
    }
}

#[cfg(not(host_model))]
pub use kernel::*;
