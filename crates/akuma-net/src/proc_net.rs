//! Live snapshots for the shared proc byte format. No neighbor-cache shadow.
use core::fmt::{self, Write};
use akuma_syscalls_net::proc_net::{self, DhcpState};

pub fn render(path: &str, w: &mut impl Write) -> fmt::Result {
    #[cfg(feature = "smoltcp")]
    let (address, prefix, router, mut dhcp) = crate::smoltcp_net::with_network(|n| {
        let (address, prefix) = n.iface.ip_addrs().iter().find_map(|cidr| {
            let smoltcp::wire::IpCidr::Ipv4(v4) = cidr;
            (v4.address().octets()[0] != 127).then_some((v4.address().octets(), v4.prefix_len()))
        }).unwrap_or(([0; 4], 0));
        let router = n.iface.routes().get_default_ipv4_route().map(|r| { let smoltcp::wire::IpAddress::Ipv4(a) = r.via_router; a.octets() });
        (address, prefix, router, n.dhcp_state)
    }).unwrap_or_else(|| ([0; 4], 0, None, DhcpState::default()));
    #[cfg(not(feature = "smoltcp"))]
    let (address, prefix, router, dhcp) = ([0; 4], 0, None, DhcpState::default());
    #[cfg(feature = "smoltcp")]
    {
        let d = crate::smoltcp_net::dhcp_diagnostics();
        dhcp.enabled = crate::smoltcp_net::is_dhcp_enabled();
        dhcp.starts = d.starts; dhcp.leases = d.leases;
        dhcp.deconfigurations = d.deconfigurations; dhcp.last_event_us = d.last_event_us;
    }
    #[cfg(feature = "smoltcp")]
    let iface = crate::smoltcp_net::interface_name();
    #[cfg(not(feature = "smoltcp"))]
    let iface = "eth0";
    match path {
        "net/route" => proc_net::write_route_named(w, iface, address, prefix, router),
        // smoltcp 0.14 keeps the cache private and provides no iterator.
        "net/arp" => proc_net::write_arp_header(w),
        "net/dhcp" => proc_net::write_dhcp(w, &dhcp),
        _ => Err(fmt::Error),
    }
}
