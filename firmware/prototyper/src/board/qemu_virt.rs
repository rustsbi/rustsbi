//! QEMU `virt` board hooks: M-level APLIC delegation when machine IMSIC is active.
//!
//! [RISC-V AIA 1.0], sections 4.5.2–4.5.4 and 4.5.11, defines the register semantics.
//! The pinned [QEMU `virt`] source defines addresses and source count;
//! its pinned [APLIC header] defines the register-window size.
//! QEMU 10.1 reads the hart-index width from the supervisor MSI address register
//! when routing supervisor interrupts, so that compatibility field is repeated.
//!
//! [RISC-V AIA 1.0]: https://docs.riscv.org/reference/aia/_attachments/riscv-interrupts.pdf
//! [QEMU `virt`]: https://gitlab.com/qemu-project/qemu/-/blob/99e54ab5e7a6efc945af6d5661842155d1f3fc7a/hw/riscv/virt.c
//! [APLIC header]: https://gitlab.com/qemu-project/qemu/-/blob/99e54ab5e7a6efc945af6d5661842155d1f3fc7a/include/hw/intc/riscv_aplic.h

use bitflags::bitflags;
use core::mem::size_of;
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView},
    ipi,
    memory::{MmioRegion, PhysAddr, PhysAddrRange, RegRange},
};

use super::{Board, VendorDevices};
use crate::driver::core_devices::{self, AiaTopology, ImsicLayout};

const MODEL: &str = "riscv-virtio,qemu";

const SUPERVISOR_IMSIC_BASE: PhysAddr = PhysAddr::new(0x2800_0000);
const CLINT_BASE: PhysAddr = PhysAddr::new(0x0200_0000);
const CLINT_SIZE: usize = 0x1_0000;
const INTERRUPT_SOURCE_COUNT: usize = 96;

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: usize = 1usize << PAGE_SHIFT;
const PPN_BITS: u32 = 44;
const LHXW_SHIFT: u32 = 12;
const HHXW_SHIFT: u32 = 16;
const LHXS_SHIFT: u32 = 20;
const HHXS_SHIFT: u32 = 24;
const GROUP_SHIFT_BIAS: u32 = 24;

/// Reports whether `fdt` describes a QEMU `virt` machine.
pub(super) fn detect(fdt: &DeviceTreeView<'_>) -> bool {
    fdt.root()
        .property("model")
        .and_then(|property| property.as_str())
        == Some(MODEL)
}

/// QEMU `virt` board hooks.
pub(super) struct QemuVirt;

impl Board for QemuVirt {
    fn init(
        &self,
        fdt: &DeviceTreeView<'_>,
        handoff: &mut ColdbootHandoff,
    ) -> Result<Option<VendorDevices>> {
        if !ipi::uses_imsic() {
            return Ok(None);
        }
        let topology = core_devices::aia_topology(fdt)?;
        for range in configure_aia(topology)? {
            handoff.deny_pmp(range);
        }
        Ok(None)
    }
}

/// Configures QEMU `virt`'s M-level APLIC and returns the CLINT, APLIC, and
/// machine IMSIC physical windows that must be denied to S/U-mode in PMP.
fn configure_aia(topology: AiaTopology) -> Result<[PhysAddrRange; 3]> {
    let aplic = topology.machine_aplic.ok_or(Error::InvalidParam)?;
    let imsic = topology.imsic_files.ok_or(Error::InvalidParam)?;
    let clint = match topology.clint {
        Some(range) => range,
        None => PhysAddrRange::from_start_len(CLINT_BASE, CLINT_SIZE)?,
    };
    let supervisor_layout = topology.supervisor_imsic.unwrap_or(ImsicLayout {
        base: SUPERVISOR_IMSIC_BASE,
        guest_index_bits: 0,
        ..topology.machine_imsic
    });
    let sources = topology.delegated_sources.unwrap_or(INTERRUPT_SOURCE_COUNT);
    delegate_aplic(aplic, topology.machine_imsic, supervisor_layout, sources)?;
    Ok([clint, aplic.as_range(), imsic])
}

/// Routes all sources of a single-child machine APLIC to its supervisor domain.
pub(super) fn delegate_aplic(
    aplic: RegRange,
    machine: ImsicLayout,
    supervisor: ImsicLayout,
    sources: usize,
) -> Result<()> {
    if !(1..=1023).contains(&sources) {
        return Err(Error::InvalidParam);
    }
    let machine_msi = EncodedMsiAddress::machine(machine)?;
    let supervisor_msi = EncodedMsiAddress::supervisor(supervisor, machine)?;

    let registers = AplicRegisters::acquire(aplic)?;
    if registers.configure_and_delegate_sources(machine_msi, supervisor_msi, sources)? {
        warn!("AIA: M-level APLIC MSI configuration is locked");
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct EncodedMsiAddress {
    low: u32,
    high: u32,
}

impl EncodedMsiAddress {
    fn machine(layout: ImsicLayout) -> Result<Self> {
        let base_ppn = validated_base_ppn(layout)?;
        let hhxs = if layout.group_index_bits == 0 {
            0
        } else {
            layout.group_index_shift - GROUP_SHIFT_BIAS
        };
        let high = ((base_ppn >> u32::BITS) as u32)
            | (layout.hart_index_bits << LHXW_SHIFT)
            | (layout.group_index_bits << HHXW_SHIFT)
            | (layout.guest_index_bits << LHXS_SHIFT)
            | (hhxs << HHXS_SHIFT);
        Ok(Self {
            low: base_ppn as u32,
            high,
        })
    }

    fn supervisor(layout: ImsicLayout, machine: ImsicLayout) -> Result<Self> {
        let base_ppn = validated_base_ppn(layout)?;
        // AIA 1.0 §4.5.4 shares LHXW/HHXW/HHXS from `mmsiaddrcfgh` across M and S domains.
        if layout.hart_index_bits != machine.hart_index_bits
            || layout.group_index_bits != machine.group_index_bits
            || (layout.group_index_bits != 0
                && layout.group_index_shift != machine.group_index_shift)
        {
            return Err(Error::InvalidParam);
        }
        // AIA 1.0 §4.5.4 defines LHXS in `smsiaddrcfgh` and reserves HHXW/HHXS as zero.
        // QEMU 10.1+ also reads LHXW from `smsiaddrcfgh` when routing S-level MSIs.
        let high = ((base_ppn >> u32::BITS) as u32)
            | (layout.hart_index_bits << LHXW_SHIFT)
            | (layout.guest_index_bits << LHXS_SHIFT);
        Ok(Self {
            low: base_ppn as u32,
            high,
        })
    }
}

fn validated_base_ppn(layout: ImsicLayout) -> Result<u64> {
    if !layout.base.is_aligned_to(PAGE_SIZE) {
        return Err(Error::InvalidParam);
    }
    let base_ppn = layout.base.as_u64() >> PAGE_SHIFT;
    let low_bits = layout.guest_index_bits + layout.hart_index_bits;
    if base_ppn >> PPN_BITS != 0 || base_ppn & low_bits_mask(low_bits) != 0 {
        return Err(Error::InvalidParam);
    }
    if layout.group_index_bits != 0 {
        let group_shift = layout.group_index_shift - PAGE_SHIFT;
        if group_shift + layout.group_index_bits > PPN_BITS
            || base_ppn & (low_bits_mask(layout.group_index_bits) << group_shift) != 0
        {
            return Err(Error::InvalidParam);
        }
    }
    Ok(base_ppn)
}

const fn low_bits_mask(width: u32) -> u64 {
    if width == 0 { 0 } else { (1u64 << width) - 1 }
}

#[repr(usize)]
#[derive(Clone, Copy)]
enum Register {
    DomainConfig = 0x0000,
    MachineMsiAddressConfig = 0x1bc0,
    MachineMsiAddressConfigHigh = 0x1bc4,
    SupervisorMsiAddressConfig = 0x1bc8,
    SupervisorMsiAddressConfigHigh = 0x1bcc,
}

impl Register {
    const fn offset(self) -> usize {
        self as usize
    }
}

#[repr(usize)]
#[derive(Clone, Copy)]
enum RegisterArray {
    SourceConfig = 0x0004,
    ClearInterruptEnable = 0x1f00,
}

impl RegisterArray {
    const fn element_offset(self, index: usize) -> usize {
        (self as usize) + index * size_of::<u32>()
    }
}

#[repr(u32)]
enum SourceConfig {
    DelegateToChildZero = 1 << 10,
}

bitflags! {
    struct MsiAddressConfigHigh: u32 {
        const LOCKED = 1 << 31;
    }
}

struct AplicRegisters(MmioRegion);

impl AplicRegisters {
    fn acquire(range: RegRange) -> Result<Self> {
        Ok(Self(MmioRegion::acquire(range)?))
    }

    fn configure_and_delegate_sources(
        &self,
        machine_msi: EncodedMsiAddress,
        supervisor_msi: EncodedMsiAddress,
        sources: usize,
    ) -> Result<bool> {
        let msi_configuration_locked = MsiAddressConfigHigh::from_bits_retain(
            self.read(Register::MachineMsiAddressConfigHigh)?,
        )
        .contains(MsiAddressConfigHigh::LOCKED);
        if !msi_configuration_locked {
            self.write_msi_address_config(
                Register::MachineMsiAddressConfig,
                Register::MachineMsiAddressConfigHigh,
                machine_msi,
            )?;
            self.write_msi_address_config(
                Register::SupervisorMsiAddressConfig,
                Register::SupervisorMsiAddressConfigHigh,
                supervisor_msi,
            )?;
        }

        // The M domain does not deliver interrupts itself when its sources are
        // delegated to its S-level child, so `domaincfg.IE` and `domaincfg.DM`
        // remain clear.
        self.write(Register::DomainConfig, 0)?;

        let enable_words = (sources + 1).div_ceil(u32::BITS as usize);
        for word in 0..enable_words {
            self.write_array(RegisterArray::ClearInterruptEnable, word, u32::MAX)?;
        }
        for index in 0..sources {
            self.write_array(
                RegisterArray::SourceConfig,
                index,
                SourceConfig::DelegateToChildZero as u32,
            )?;
        }
        Ok(msi_configuration_locked)
    }

    fn write_msi_address_config(
        &self,
        low_register: Register,
        high_register: Register,
        address: EncodedMsiAddress,
    ) -> Result<()> {
        self.write(low_register, address.low)?;
        self.write(high_register, address.high)
    }

    fn read(&self, register: Register) -> Result<u32> {
        self.0.read(register.offset())
    }

    fn write(&self, register: Register, value: u32) -> Result<()> {
        self.0.write(register.offset(), value)
    }

    fn write_array(&self, registers: RegisterArray, index: usize, value: u32) -> Result<()> {
        self.0.write(registers.element_offset(index), value)
    }
}
