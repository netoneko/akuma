//! Bringing the interface up: probe, configure, seed the socket set.

use super::*;
use akuma_net_nic::ExternalDevice;

// Initialization
// ============================================================================

/// Probe for virtio-net and bring the stack up on it (plus loopback).
///
/// The VMM path: every VMM target announces a virtio-net transport, and a
/// kernel that runs under one expects a NIC — so a missing device is an error
/// here, not a silent downgrade. The bare-metal amd64 target, which has no
/// virtio-net, uses [`init_loopback_only`] / [`init_with_external`] instead.
#[allow(clippy::cast_possible_wrap)]
pub fn init(enable_dhcp: bool) -> Result<(), &'static str> {
    crate::safe_print!(64, "[SmolNet] Initializing network stack...\n");

    let dev = probe_virtio()?;
    let device = ExternalDevice::Virtio(VirtioSmoltcpDevice::new(Nic::new(dev)));
    build(enable_dhcp, device, Some(StaticIpv4::QEMU_USER))
}

// Keep probe scratch space separate from the full ExternalDevice.
#[inline(never)]
fn probe_virtio() -> Result<NetRaw, &'static str> {
    let (i, transport) =
        akuma_virtio::probe::probe(akuma_virtio::device_id::NET).ok_or("No virtio-net device found")?;
    crate::safe_print!(64, "[SmolNet] Found virtio-net at slot {i}\n");
    let dev = NetRaw::new(transport).map_err(|_| "No virtio-net device found")?;
    // Record the slot and its MMIO base for the IRQ handler before the
    // device is moved into `NETWORK` — afterwards it is only reachable
    // under the lock, which IRQ context must not take.
    akuma_net_nic::irq::bind(i as u32, dev.transport().interrupt_ack());
    Ok(dev)
}

/// Bring the stack up with **no wire** — loopback only.
///
/// For a kernel with no NIC: the amd64 bare-metal target before its Realtek
/// driver is wired. `socket(AF_INET)` works, `127.0.0.1` is reachable, and
/// `ifconfig` sees `lo` plus an unaddressed `eth0`. DHCP is off (nothing to
/// run it on) and no static IPv4 address is configured, so
/// `interface_snapshot()` reports `0.0.0.0` for `eth0` rather than the
/// fallback address a real interface would carry.
pub fn init_loopback_only() -> Result<(), &'static str> {
    crate::safe_print!(48, "[SmolNet] Initializing (loopback only, no NIC)\n");
    build(false, ExternalDevice::Absent, None)
}

/// Bring the stack up on a caller-supplied external device (plus loopback).
///
/// The seam for a NIC this crate cannot probe for itself — the amd64 Realtek,
/// built by `akuma-net-nic`'s `rtl8169` module from a mapped BAR.
///
/// `static_v4` is the address/route/resolver to configure, and is **not**
/// [`StaticIpv4::QEMU_USER`] for this caller: a machine on a real LAN needs a
/// real address there, not the user-mode-networking literal every VMM target
/// shares. `None` configures no IPv4 address at all (loopback only).
#[allow(clippy::cast_possible_wrap)]
pub fn init_with_external(
    enable_dhcp: bool,
    device: ExternalDevice,
    static_v4: Option<StaticIpv4>,
) -> Result<(), &'static str> {
    build(enable_dhcp, device, static_v4)
}

/// The shared part: seed the interface, addresses, routes and socket set from
/// an already-chosen device, and install it as `NETWORK`.
#[allow(clippy::cast_possible_wrap)]
fn build(
    enable_dhcp: bool,
    external: ExternalDevice,
    static_v4: Option<StaticIpv4>,
) -> Result<(), &'static str> {
    // AArch64 keeps its existing eth0 output. Only amd64 uses a queued Wi-Fi NIC.
    super::iface::set_wireless_interface(&external);
    DHCP_ENABLED.store(enable_dhcp, Ordering::Relaxed);

    // Publish it before anything reads it: `poll()`'s DHCP-deconfigure fallback
    // and `interface_snapshot`'s lock-failure answer both come from here, and
    // neither has a caller to take it from. A loopback-only bring-up installs
    // nothing, so those two keep the default.
    if let Some(cfg) = static_v4 {
        set_static_ipv4(cfg);
    }

    let mut device = LoopbackAwareDevice::new(external);
    let mac = device.mac_address();
    crate::safe_print!(
        96,
        "[SmolNet] MAC: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );

    let timestamp = Instant::from_micros((runtime().uptime_us)() as i64);

    let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    // smoltcp derives TCP initial sequence numbers and its own local ports from
    // this. It was the uptime, which an off-path attacker can estimate; it is now
    // eight bytes of the kernel's entropy, with the uptime mixed in so a runtime
    // whose `rng_fill` wrote nothing still differs between boots.
    let mut seed = [0u8; 8];
    (runtime().rng_fill)(&mut seed);
    config.random_seed = u64::from_le_bytes(seed) ^ (runtime().uptime_us)();
    // Ephemeral ports still count up (a counter cannot hand out a port twice),
    // but from a start nobody outside can know, so the first DNS query after
    // boot no longer leaves from 49152.
    let mut start = [0u8; 2];
    (runtime().rng_fill)(&mut start);
    crate::socket::seed_ephemeral_port(u16::from_le_bytes(start));

    let mut iface = Interface::new(config, &mut device, timestamp);

    // `push` fails only if smoltcp's fixed address list is full, and
    // `add_default_ipv4_route` only if its route table is. Neither can happen on
    // a freshly built interface — but `unwrap()` here would take the whole kernel
    // down for a misconfiguration, on a path that has a perfectly good degraded
    // mode (no static fallback address; DHCP still runs). Log and continue.
    iface.update_ip_addrs(|ip_addrs| {
        if let Some(cfg) = static_v4 {
            let [a, b, c, d] = cfg.addr;
            if ip_addrs.push(IpCidr::new(IpAddress::v4(a, b, c, d), cfg.prefix_len)).is_err() {
                crate::safe_print!(80, "[SmolNet] could not add static IPv4 address: list full\n");
            }
        }
        if ip_addrs.push(IpCidr::new(IpAddress::v4(127, 0, 0, 1), 8)).is_err() {
            crate::safe_print!(80, "[SmolNet] could not add loopback address: list full\n");
        }
    });
    if let Some(cfg) = static_v4 {
        let [a, b, c, d] = cfg.gateway;
        crate::safe_print!(
            80,
            "[SmolNet] static IPv4 {}.{}.{}.{}/{} gw {a}.{b}.{c}.{d}\n",
            cfg.addr[0], cfg.addr[1], cfg.addr[2], cfg.addr[3], cfg.prefix_len
        );
        if iface
            .routes_mut()
            .add_default_ipv4_route(smoltcp::wire::Ipv4Address::new(a, b, c, d))
            .is_err()
        {
            crate::safe_print!(80, "[SmolNet] could not add default IPv4 route: table full\n");
        }
    }

    // `None` means `init` ran twice, which the kernel's boot path does not do.
    // Refusing beats handing out a second `&mut` to the same table.
    let storage = SOCKET_STORAGE
        .take()
        .ok_or("smoltcp_net::init called twice — socket storage already claimed")?;
    let mut sockets = SocketSet::new(&mut storage[..]);

    let dhcp_handle = if enable_dhcp {
        crate::safe_print!(32, "[SmolNet] DHCP enabled\n");
        DHCP_STARTS.fetch_add(1, Ordering::Relaxed);
        let mut dhcp_socket = dhcpv4::Socket::new();
        if let Some(buffer) = DHCP_PACKET.take() { dhcp_socket.set_receive_packet_buffer(buffer); }
        SOCKETS_LIVE.fetch_add(1, Ordering::Relaxed);
        Some(sockets.add(dhcp_socket))
    } else {
        None
    };

    *NETWORK.lock() = Some(NetworkState {
        dhcp_state: akuma_syscalls_net::proc_net::DhcpState::default(),
        iface,
        sockets,
        device,
        dhcp_handle,
        pending_removal: Vec::new(),
        connecting: Vec::new(),
        seen_link_gen: None,
    });

    NETWORK_READY.store(true, Ordering::Release);
    crate::safe_print!(64, "[SmolNet] Initialized successfully\n");
    Ok(())
}
