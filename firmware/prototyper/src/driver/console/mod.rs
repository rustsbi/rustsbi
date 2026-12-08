//! Byte-oriented console backends.
//!
//! # References
//!
//! - Devicetree bindings: [8250], [DesignWare APB UART], [AXI UART Lite],
//!   and [SiFive UART] describe the properties used in discovery.
//!
//! [8250]: https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/serial/8250.yaml
//! [DesignWare APB UART]: https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/serial/snps-dw-apb-uart.yaml
//! [AXI UART Lite]: https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/serial/xlnx%2Copb-uartlite.yaml
//! [SiFive UART]: https://github.com/torvalds/linux/blob/a500db7819c50db59e55f1b4fa1c3baa5a2616f3/Documentation/devicetree/bindings/serial/sifive-serial.yaml

mod axi_lite;
mod bl808;
mod pl011;
mod sifive;
mod uart16550;
mod xscale;

use alloc::boxed::Box;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
};

use crate::devicetree::find_first;

/// Byte-oriented console device.
pub(crate) trait ConsoleDevice: Send {
    /// Writes bytes from `src` without blocking and returns the number of bytes written.
    fn write(&mut self, src: &[u8]) -> Result<usize>;

    /// Reads available bytes into `dst` without blocking and returns the number of bytes read.
    fn read(&mut self, dst: &mut [u8]) -> Result<usize>;
}

/// A UART description pending MMIO acquisition.
pub(crate) enum Desc {
    Uart16550(uart16550::Desc),
    AxiLite(axi_lite::Desc),
    Bl808(bl808::Desc),
    Sifive(sifive::Desc),
    Pl011(pl011::Desc),
    Xscale(xscale::Desc),
}

impl Desc {
    pub(crate) fn init(self) -> Result<Box<dyn ConsoleDevice>> {
        Ok(match self {
            Self::Uart16550(uart16550::Desc::U8(desc)) => Box::new(uart16550::Device::<
                uart16550::U8RegisterAccess,
            >::init(desc)?),
            Self::Uart16550(uart16550::Desc::U32(desc)) => Box::new(uart16550::Device::<
                uart16550::U32RegisterAccess,
            >::init(desc)?),
            Self::AxiLite(desc) => Box::new(axi_lite::Device::init(desc)?),
            Self::Bl808(desc) => Box::new(bl808::Device::init(desc)?),
            Self::Sifive(desc) => Box::new(sifive::Device::init(desc)?),
            Self::Pl011(desc) => Box::new(pl011::Device::init(desc)?),
            Self::Xscale(desc) => Box::new(xscale::Device::init(desc)?),
        })
    }
}

/// Selects the console named by `/chosen/stdout-path`.
///
/// If the chosen console is absent or unsupported, scans for the first
/// supported UART in an enabled subtree. A malformed supported UART returns an error.
pub(crate) fn select(fdt: &DeviceTreeView<'_>) -> Result<Option<Desc>> {
    if let Some(chosen) = fdt.find_enabled_node("/chosen")
        && let Some(stdout_path) = chosen
            .property("stdout-path")
            .and_then(|property| property.as_str())
            .and_then(|path| path.split(':').next())
        && let Some(node) = fdt.find_enabled_node(stdout_path)
        && let Some(console) = describe(fdt, node)?
    {
        return Ok(Some(console));
    }

    find_first(fdt, |node| describe(fdt, node))
}

/// Parses a UART node in its declared `compatible` order.
///
/// Returns [`Error::InvalidParam`] if a supported binding matches but no
/// parser accepts the node.
fn describe(fdt: &DeviceTreeView<'_>, node: FdtNode<'_, '_>) -> Result<Option<Desc>> {
    let Some(compatibles) = node.compatible() else {
        return Ok(None);
    };
    let mut matched = false;
    for compatible in compatibles.all() {
        let description = match compatible {
            "ns16550" | "ns16550a" | "snps,dw-apb-uart" | "allwinner,sunxi-uart" => {
                uart16550::describe(fdt, node, compatible)?.map(Desc::Uart16550)
            }
            "xlnx,xps-uartlite-1.00.a" => Some(Desc::AxiLite(axi_lite::describe(fdt, node)?)),
            "bflb,bl808-uart" => Some(Desc::Bl808(bl808::describe(fdt, node)?)),
            "sifive,uart0" => Some(Desc::Sifive(sifive::describe(fdt, node)?)),
            "pl011" | "arm,pl011" => Some(Desc::Pl011(pl011::describe(fdt, node)?)),
            "intel,xscale-uart" | "spacemit,k1-uart" => {
                Some(Desc::Xscale(xscale::describe(fdt, node)?))
            }
            _ => continue,
        };
        if description.is_some() {
            return Ok(description);
        }
        matched = true;
    }
    if matched {
        Err(Error::InvalidParam)
    } else {
        Ok(None)
    }
}
