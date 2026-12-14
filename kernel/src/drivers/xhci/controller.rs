use alloc::vec::Vec;
use core::mem::ManuallyDrop;
use core::ptr::{read_volatile, write_volatile};

use crate::drivers::pci::{self, Enable, MappedBar, device::PciDevice};
use crate::mm::dma::DmaBuffer;
use crate::{scheduler, time};

use super::protocol::{self, Kind};
use super::ring::{Ring, Trb};
use super::{Input, Result, deadline, dma, wait};

// Operational registers and xHCI 4.19 PORTSC fields.
const USBCMD: usize = 0;
const USBSTS: usize = 4;
const PAGESIZE: usize = 8;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;
const CONFIG: usize = 0x38;
const PORT_BASE: usize = 0x400;
const RUN: u32 = 1;
const RESET: u32 = 2;
const HALTED: u32 = 1;
const HOST_ERROR: u32 = (1 << 2) | (1 << 12);
const NOT_READY: u32 = 1 << 11;
const CONNECTED: u32 = 1;
const ENABLED: u32 = 2;
const PORT_RESET: u32 = 1 << 4;
const PORT_POWER: u32 = 1 << 9;
const CONNECT_CHANGED: u32 = 1 << 17;
const PORT_WRITABLE: u32 = PORT_POWER | (3 << 14) | (7 << 25);

const TRANSFER_EVENT: u32 = 32;
const COMMAND_COMPLETION: u32 = 33;
const SUCCESS: u32 = 1;
const SHORT_PACKET: u32 = 13;
const IOC: u32 = 1 << 5;
const ISP: u32 = 1 << 2;
const TIMEOUT_MS: u64 = 1_000;
const EVENT_TIMEOUT: &str = "xHCI event timed out";
const PAGE: usize = 4096;

struct Mmio {
    base: usize,
    size: usize,
}

impl Mmio {
    fn check(&self, offset: usize, length: usize) -> Result<()> {
        if offset <= self.size && length <= self.size - offset {
            Ok(())
        } else {
            Err("register outside xHCI BAR")
        }
    }

    fn read(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn write(&self, offset: usize, value: u32) {
        unsafe { write_volatile((self.base + offset) as *mut u32, value) }
    }

    fn write64(&self, offset: usize, value: u64) {
        // xHCI permits low-dword then high-dword accesses to 64-bit registers.
        self.write(offset, value as u32);
        self.write(offset + 4, (value >> 32) as u32);
    }

    fn claim_legacy(&self, offset: usize) -> Result<()> {
        self.check(offset, 8)?;
        const BIOS_OWNED: u32 = 1 << 16;
        const OS_OWNED: u32 = 1 << 24;
        // Set only the OS semaphore byte, leaving the firmware's byte alone.
        unsafe {
            let semaphore = (self.base + offset + 3) as *mut u8;
            write_volatile(semaphore, read_volatile(semaphore) | 1)
        };
        if !wait(TIMEOUT_MS, || {
            self.read(offset) & (BIOS_OWNED | OS_OWNED) == OS_OWNED
        }) {
            return Err("firmware ownership handoff timed out");
        }
        // Preserve reserved fields, disable legacy SMIs, and acknowledge W1C status.
        let control = self.read(offset + 4);
        self.write(offset + 4, (control & 0x000e_1fee) | (7 << 29));
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Usb2Ports {
    offset: u8,
    count: u8,
    slot_type: u32,
    low_speeds: u16,
    full_speeds: u16,
}

impl Usb2Ports {
    fn contains(self, port: u8) -> bool {
        port >= self.offset && port - self.offset < self.count
    }
}

struct Registers {
    io: Mmio,
    op: usize,
    interrupter: usize,
    doorbells: usize,
    ports: u8,
    slots: u8,
    scratchpads: usize,
    context_size: usize,
    port_groups: Vec<Usb2Ports>,
}

impl Registers {
    fn discover(device: &PciDevice) -> Result<Self> {
        pci::enable(
            device,
            Enable {
                memory: true,
                ..Enable::default()
            },
        );
        let MappedBar::Memory { address, size } = pci::map_bar(device, 0)? else {
            return Err("xHCI requires a memory BAR");
        };
        let io = Mmio {
            base: address as usize,
            size: size as usize,
        };
        io.check(0, 0x20)?;
        let op = (io.read(0) & 0xff) as usize;
        if op < 0x20 || !op.is_multiple_of(4) {
            return Err("invalid xHCI capability length");
        }
        let structural = io.read(4);
        let structural2 = io.read(8);
        let capabilities = io.read(0x10);
        let ports = (structural >> 24) as u8;
        let slots = structural as u8;
        if slots == 0 || ports == 0 {
            return Err("controller has no slots or ports");
        }
        let interrupter = (io.read(0x18) as usize & !0x1f) + 0x20;
        let doorbells = io.read(0x14) as usize & !3;
        io.check(op, PORT_BASE + usize::from(ports) * 16)?;
        io.check(interrupter, 0x20)?;
        io.check(doorbells, (usize::from(slots) + 1) * 4)?;

        let mut port_groups = Vec::new();
        let mut offset = ((capabilities >> 16) as usize) * 4;
        while offset != 0 {
            io.check(offset, 4)?;
            let header = io.read(offset);
            match header as u8 {
                1 => io.claim_legacy(offset)?,
                2 if header >> 24 == 2 => {
                    port_groups.push(Self::usb2_ports(&io, offset, ports)?);
                }
                _ => {}
            }
            let next = ((header >> 8) & 0xff) as usize * 4;
            offset = if next == 0 { 0 } else { offset + next };
        }

        Ok(Self {
            io,
            op,
            interrupter,
            doorbells,
            ports,
            slots,
            port_groups,
            scratchpads: (((structural2 >> 21) & 31) << 5 | (structural2 >> 27)) as usize,
            context_size: if capabilities & 4 != 0 { 64 } else { 32 },
        })
    }

    fn usb2_ports(io: &Mmio, offset: usize, ports: u8) -> Result<Usb2Ports> {
        io.check(offset, 16)?;
        let mapping = io.read(offset + 8);
        let start = mapping as u8;
        let count = (mapping >> 8) as u8;
        if start == 0 || count == 0 || u16::from(start) + u16::from(count) > u16::from(ports) + 1 {
            return Err("invalid USB 2 root port range");
        }
        let entries = (mapping >> 28) as usize;
        io.check(offset + 16, entries * 4)?;
        let mut low_speeds = 0;
        let mut full_speeds = 0;
        for index in 0..entries {
            let speed = io.read(offset + 16 + index * 4);
            let id = 1 << (speed & 15);
            let rate = u64::from(speed >> 16) * 1000u64.pow((speed >> 4) & 3);
            match rate {
                1_500_000 => low_speeds |= id,
                12_000_000 => full_speeds |= id,
                _ => {}
            }
        }
        if entries == 0 {
            low_speeds = 1 << 2;
            full_speeds = 1 << 1;
        }
        Ok(Usb2Ports {
            offset: start,
            count,
            slot_type: io.read(offset + 12) & 31,
            low_speeds,
            full_speeds,
        })
    }

    fn read(&self, offset: usize) -> u32 {
        self.io.read(self.op + offset)
    }

    fn write(&self, offset: usize, value: u32) {
        self.io.write(self.op + offset, value);
    }

    fn stop(&self) -> bool {
        self.write(USBCMD, 0);
        wait(TIMEOUT_MS, || self.read(USBSTS) & HALTED != 0)
    }

    fn port_offset(port: u8) -> usize {
        PORT_BASE + (usize::from(port) - 1) * 16
    }

    fn port(&self, port: u8) -> u32 {
        self.read(Self::port_offset(port))
    }

    fn ring(&self, slot: u8, target: u8) {
        self.io
            .write(self.doorbells + usize::from(slot) * 4, u32::from(target));
    }
}

struct Scratchpads {
    table: DmaBuffer,
    _pages: Vec<DmaBuffer>,
}

impl Scratchpads {
    fn new(device: crate::drivers::pci::config::Address, count: usize) -> Result<Option<Self>> {
        if count == 0 {
            return Ok(None);
        }
        let mut table = dma(device, count * 8)?;
        let mut pages = Vec::new();
        for index in 0..count {
            let page = dma(device, PAGE)?;
            write_pointer(&mut table, index, page.device_address().0);
            pages.push(page);
        }
        Ok(Some(Self {
            table,
            _pages: pages,
        }))
    }
}

struct Endpoint {
    dci: u8,
    kind: Kind,
    report_size: u8,
    length: u8,
    ring: Ring,
    report: DmaBuffer,
    pending: Option<u64>,
    input: Input,
}

impl Endpoint {
    fn queue(&mut self, regs: &Registers, slot: u8) {
        let [address] = self.ring.submit([Trb::new(
            1,
            self.report.device_address().0,
            u32::from(self.length),
            IOC | ISP,
        )]);
        self.pending = Some(address);
        regs.ring(slot, self.dci);
    }
}

struct Slot {
    id: u8,
    input: DmaBuffer,
    output: DmaBuffer,
    control: Ring,
    transfer: DmaBuffer,
    endpoints: Vec<Endpoint>,
}

impl Slot {
    fn new(device: crate::drivers::pci::config::Address, context_size: usize) -> Result<Self> {
        Ok(Self {
            id: 0,
            input: dma(device, 33 * context_size)?,
            output: dma(device, 32 * context_size)?,
            control: Ring::new(device, true)?,
            transfer: dma(device, PAGE)?,
            endpoints: Vec::new(),
        })
    }
}

struct Memory {
    dcbaa: DmaBuffer,
    _scratchpads: Option<Scratchpads>,
    commands: Ring,
    events: Ring,
    event_table: DmaBuffer,
    slot: Option<Slot>,
    active: Vec<(u8, Slot)>,
}

pub(super) struct Controller {
    pci_address: crate::drivers::pci::config::Address,
    regs: Registers,
    memory: ManuallyDrop<Memory>,
}

impl Drop for Controller {
    fn drop(&mut self) {
        if self.regs.stop() {
            // A halted controller cannot access any of its DMA structures.
            unsafe { ManuallyDrop::drop(&mut self.memory) };
        } else {
            crate::kerror!("xhci: halt timed out, retaining controller DMA memory");
        }
    }
}

impl Controller {
    pub fn new(device: &PciDevice) -> Result<Self> {
        let regs = Registers::discover(device)?;
        if !wait(TIMEOUT_MS, || regs.read(USBSTS) & NOT_READY == 0) || !regs.stop() {
            return Err("controller did not halt");
        }
        regs.write(USBCMD, RESET);
        if !wait(TIMEOUT_MS, || {
            regs.read(USBCMD) & RESET == 0 && regs.read(USBSTS) & NOT_READY == 0
        }) {
            return Err("controller reset timed out");
        }
        if regs.read(PAGESIZE) & 1 == 0 {
            return Err("controller does not support 4 KiB pages");
        }

        let mut dcbaa = dma(device.address, (usize::from(regs.slots) + 1) * 8)?;
        let scratchpads = Scratchpads::new(device.address, regs.scratchpads)?;
        if let Some(scratchpads) = &scratchpads {
            write_pointer(&mut dcbaa, 0, scratchpads.table.device_address().0);
        }
        let commands = Ring::new(device.address, true)?;
        let events = Ring::new(device.address, false)?;
        let mut event_table = dma(device.address, 16)?;
        events.describe_event_segment(&mut event_table);
        let controller = Self {
            pci_address: device.address,
            regs,
            memory: ManuallyDrop::new(Memory {
                dcbaa,
                _scratchpads: scratchpads,
                commands,
                events,
                event_table,
                slot: None,
                active: Vec::new(),
            }),
        };
        let Self { regs, memory, .. } = &controller;
        pci::enable(
            device,
            Enable {
                memory: true,
                bus_master: true,
                ..Enable::default()
            },
        );
        memory.dcbaa.sync_for_device();
        regs.write(CONFIG, u32::from(regs.slots));
        regs.io
            .write64(regs.op + DCBAAP, memory.dcbaa.device_address().0);
        regs.io.write64(regs.op + CRCR, memory.commands.base() | 1);
        regs.io.write(regs.interrupter, 1); // Clear IP and leave interrupts disabled.
        regs.io.write(regs.interrupter + 8, 1); // One event ring segment.
        regs.io
            .write64(regs.interrupter + 0x18, memory.events.base());
        regs.io.write64(
            regs.interrupter + 0x10,
            memory.event_table.device_address().0,
        );
        regs.write(USBCMD, RUN);
        if !wait(TIMEOUT_MS, || regs.read(USBSTS) & HALTED == 0) {
            return Err("controller did not start");
        }
        super::quirks::apply_pci_quirks(device);
        Ok(controller)
    }

    fn next_event(&mut self) -> Option<Trb> {
        let event = self.memory.events.pop()?;
        self.regs.io.write64(
            self.regs.interrupter + 0x18,
            self.memory.events.next_address() | 8, // Clear Event Handler Busy.
        );
        Some(event)
    }

    fn check_running(&self) -> Result<()> {
        if self.regs.read(USBSTS) & (HOST_ERROR | HALTED) != 0 {
            Err("controller stopped or reported a host error")
        } else {
            Ok(())
        }
    }

    fn await_event(&mut self, until: u64, mut accepts: impl FnMut(Trb) -> bool) -> Result<Trb> {
        loop {
            self.check_running()?;
            if let Some(event) = self.next_event() {
                if accepts(event) {
                    return Ok(event);
                }
                self.input_event(event);
            }
            if time::ticks() >= until {
                return Err(EVENT_TIMEOUT);
            }
            // Let other tasks run while the controller processes the request.
            scheduler::sleep_ms(1);
        }
    }

    fn command(&mut self, command: Trb) -> Result<Trb> {
        self.check_running()?;
        let [address] = self.memory.commands.submit([command]);
        self.regs.ring(0, 0);
        let event = self.await_event(deadline(TIMEOUT_MS), |event| {
            event.kind() == COMMAND_COMPLETION && event.parameter == address
        })?;
        if event.completion() != SUCCESS {
            crate::kdebug!(
                "xhci: command {} completion {}",
                command.kind(),
                event.completion()
            );
            return Err("xHCI command failed");
        }
        Ok(event)
    }

    pub fn run(&mut self) -> Result<()> {
        for port in 1..=self.regs.ports {
            if self.port_group(port).is_some() {
                let status = self.regs.port(port);
                if status & PORT_POWER == 0 {
                    self.regs.write(
                        Registers::port_offset(port),
                        (status & PORT_WRITABLE) | PORT_POWER,
                    );
                }
            }
        }
        scheduler::sleep_ms(100);
        self.scan_ports(true)?;
        #[cfg(feature = "usb-keyboard")]
        if !self.memory.active.iter().any(|(_, slot)| {
            slot.endpoints
                .iter()
                .any(|endpoint| endpoint.kind == Kind::Keyboard)
        }) {
            crate::kinfo!("xhci: no supported USB keyboard found");
        }
        let mut next_scan = deadline(100);
        loop {
            self.check_running()?;
            for _ in 0..256 {
                let Some(event) = self.next_event() else {
                    break;
                };
                self.input_event(event);
            }
            if time::ticks() >= next_scan {
                self.scan_ports(false)?;
                next_scan = deadline(100);
            }
            let now_ms = time::ticks();
            for (_, slot) in &mut self.memory.active {
                for endpoint in &mut slot.endpoints {
                    endpoint.input.tick(now_ms);
                }
            }
            if self.memory.active.is_empty() {
                scheduler::sleep_until(next_scan);
            } else {
                scheduler::sleep_ms(2);
            }
        }
    }

    fn port_group(&self, port: u8) -> Option<Usb2Ports> {
        self.regs
            .port_groups
            .iter()
            .copied()
            .find(|g| g.contains(port))
    }

    fn scan_ports(&mut self, first: bool) -> Result<()> {
        for port in 1..=self.regs.ports {
            let Some(group) = self.port_group(port) else {
                continue;
            };
            if let Some(index) = self.memory.active.iter().position(|(p, _)| *p == port) {
                if self.device_present(port) {
                    continue;
                }
                let id = self.memory.active[index].1.id;
                self.disable_slot(id)?;
                let (_, slot) = self.memory.active.swap_remove(index);
                for endpoint in &slot.endpoints {
                    crate::kinfo!(
                        "xhci: USB {} disconnected from root port {}",
                        endpoint.kind.name(),
                        port
                    );
                }
            } else if !first && self.regs.port(port) & CONNECT_CHANGED == 0 {
                continue;
            }
            let status = self.regs.port(port);
            self.regs.write(
                Registers::port_offset(port),
                (status & PORT_WRITABLE) | CONNECT_CHANGED,
            );
            if status & CONNECTED != 0 {
                self.attach(port, group)?;
            }
        }
        Ok(())
    }

    fn attach(&mut self, port: u8, group: Usb2Ports) -> Result<()> {
        let status = self.regs.port(port);
        self.regs.write(
            Registers::port_offset(port),
            (status & PORT_WRITABLE) | PORT_RESET,
        );
        if !wait(TIMEOUT_MS, || self.regs.port(port) & PORT_RESET == 0) {
            crate::kdebug!("xhci: root port {} reset timed out", port);
            return Ok(());
        }
        let status = self.regs.port(port);
        let speed = (status >> 10) & 15;
        if (group.low_speeds | group.full_speeds) & (1 << speed) == 0 {
            return Ok(());
        }
        scheduler::sleep_ms(10); // USB reset recovery.
        if !self.device_present(port) {
            return Ok(());
        }

        let mut slot = Slot::new(self.pci_address, self.regs.context_size)?;
        let enabled = self.command(Trb::new(9, 0, 0, group.slot_type << 16))?;
        slot.id = enabled.slot();
        if slot.id == 0 || slot.id > self.regs.slots {
            return Err("controller returned invalid slot ID");
        }
        write_pointer(
            &mut self.memory.dcbaa,
            usize::from(slot.id),
            slot.output.device_address().0,
        );
        self.memory.slot = Some(slot);
        match self.enumerate(port, speed, group.low_speeds & (1 << speed) != 0) {
            Ok(true) => {
                let mut slot = self.memory.slot.take().unwrap();
                for endpoint in &mut slot.endpoints {
                    endpoint.queue(&self.regs, slot.id);
                    crate::kinfo!(
                        "xhci: USB {} ready on root port {}",
                        endpoint.kind.name(),
                        port
                    );
                }
                self.memory.active.push((port, slot));
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => {
                crate::kdebug!("xhci: root port {}: {}", port, error);
                // A command timeout leaves ring ownership ambiguous.
                if error == EVENT_TIMEOUT {
                    return Err(error);
                }
            }
        }
        self.disable_slot(self.memory.slot.as_ref().unwrap().id)?;
        self.memory.slot = None;
        Ok(())
    }

    fn disable_slot(&mut self, id: u8) -> Result<()> {
        self.command(Trb::new(10, 0, 0, u32::from(id) << 24))?;
        write_pointer(&mut self.memory.dcbaa, usize::from(id), 0);
        Ok(())
    }

    fn input_context(&mut self, add_flags: u32) -> &mut Slot {
        let slot = self.memory.slot.as_mut().unwrap();
        slot.input.as_mut_slice().fill(0);
        write_word(&mut slot.input, 0, 1, add_flags);
        slot
    }

    fn context_command(&mut self, kind: u32) -> Result<()> {
        let slot = self.memory.slot.as_ref().unwrap();
        slot.input.sync_for_device();
        self.command(Trb::new(
            kind,
            slot.input.device_address().0,
            0,
            u32::from(slot.id) << 24,
        ))?;
        Ok(())
    }

    fn enumerate(&mut self, port: u8, speed: u32, low_speed: bool) -> Result<bool> {
        let context_size = self.regs.context_size;
        let slot = self.input_context(3);
        slot_context(&mut slot.input, context_size, port, speed, 1);
        endpoint_context(
            &mut slot.input,
            2 * context_size,
            4,
            0,
            8,
            slot.control.base(),
            8,
        );
        self.context_command(11)?; // Address Device.

        let transfer = self.control_in(0x0100, 8)?;
        let [18, 1, _, _, _, _, _, packet] = transfer else {
            return Err("invalid USB device descriptor");
        };
        if !matches!(*packet, 8 | 16 | 32 | 64) || (low_speed && *packet != 8) {
            return Err("invalid endpoint zero packet size");
        }
        if *packet != 8 {
            let packet = *packet;
            let slot = self.input_context(2);
            write_word(
                &mut slot.input,
                2 * context_size,
                1,
                u32::from(packet) << 16,
            );
            self.context_command(13)?; // Evaluate Context updates EP0's packet size.
        }

        let header = self.control_in(
            u16::from(protocol::CONFIGURATION) << 8,
            protocol::CONFIG_HEADER,
        )?;
        let size =
            protocol::configuration_size(header).ok_or("invalid USB configuration header")?;
        if size > PAGE {
            return Err("USB configuration exceeds the descriptor buffer");
        }
        let config = self.control_in(u16::from(protocol::CONFIGURATION) << 8, size)?;
        let enabled = |kind| match kind {
            Kind::Keyboard => cfg!(feature = "usb-keyboard"),
            Kind::Mouse => cfg!(feature = "usb-mouse"),
        };
        let interfaces = protocol::interfaces(config, low_speed, enabled)
            .ok_or("invalid USB configuration descriptors")?;
        let mut add_flags = 1;
        let pci_address = self.pci_address;
        let context_size = self.regs.context_size;
        let slot = self.input_context(0);
        for interface in interfaces.into_iter().flatten() {
            let dci = interface.endpoint * 2 + 1;
            if add_flags & (1 << dci) != 0 {
                return Err("duplicate USB boot HID endpoint");
            }
            add_flags |= 1 << dci;
            let report_size = interface.kind.report_size();
            let length = interface.packet_size.min(8);
            let ring = Ring::new(pci_address, true)?;
            endpoint_context(
                &mut slot.input,
                (usize::from(dci) + 1) * context_size,
                7,
                interface.interval,
                interface.packet_size,
                ring.base(),
                u32::from(length),
            );
            slot.endpoints.push(Endpoint {
                dci,
                kind: interface.kind,
                report_size,
                length,
                ring,
                report: dma(pci_address, usize::from(length))?,
                pending: None,
                input: Input::new(interface.kind).unwrap(),
            });
        }
        let Some(last) = slot.endpoints.iter().map(|endpoint| endpoint.dci).max() else {
            return Ok(false);
        };
        write_word(&mut slot.input, 0, 1, add_flags);
        slot_context(&mut slot.input, context_size, port, speed, last);
        self.context_command(12)?; // Configure Endpoints.
        let configuration = interfaces
            .into_iter()
            .flatten()
            .next()
            .unwrap()
            .configuration;
        self.control_out(0, 9, u16::from(configuration), 0)?;
        for interface in interfaces.into_iter().flatten() {
            self.control_out(0x21, 11, 0, u16::from(interface.number))?; // SET_PROTOCOL(Boot).
        }
        Ok(true)
    }

    fn control_in(&mut self, value: u16, length: usize) -> Result<&[u8]> {
        let slot = self.memory.slot.as_mut().unwrap();
        slot.transfer.as_mut_slice()[..length].fill(0);
        let setup = setup_packet(0x80, 6, value, 0, length as u16);
        let addresses = slot.control.submit([
            Trb::new(2, setup, 8, (1 << 6) | (3 << 16)),
            Trb::new(
                3,
                slot.transfer.device_address().0,
                length as u32,
                (1 << 16) | ISP,
            ),
            Trb::new(4, 0, 0, IOC),
        ]);
        self.regs.ring(slot.id, 1);
        let mut actual = length;
        let until = deadline(TIMEOUT_MS);
        loop {
            let event = self.transfer_event(until, &addresses)?;
            match event.completion() {
                SHORT_PACKET if event.parameter == addresses[1] => {
                    let residual = (event.status & 0xff_ffff) as usize;
                    actual = length
                        .checked_sub(residual)
                        .ok_or("invalid USB transfer length")?;
                }
                SUCCESS if event.parameter == addresses[2] => break,
                _ => return Err("USB descriptor transfer failed"),
            }
        }
        let buffer = &self.memory.slot.as_ref().unwrap().transfer;
        buffer.sync_for_cpu();
        Ok(&buffer.as_slice()[..actual])
    }

    fn control_out(&mut self, request_type: u8, request: u8, value: u16, index: u16) -> Result<()> {
        let slot = self.memory.slot.as_mut().unwrap();
        let addresses = slot.control.submit([
            Trb::new(
                2,
                setup_packet(request_type, request, value, index, 0),
                8,
                1 << 6,
            ),
            Trb::new(4, 0, 0, (1 << 16) | IOC),
        ]);
        self.regs.ring(slot.id, 1);
        let event = self.transfer_event(deadline(TIMEOUT_MS), &addresses)?;
        if event.completion() != SUCCESS || event.parameter != addresses[1] {
            return Err("USB configuration request failed");
        }
        Ok(())
    }

    fn transfer_event(&mut self, until: u64, addresses: &[u64]) -> Result<Trb> {
        let id = self.memory.slot.as_ref().unwrap().id;
        self.await_event(until, |event| {
            event.kind() == TRANSFER_EVENT
                && event.slot() == id
                && (event.control >> 16) as u8 & 31 == 1
                && addresses.contains(&event.parameter)
        })
    }

    fn device_present(&self, port: u8) -> bool {
        self.regs.port(port) & (CONNECTED | ENABLED | CONNECT_CHANGED) == CONNECTED | ENABLED
    }

    fn input_event(&mut self, event: Trb) {
        if event.kind() != TRANSFER_EVENT {
            return;
        }
        let Some((port, slot)) = self
            .memory
            .active
            .iter_mut()
            .find(|(_, slot)| slot.id == event.slot())
        else {
            return;
        };
        if self.regs.port(*port) & (CONNECTED | ENABLED | CONNECT_CHANGED) != CONNECTED | ENABLED {
            return;
        }
        let dci = (event.control >> 16) as u8 & 31;
        let Some(endpoint) = slot
            .endpoints
            .iter_mut()
            .find(|endpoint| endpoint.dci == dci)
        else {
            return;
        };
        if endpoint.pending != Some(event.parameter) {
            return;
        }
        endpoint.pending = None;
        if !matches!(event.completion(), SUCCESS | SHORT_PACKET) {
            crate::kdebug!("xhci: HID transfer failed on root port {}", port);
            return;
        }
        let residual = event.status & 0xff_ffff;
        if residual <= u32::from(endpoint.length - endpoint.report_size) {
            endpoint.report.sync_for_cpu();
            endpoint
                .input
                .report(&endpoint.report.as_slice()[..usize::from(endpoint.report_size)]);
        }
        endpoint.queue(&self.regs, slot.id);
    }
}

fn setup_packet(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> u64 {
    u64::from(request_type)
        | (u64::from(request) << 8)
        | (u64::from(value) << 16)
        | (u64::from(index) << 32)
        | (u64::from(length) << 48)
}

fn write_pointer(buffer: &mut DmaBuffer, index: usize, address: u64) {
    debug_assert!(index < buffer.len() / 8);
    unsafe { write_volatile(buffer.as_ptr().cast::<u64>().add(index), address.to_le()) };
}

fn write_word(buffer: &mut DmaBuffer, offset: usize, index: usize, value: u32) {
    buffer.as_mut_slice()[offset + index * 4..][..4].copy_from_slice(&value.to_le_bytes());
}

fn slot_context(buffer: &mut DmaBuffer, offset: usize, port: u8, speed: u32, entries: u8) {
    write_word(
        buffer,
        offset,
        0,
        (speed << 20) | (u32::from(entries) << 27),
    );
    write_word(buffer, offset, 1, u32::from(port) << 16);
}

fn endpoint_context(
    buffer: &mut DmaBuffer,
    offset: usize,
    kind: u32,
    interval: u8,
    packet: u8,
    ring: u64,
    average_trb: u32,
) {
    write_word(buffer, offset, 0, u32::from(interval) << 16);
    write_word(
        buffer,
        offset,
        1,
        (3 << 1) | (kind << 3) | (u32::from(packet) << 16),
    );
    write_word(buffer, offset, 2, ring as u32 | 1);
    write_word(buffer, offset, 3, (ring >> 32) as u32);
    let max_esit_payload = if kind == 7 {
        u32::from(packet) << 16
    } else {
        0
    };
    write_word(buffer, offset, 4, max_esit_payload | average_trb);
}
