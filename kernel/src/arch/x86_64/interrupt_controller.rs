use crate::arch::x86_64::acpi::InterruptTopology;
use crate::arch::x86_64::apic::{IoApic, LocalApic, lapic};
use crate::arch::x86_64::percpu;
use crate::arch::x86_64::pic;
use crate::sync::IrqSpinMutex;
use core::sync::atomic::{AtomicBool, Ordering};

static APIC_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerKind {
    Apic,
    LegacyPic,
}

/// Snapshot of one active IOAPIC redirection entry, used by IOMMU Interrupt
/// Remapping to atomically convert physical RTEs into remappable format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApicRoute {
    pub ioapic_id: u8,
    pub pin: u8,
    pub vector: u8,
    pub dest_apic_id: u8,
    pub active_low: bool,
    pub level_triggered: bool,
    pub masked: bool,
}

pub struct InterruptController {
    pub lapic: LocalApic,
    pub ioapic: IoApic,
    pub ioapic_id: u8,
    pub secondary_ioapic: Option<IoApic>,
    pub secondary_ioapic_id: Option<u8>,
    pub mode: ControllerKind,
    /// IOAPIC redirection table index for the timer (IRQ 0) after APIC init.
    /// Used to mask the entry once the Local APIC Timer takes over tick delivery.
    pub timer_irq_index: u8,
}

impl InterruptController {
    pub const fn new() -> Self {
        Self {
            lapic: LocalApic::new(),
            ioapic: IoApic::new(),
            ioapic_id: 0,
            secondary_ioapic: None,
            secondary_ioapic_id: None,
            mode: ControllerKind::LegacyPic,
            timer_irq_index: 0,
        }
    }

    pub fn init(&mut self, topology: Option<&InterruptTopology>) -> ControllerKind {
        // 1. Remap legacy PIC offsets first so no vectors collide with CPU exceptions (0..31)
        pic::init();
        #[cfg(not(feature = "apic"))]
        let _ = topology;

        // 2. Attempt APIC initialization only when explicitly enabled and
        // from ACPI-discovered topology.
        #[cfg(feature = "apic")]
        if let Some(topology) = topology {
            let (timer_gsi, timer_flags) = topology.gsi_for_irq(0);
            let (keyboard_gsi, keyboard_flags) = topology.gsi_for_irq(1);
            let timer_ioapic = topology.ioapic_for_gsi(timer_gsi);
            let keyboard_ioapic = topology.ioapic_for_gsi(keyboard_gsi);
            if let (Some(timer_ioapic), Some(keyboard_ioapic)) = (timer_ioapic, keyboard_ioapic) {
                self.lapic.set_base_address(topology.lapic_address);
                self.ioapic.set_base_address(timer_ioapic.address);
                self.ioapic_id = timer_ioapic.id;

                let lapic_ready = self.lapic.init().is_ok();
                let same_ioapic = timer_ioapic.address == keyboard_ioapic.address;
                let timer_ready = if same_ioapic {
                    lapic_ready
                        && self
                            .ioapic
                            .init(
                                self.lapic.id() as u8,
                                timer_ioapic.gsi_base,
                                timer_gsi,
                                timer_flags,
                                keyboard_gsi,
                                keyboard_flags,
                            )
                            .is_ok()
                } else {
                    lapic_ready
                        && self
                            .ioapic
                            .init_single(
                                self.lapic.id() as u8,
                                timer_ioapic.gsi_base,
                                timer_gsi,
                                0x20,
                                timer_flags,
                            )
                            .is_ok()
                };

                let keyboard_ready = if same_ioapic {
                    timer_ready
                } else {
                    let mut secondary = IoApic::new();
                    secondary.set_base_address(keyboard_ioapic.address);
                    let ready = lapic_ready
                        && secondary
                            .init_single(
                                self.lapic.id() as u8,
                                keyboard_ioapic.gsi_base,
                                keyboard_gsi,
                                0x21,
                                keyboard_flags,
                            )
                            .is_ok();
                    if ready {
                        self.secondary_ioapic = Some(secondary);
                        self.secondary_ioapic_id = Some(keyboard_ioapic.id);
                    }
                    ready
                };

                if timer_ready && keyboard_ready {
                    // Completely mask 8259 PIC to disable legacy IRQ routing
                    pic::mask_all();

                    // COM1 receive (ISA IRQ 4), on whichever IOAPIC has it.
                    #[cfg(feature = "serial")]
                    {
                        let (serial_gsi, serial_flags) = topology.gsi_for_irq(4);
                        let lapic_id = self.lapic.id() as u8;
                        let vector = crate::drivers::serial::RECEIVE_VECTOR;
                        match topology.ioapic_for_gsi(serial_gsi) {
                            Some(ioapic) if ioapic.address == timer_ioapic.address => {
                                let index = (serial_gsi - ioapic.gsi_base) as u8;
                                self.ioapic.set_redirection_with_flags(
                                    index,
                                    vector,
                                    lapic_id,
                                    serial_flags,
                                    false,
                                );
                            }
                            Some(ioapic) => {
                                if let Some(secondary) = self
                                    .secondary_ioapic
                                    .as_mut()
                                    .filter(|other| other.base_address() == ioapic.address)
                                {
                                    let index = (serial_gsi - ioapic.gsi_base) as u8;
                                    secondary.set_redirection_with_flags(
                                        index,
                                        vector,
                                        lapic_id,
                                        serial_flags,
                                        false,
                                    );
                                } else {
                                    crate::serial_println!(
                                        "[APIC] COM1 IRQ on another IOAPIC; serial input disabled"
                                    );
                                }
                            }
                            None => {}
                        }
                    }

                    // Remember the IOAPIC table index for timer IRQ so that
                    // apic_timer::init() can mask it once the LAPIC timer is live.
                    self.timer_irq_index = timer_gsi.saturating_sub(timer_ioapic.gsi_base) as u8;

                    self.mode = ControllerKind::Apic;
                    APIC_ACTIVE.store(true, Ordering::Release);
                    percpu::bsp().set_apic_id(self.lapic.id());
                    return ControllerKind::Apic;
                }
            }
        }

        // 4. Fallback Path: keep 8259 PIC active with Timer & Keyboard
        // unmasked. APIC mode leaves the legacy PIC fully masked.
        pic::unmask_legacy_irqs();
        self.mode = ControllerKind::LegacyPic;
        ControllerKind::LegacyPic
    }

    pub fn notify_end_of_interrupt(&self, vector: u8) {
        match self.mode {
            ControllerKind::Apic => {
                self.lapic.eoi();
            }
            ControllerKind::LegacyPic => {
                pic::notify_end_of_interrupt(vector);
            }
        }
    }

    /// Mask the IOAPIC timer redirection entry so the PIT no longer delivers
    /// Vector 0x20 interrupts once the Local APIC Timer has taken over.
    #[cfg(feature = "apic-timer")]
    pub fn mask_ioapic_timer(&mut self) {
        self.ioapic.mask_timer_irq(self.timer_irq_index);
    }
}

impl Default for InterruptController {
    fn default() -> Self {
        Self::new()
    }
}

/// Every IRQ handler takes this lock to send EOI, so holders must mask
/// interrupts or the next tick would spin on it forever.
pub static CONTROLLER: IrqSpinMutex<InterruptController> =
    IrqSpinMutex::new(InterruptController::new());

pub fn init(topology: Option<&InterruptTopology>) -> ControllerKind {
    CONTROLLER.lock().init(topology)
}

pub fn is_apic() -> bool {
    APIC_ACTIVE.load(Ordering::Acquire)
}

pub fn notify_end_of_interrupt(vector: u8) {
    if APIC_ACTIVE.load(Ordering::Acquire) {
        lapic::eoi_current();
    } else {
        CONTROLLER.lock().notify_end_of_interrupt(vector);
    }
}

/// The Local APIC ID MSI messages should target (BSP), or `None` in legacy PIC
/// mode, where nothing would deliver them (and nothing would take the EOI).
pub fn msi_destination() -> Option<u32> {
    msi_destination_for_cpu(0)
}

/// The Local APIC / x2APIC ID for online logical CPU `cpu_index`, or `None`
/// outside APIC mode or if `cpu_index` is not online.
pub fn msi_destination_for_cpu(cpu_index: usize) -> Option<u32> {
    if !APIC_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    if cpu_index == 0 {
        return Some(percpu::bsp().apic_id());
    }
    let cpu = percpu::by_index(cpu_index)?;
    cpu.online.load(Ordering::Acquire).then(|| cpu.apic_id())
}

/// Retarget an active IOAPIC pin to logical CPU `cpu_index`.
///
/// When IOMMU Interrupt Remapping is enabled, updates the pin's IRTE in place
/// (supporting 32-bit x2APIC IDs); otherwise updates the physical IOAPIC RTE's
/// 8-bit APIC destination field directly.
pub fn set_ioapic_affinity(ioapic_id: u8, pin: u8, cpu_index: usize) -> Result<(), &'static str> {
    let apic_id = msi_destination_for_cpu(cpu_index).ok_or("target CPU not online or PIC mode")?;
    #[cfg(feature = "iommu")]
    if crate::arch::x86_64::iommu::intremap_enabled() {
        return crate::arch::x86_64::iommu::set_ioapic_affinity(ioapic_id, pin, apic_id);
    }
    if apic_id > u32::from(u8::MAX) {
        return Err("APIC ID exceeds 8-bit physical IOAPIC destination without IR");
    }
    let mut controller = CONTROLLER.lock();
    if controller.mode != ControllerKind::Apic {
        return Err("cannot set IOAPIC affinity outside APIC mode");
    }
    let update = |ioapic: &mut IoApic| {
        let (low, high) = ioapic.read_redirection(pin);
        let new_high = (high & 0x00ff_ffff) | (apic_id << 24);
        ioapic.write_redirection_raw(pin, low, new_high);
    };
    if controller.ioapic_id == ioapic_id {
        update(&mut controller.ioapic);
        return Ok(());
    }
    if controller.secondary_ioapic_id == Some(ioapic_id)
        && let Some(sec) = controller.secondary_ioapic.as_mut()
    {
        update(sec);
        return Ok(());
    }
    Err("unknown IOAPIC id")
}

/// Whether the CPU supports x2APIC MSR mode and the APIC controller is active.
pub fn x2apic_supported() -> bool {
    APIC_ACTIVE.load(Ordering::Acquire) && LocalApic::x2apic_supported()
}

/// Whether the Local APIC is currently operating in x2APIC MSR mode.
pub fn x2apic_enabled() -> bool {
    CONTROLLER.lock().lapic.is_x2apic()
}

/// Switch the active Local APIC from xAPIC MMIO mode to x2APIC MSR mode.
pub fn enable_x2apic() -> Result<u32, &'static str> {
    let mut controller = CONTROLLER.lock();
    if controller.mode != ControllerKind::Apic {
        return Err("cannot enable x2APIC outside APIC mode");
    }
    let id = controller.lapic.enable_x2apic()?;
    percpu::bsp().set_apic_id(id);
    Ok(id)
}

/// Collect every programmed IOAPIC redirection entry (ignoring unused `0xFF`
/// masked entries) for IOMMU Interrupt Remapping setup.
#[cfg(feature = "iommu")]
pub fn ioapic_routes() -> alloc::vec::Vec<IoApicRoute> {
    let controller = CONTROLLER.lock();
    let mut routes = alloc::vec::Vec::new();
    if controller.mode != ControllerKind::Apic {
        return routes;
    }

    let collect = |ioapic: &IoApic, ioapic_id: u8, out: &mut alloc::vec::Vec<IoApicRoute>| {
        let max_entries = ioapic.max_redirection_entries().min(240) as u8;
        for pin in 0..max_entries {
            let (low, high) = ioapic.read_redirection(pin);
            let vector = (low & 0xff) as u8;
            let masked = low & (1 << 16) != 0;
            // Skip untouched dummy slots (initialized to vector 0xFF, masked).
            if vector == 0xff && masked {
                continue;
            }
            out.push(IoApicRoute {
                ioapic_id,
                pin,
                vector,
                dest_apic_id: ((high >> 24) & 0xff) as u8,
                active_low: low & (1 << 13) != 0,
                level_triggered: low & (1 << 15) != 0,
                masked,
            });
        }
    };

    collect(&controller.ioapic, controller.ioapic_id, &mut routes);
    if let (Some(sec), Some(sec_id)) =
        (&controller.secondary_ioapic, controller.secondary_ioapic_id)
    {
        collect(sec, sec_id, &mut routes);
    }
    routes
}

/// Overwrite raw `(low, high)` halves of pin `pin` on the IOAPIC with MADT ID `ioapic_id`.
#[cfg(feature = "iommu")]
pub fn write_ioapic_rte_raw(ioapic_id: u8, pin: u8, low: u32, high: u32) -> bool {
    let mut controller = CONTROLLER.lock();
    if controller.mode != ControllerKind::Apic {
        return false;
    }
    if controller.ioapic_id == ioapic_id {
        controller.ioapic.write_redirection_raw(pin, low, high);
        return true;
    }
    if controller.secondary_ioapic_id == Some(ioapic_id)
        && let Some(sec) = controller.secondary_ioapic.as_mut()
    {
        sec.write_redirection_raw(pin, low, high);
        return true;
    }
    false
}
