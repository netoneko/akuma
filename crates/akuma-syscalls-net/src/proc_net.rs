//! Allocation-free proc network byte formats, shared by both kernel families.
use core::fmt::{self, Write};

#[derive(Clone, Copy, Default, Debug)]
pub struct DhcpState {
    pub enabled: bool,
    pub configured: bool,
    pub address: [u8; 4],
    pub prefix: u8,
    pub router: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; 3],
    pub server: Option<[u8; 4]>,
    pub server_identifier: Option<[u8; 4]>,
    pub lease_seconds: Option<u32>,
    pub obtained_us: Option<u64>,
    pub starts: u64,
    pub leases: u64,
    pub deconfigurations: u64,
    pub last_event_us: u64,
}

fn ip(w: &mut impl Write, ip: [u8; 4]) -> fmt::Result { write!(w, "{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]) }
fn optional_ip(w: &mut impl Write, value: Option<[u8; 4]>) -> fmt::Result {
    match value { Some(value) => ip(w, value), None => w.write_str("none") }
}

pub fn write_route(w: &mut impl Write, address: [u8; 4], prefix: u8, router: Option<[u8; 4]>) -> fmt::Result {
    write_route_named(w, "eth0", address, prefix, router)
}

pub fn write_route_named(w: &mut impl Write, iface: &str, address: [u8; 4], prefix: u8, router: Option<[u8; 4]>) -> fmt::Result {
    w.write_str("Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n")?;
    if let Some(router) = router { writeln!(w, "{iface}\t00000000\t{:08X}\t0003\t0\t0\t0\t00000000\t0\t0\t0", u32::from_le_bytes(router))?; }
    if address != [0; 4] && prefix <= 32 {
        let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
        let subnet = u32::from_be_bytes(address) & mask;
        writeln!(w, "{iface}\t{:08X}\t00000000\t0001\t0\t0\t0\t{:08X}\t0\t0\t0", subnet.swap_bytes(), mask.swap_bytes())?;
    }
    Ok(())
}

pub fn write_arp_header(w: &mut impl Write) -> fmt::Result {
    w.write_str("IP address       HW type     Flags       HW address            Mask     Device\n")
}
pub fn write_arp_row(w: &mut impl Write, address: [u8; 4], mac: [u8; 6]) -> fmt::Result {
    ip(w, address)?;
    writeln!(w, "\t0x1\t0x2\t{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\t*\teth0", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5])
}

pub fn write_dhcp(w: &mut impl Write, s: &DhcpState) -> fmt::Result {
    w.write_str("# Akuma-specific DHCP state; no Linux equivalent\n")?;
    writeln!(w, "enabled={}\nstate={}", s.enabled, if s.configured { "configured" } else { "unconfigured" })?;
    w.write_str("address=")?;
    if s.configured { ip(w, s.address)?; writeln!(w, "/{}", s.prefix)?; } else { w.write_str("none\n")?; }
    w.write_str("router=")?; optional_ip(w, s.router)?;
    w.write_str("\ndns=")?;
    let mut separator = "";
    for addr in s.dns.iter().flatten() { w.write_str(separator)?; ip(w, *addr)?; separator = ","; }
    w.write_str("\nserver=")?; optional_ip(w, s.server)?;
    w.write_str("\nserver_identifier=")?; optional_ip(w, s.server_identifier)?;
    w.write_str("\nlease_seconds=")?;
    if let Some(value) = s.lease_seconds { write!(w, "{value}")?; } else { w.write_str("unknown")?; }
    w.write_str("\nobtained_uptime_us=")?;
    if let Some(value) = s.obtained_us { write!(w, "{value}")?; } else { w.write_str("none")?; }
    writeln!(w, "\nstarts={}\nleases={}\ndeconfigurations={}\nlast_event_us={}", s.starts, s.leases, s.deconfigurations, s.last_event_us)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;
    #[test]
    fn route_linux_hex_columns_and_prefix_edges() {
        let mut text = String::new();
        write_route(&mut text, [192,168,1,183], 24, Some([192,168,1,1])).unwrap();
        assert!(text.contains("eth0\t00000000\t0101A8C0\t0003"));
        assert!(text.contains("eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF"));
        assert_eq!(text.lines().count(), 3);
        for prefix in [0, 32, 33] { write_route(&mut String::new(), [1;4], prefix, None).unwrap(); }
        let mut empty = String::new(); write_route(&mut empty, [0;4], 0, None).unwrap();
        assert_eq!(empty.lines().count(), 1);
    }
    #[test]
    fn arp_linux_header_and_complete_ethernet_row() {
        let mut text = String::new();
        write_arp_header(&mut text).unwrap();
        write_arp_row(&mut text, [192,168,1,1], [0,1,2,3,254,255]).unwrap();
        assert_eq!(text.lines().nth(1), Some("192.168.1.1\t0x1\t0x2\t00:01:02:03:fe:ff\t*\teth0"));
    }
    #[test]
    fn dhcp_disabled_configured_and_unknown_lease() {
        let mut text = String::new();
        write_dhcp(&mut text, &DhcpState::default()).unwrap();
        assert!(text.starts_with("# Akuma-specific"));
        assert!(text.contains("enabled=false\nstate=unconfigured\naddress=none"));
        assert!(text.contains("lease_seconds=unknown\nobtained_uptime_us=none"));
        text.clear();
        write_dhcp(&mut text, &DhcpState { enabled:true, configured:true, address:[192,168,1,183], prefix:24, router:Some([192,168,1,1]), dns:[Some([1;4]),Some([8;4]),None], server:Some([192,168,1,1]), lease_seconds:Some(3600), obtained_us:Some(100), starts:2, leases:1, deconfigurations:1, last_event_us:100, ..DhcpState::default() }).unwrap();
        for part in ["address=192.168.1.183/24", "dns=1.1.1.1,8.8.8.8", "lease_seconds=3600", "obtained_uptime_us=100", "starts=2\nleases=1\ndeconfigurations=1\nlast_event_us=100"] { assert!(text.contains(part)); }
    }
}

#[cfg(test)]
mod named_tests {
    extern crate std;
    use super::*;
    #[test]
    fn named_wifi_routes_keep_the_same_numeric_columns() {
        let mut ethernet = std::string::String::new();
        let mut wifi = std::string::String::new();
        write_route(&mut ethernet, [192,168,1,183], 24, Some([192,168,1,1])).unwrap();
        write_route_named(&mut wifi, "wlan0", [192,168,1,183], 24, Some([192,168,1,1])).unwrap();
        assert_eq!(wifi, ethernet.replace("eth0", "wlan0"));
    }
}
