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

/// Discovers and initializes the console named by `/chosen/stdout-path`, falling
/// back to the first supported UART in an enabled subtree.
///
/// A malformed supported UART returns an error.
pub(crate) fn init(fdt: &DeviceTreeView<'_>) -> Result<Option<Box<dyn ConsoleDevice>>> {
    if let Some(chosen) = fdt.find_enabled_node("/chosen")
        && let Some(stdout_path) = chosen
            .property("stdout-path")
            .and_then(|property| property.as_str())
            .and_then(|path| path.split(':').next())
        && let Some(node) = fdt.find_enabled_node(stdout_path)
        && let Some(console) = init_node(fdt, node)?
    {
        return Ok(Some(console));
    }

    find_first(fdt, |node| init_node(fdt, node))
}

/// Initializes a UART node in its declared `compatible` order.
///
/// Returns [`Error::InvalidParam`] if a supported binding matches but no
/// driver accepts the node.
fn init_node(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
) -> Result<Option<Box<dyn ConsoleDevice>>> {
    let Some(compatibles) = node.compatible() else {
        return Ok(None);
    };
    let mut matched = false;
    for compatible in compatibles.all() {
        let device: Option<Box<dyn ConsoleDevice>> = match compatible {
            "ns16550" | "ns16550a" | "snps,dw-apb-uart" | "allwinner,sunxi-uart" => {
                uart16550::Uart16550::try_init(fdt, node, compatible)?
                    .map(|dev| Box::new(dev) as Box<dyn ConsoleDevice>)
            }
            "xlnx,xps-uartlite-1.00.a" => Some(Box::new(axi_lite::AxiLiteUart::init(fdt, node)?)),
            "bflb,bl808-uart" => Some(Box::new(bl808::Bl808Uart::init(fdt, node)?)),
            "sifive,uart0" => Some(Box::new(sifive::SifiveUart::init(fdt, node)?)),
            "pl011" | "arm,pl011" => Some(Box::new(pl011::Pl011Uart::init(fdt, node)?)),
            "intel,xscale-uart" | "spacemit,k1-uart" => {
                Some(Box::new(xscale::XscaleUart::init(fdt, node)?))
            }
            _ => continue,
        };
        if device.is_some() {
            return Ok(device);
        }
        matched = true;
    }
    if matched {
        Err(Error::InvalidParam)
    } else {
        Ok(None)
    }
}
