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
use crate::driver::core_devices::{self, AiaTopology};

const MODEL: &str = "riscv-virtio,qemu";

const SUPERVISOR_IMSIC_BASE: PhysAddr = PhysAddr::new(0x2800_0000);
const CLINT_BASE: PhysAddr = PhysAddr::new(0x0200_0000);
const CLINT_SIZE: usize = 0x1_0000;
const INTERRUPT_SOURCE_COUNT: usize = 96;

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: usize = 1usize << PAGE_SHIFT;
const HIGH_PPN_WIDTH: u32 = 12;
const HART_INDEX_WIDTH_SHIFT: u32 = 12;
const HART_INDEX_WIDTH_FIELD_WIDTH: u32 = 4;
const MAX_HART_INDEX_BITS: u32 = (1 << HART_INDEX_WIDTH_FIELD_WIDTH) - 1;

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
    let machine_msi = EncodedMsiAddress::machine(imsic.start(), topology.hart_index_bits)?;
    let supervisor_msi =
        EncodedMsiAddress::supervisor(SUPERVISOR_IMSIC_BASE, topology.hart_index_bits)?;

    let registers = AplicRegisters::acquire(aplic)?;
    if registers.configure_and_delegate_sources(machine_msi, supervisor_msi)? {
        warn!("AIA: M-level APLIC MSI configuration is locked");
    }
    Ok([clint, aplic.as_range(), imsic])
}

#[derive(Clone, Copy)]
struct EncodedMsiAddress {
    low: u32,
    high: u32,
}

impl EncodedMsiAddress {
    fn machine(base: PhysAddr, hart_index_bits: u32) -> Result<Self> {
        Self::encode(base, hart_index_bits)
    }

    fn supervisor(base: PhysAddr, hart_index_bits: u32) -> Result<Self> {
        // AIA defines LHXW in `mmsiaddrcfgh`.
        // QEMU 10.1 instead takes it from `smsiaddrcfgh` for an S-level domain,
        // so repeat it for that emulator.
        Self::encode(base, hart_index_bits)
    }

    fn encode(base: PhysAddr, hart_index_bits: u32) -> Result<Self> {
        if hart_index_bits > MAX_HART_INDEX_BITS || !base.is_aligned_to(PAGE_SIZE) {
            return Err(Error::InvalidParam);
        }

        let base_ppn = base.as_u64() >> PAGE_SHIFT;
        if base_ppn & low_bits_mask(hart_index_bits) != 0
            || base_ppn >> u32::BITS > low_bits_mask(HIGH_PPN_WIDTH)
        {
            return Err(Error::InvalidParam);
        }

        let high = ((base_ppn >> u32::BITS) as u32) | (hart_index_bits << HART_INDEX_WIDTH_SHIFT);
        Ok(Self {
            low: base_ppn as u32,
            high,
        })
    }
}

const fn low_bits_mask(width: u32) -> u64 {
    (1u64 << width) - 1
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

        let enable_words = (INTERRUPT_SOURCE_COUNT + 1).div_ceil(u32::BITS as usize);
        for word in 0..enable_words {
            self.write_array(RegisterArray::ClearInterruptEnable, word, u32::MAX)?;
        }
        for index in 0..INTERRUPT_SOURCE_COUNT {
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
