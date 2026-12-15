//! Interface introspection — local IP and the `ifconfig` snapshot.

use super::*;

static WIRELESS_INTERFACE: AtomicBool = AtomicBool::new(false);

/// Chosen from the NIC passed to stack initialization, never radio presence.
pub(super) fn set_wireless_interface(device: &ExternalDevice) {
    WIRELESS_INTERFACE.store(is_wireless_interface(device), Ordering::Release);
}

fn is_wireless_interface(device: &ExternalDevice) -> bool {
    cfg!(target_arch = "x86_64") && matches!(device, ExternalDevice::Queued(_))
}

#[must_use]
pub fn interface_name() -> &'static str {
    if WIRELESS_INTERFACE.load(Ordering::Acquire) { "wlan0" } else { "eth0" }
}

pub(crate) const LOOPBACK_IP: [u8; 4] = [127, 0, 0, 1];

#[must_use]
pub fn get_local_ip() -> [u8; 4] {
    interface_snapshot().ip
}

/// The non-loopback interface's address/prefix, MAC, and MTU.
///
/// Everything a read-only `ifconfig`/`SIOCGIF*` needs
/// (`docs/reference/subsystems/networking.md`). The loopback address itself is
/// not reported here: it is a second address on this same interface
/// (`LoopbackAwareDevice`), not a distinct device, so the `ioctl` layer
/// synthesizes its own fixed `lo` entry rather than deriving one.
#[derive(Debug, Clone, Copy)]
pub struct IfaceInfo {
    pub ip: [u8; 4],
    pub prefix_len: u8,
    pub mac: [u8; 6],
    pub mtu: u16,
}

#[must_use]
pub fn interface_snapshot() -> IfaceInfo {
    with_network(|net| {
        // The first non-loopback IPv4 address, if any. `(0.0.0.0, 0)` when the
        // interface is up but unaddressed — a loopback-only kernel, or before
        // DHCP on a kernel that configures no static fallback. The configured
        // `static_ipv4()` is *not* used here: it is the "couldn't read the
        // stack at all" answer (the outer `unwrap_or_else`), not "no address
        // configured".
        let (ip, prefix_len) = net.iface.ip_addrs().iter()
            .find_map(|cidr| {
                let IpCidr::Ipv4(v4) = cidr;
                let octets = v4.address().octets();
                (octets != LOOPBACK_IP).then_some((octets, v4.prefix_len()))
            })
            .unwrap_or(([0, 0, 0, 0], 0));
        IfaceInfo {
            ip,
            prefix_len,
            mac: net.device.mac_address(),
            mtu: net.device.capabilities().max_transmission_unit as u16,
        }
    }).unwrap_or_else(|| {
        // Couldn't read the stack at all. The configured static address is the
        // honest answer — not a placeholder guess, and since 2026-09-05 not the
        // user-mode-networking literal either: a bare-metal kernel installs its
        // own (`StaticIpv4`), and reporting 10.0.2.15 on a 192.168.1.0/24 LAN
        // would be worse than reporting nothing.
        let cfg = static_ipv4();
        IfaceInfo { ip: cfg.addr, prefix_len: cfg.prefix_len, mac: [0; 6], mtu: 1500 }
    })
}

#[cfg(test)]
mod name_tests {
    use super::*;
    #[test]
    fn name_follows_the_selected_nic_and_preserves_aarch64() {
        static LINK: akuma_net_nic::queued::FrameQueues = akuma_net_nic::queued::FrameQueues::new();
        let wifi = ExternalDevice::Queued(akuma_net_nic::queued::QueuedDevice::new(&LINK));
        assert_eq!(is_wireless_interface(&wifi), cfg!(target_arch = "x86_64"));
        assert!(!is_wireless_interface(&ExternalDevice::Absent));
    }
}
