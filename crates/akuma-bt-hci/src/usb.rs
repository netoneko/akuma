//! The USB transport mapping (Core v5.4, Vol 4, Part B, §2).
//!
//! | HCI | USB |
//! |---|---|
//! | command | control OUT, `bmRequestType = 0x20` (class, interface), `bRequest = 0` |
//! | event | interrupt IN on the HCI interface |
//! | ACL out / in | bulk OUT / bulk IN on the HCI interface |
//!
//! FreeBSD's `ng_ubt.c` (BSD-2-Clause) uses the same `0x20` request
//! (`UBT_HCI_REQUEST`) addressed to the interface number.

use akuma_usb::descriptor::{
    self, ConfigurationDescriptor, EndpointDescriptor, InterfaceDescriptor, TransferType, descriptors,
};

/// `bInterfaceClass` / `bDeviceClass`: Wireless Controller.
pub const CLASS_WIRELESS: u8 = 0xe0;
/// `bInterfaceSubClass`: RF Controller.
pub const SUBCLASS_RF: u8 = 0x01;
/// `bInterfaceProtocol`: Bluetooth Programming Interface.
pub const PROTOCOL_BLUETOOTH: u8 = 0x01;

/// `bmRequestType` of an HCI command: host-to-device, class, interface.
pub const HCI_COMMAND_REQUEST_TYPE: u8 = 0x20;

/// The 8-byte setup packet that carries an HCI command of `len` bytes to
/// interface `iface`.
#[must_use]
pub const fn command_setup(iface: u8, len: u16) -> [u8; 8] {
    let l = len.to_le_bytes();
    [HCI_COMMAND_REQUEST_TYPE, 0, 0, 0, iface, 0, l[0], l[1]]
}

/// One endpoint the transport uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// `bEndpointAddress`, direction bit included.
    pub address: u8,
    /// `wMaxPacketSize`, the packet size bits only.
    pub max_packet: u16,
    /// `bInterval`.
    pub interval: u8,
}

/// Where a controller's HCI traffic goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoints {
    /// `bConfigurationValue` to select.
    pub configuration_value: u8,
    /// The HCI interface (alternate setting 0).
    pub interface: u8,
    /// Events.
    pub interrupt_in: Endpoint,
    /// ACL data from the controller.
    pub bulk_in: Endpoint,
    /// ACL data to the controller.
    pub bulk_out: Endpoint,
}

/// Is this class triple Wireless / RF / Bluetooth?
///
/// A composite device may say "see the interfaces" at device level instead,
/// so a controller is found by [`find_endpoints`], not by this alone.
#[must_use]
pub const fn is_bluetooth_class(class: u8, sub_class: u8, protocol: u8) -> bool {
    class == CLASS_WIRELESS && sub_class == SUBCLASS_RF && protocol == PROTOCOL_BLUETOOTH
}

/// Find the HCI interface in a configuration blob: the first
/// Wireless/RF/Bluetooth interface at alternate setting 0 with an interrupt
/// IN, a bulk IN and a bulk OUT endpoint.
///
/// Interface 1 (the SCO isochronous pair) and any vendor interface are left
/// alone; they are not needed for commands, events or ACL.
#[must_use]
pub fn find_endpoints(blob: &[u8]) -> Option<Endpoints> {
    let mut config = 0u8;
    let mut cur: Option<(u8, [Option<Endpoint>; 3])> = None;
    for d in descriptors(blob) {
        match d.descriptor_type {
            descriptor::descriptor_type::CONFIGURATION => {
                if let Some(c) = ConfigurationDescriptor::parse(d.bytes) {
                    config = c.configuration_value;
                }
            }
            descriptor::descriptor_type::INTERFACE => {
                if let Some(done) = cur.take().and_then(|(i, e)| complete(config, i, e)) {
                    return Some(done);
                }
                cur = InterfaceDescriptor::parse(d.bytes)
                    .filter(|i| {
                        i.alternate_setting == 0 && is_bluetooth_class(i.class, i.sub_class, i.protocol)
                    })
                    .map(|i| (i.interface_number, [None; 3]));
            }
            descriptor::descriptor_type::ENDPOINT => {
                if let (Some((_, eps)), Some(e)) = (cur.as_mut(), EndpointDescriptor::parse(d.bytes)) {
                    let ep = Endpoint { address: e.address, max_packet: e.max_packet_size & 0x7ff, interval: e.interval };
                    let slot = match (e.transfer_type(), e.direction_in()) {
                        (TransferType::Interrupt, true) => 0,
                        (TransferType::Bulk, true) => 1,
                        (TransferType::Bulk, false) => 2,
                        _ => continue,
                    };
                    if eps[slot].is_none() {
                        eps[slot] = Some(ep);
                    }
                }
            }
            _ => {}
        }
    }
    cur.and_then(|(i, e)| complete(config, i, e))
}

fn complete(config: u8, interface: u8, eps: [Option<Endpoint>; 3]) -> Option<Endpoints> {
    Some(Endpoints {
        configuration_value: config,
        interface,
        interrupt_in: eps[0]?,
        bulk_in: eps[1]?,
        bulk_out: eps[2]?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A typical two-interface Bluetooth configuration: interface 0 is HCI
    /// (interrupt 0x81, bulk 0x82 / 0x02), interface 1 alt 0 is the SCO pair
    /// with zero-size isochronous endpoints.
    const CFG: &[u8] = &[
        9, 2, 62, 0, 2, 1, 0, 0xe0, 50, //
        9, 4, 0, 0, 3, 0xe0, 1, 1, 0, //
        7, 5, 0x81, 3, 16, 0, 1, //
        7, 5, 0x82, 2, 64, 0, 0, //
        7, 5, 0x02, 2, 64, 0, 0, //
        9, 4, 1, 0, 2, 0xe0, 1, 1, 0, //
        7, 5, 0x83, 1, 0, 0, 1, //
        7, 5, 0x03, 1, 0, 0, 1,
    ];

    #[test]
    fn finds_the_hci_interface() {
        let e = find_endpoints(CFG).unwrap();
        assert_eq!(e.configuration_value, 1);
        assert_eq!(e.interface, 0);
        assert_eq!(e.interrupt_in, Endpoint { address: 0x81, max_packet: 16, interval: 1 });
        assert_eq!(e.bulk_in.address, 0x82);
        assert_eq!(e.bulk_out, Endpoint { address: 0x02, max_packet: 64, interval: 0 });
    }

    #[test]
    fn an_interface_missing_an_endpoint_is_not_a_match() {
        // Cut interface 0's bulk OUT (bytes 32..39); interface 1 has none either.
        let mut v = [0u8; 62];
        v[..32].copy_from_slice(&CFG[..32]);
        v[32..55].copy_from_slice(&CFG[39..]);
        assert_eq!(find_endpoints(&v[..55]), None);
    }

    #[test]
    fn a_non_bluetooth_device_is_ignored() {
        let mut v = [0u8; 62];
        v.copy_from_slice(CFG);
        v[9 + 5] = 0x08; // interface 0 becomes mass storage
        v[39 + 5] = 0x08;
        assert_eq!(find_endpoints(&v), None);
    }

    #[test]
    fn setup_packet_targets_the_interface() {
        assert_eq!(command_setup(0, 3), [0x20, 0, 0, 0, 0, 0, 3, 0]);
        assert_eq!(command_setup(2, 0x103), [0x20, 0, 0, 0, 2, 0, 3, 1]);
    }
}
