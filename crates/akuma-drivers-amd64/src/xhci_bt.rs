//! A USB Bluetooth controller on the xHCI: the HCI transport (Bluetooth Core
//! v5.4, Vol 4, Part B) over a third slot beside the disk's and the keyboard's.
//!
//! # Shape
//!
//! One device, four rings, all in `.bss` beside the others (`BT_*` in the
//! parent): EP0 for HCI commands (class request `0x20` to the HCI interface)
//! and vendor requests; interrupt IN for events; bulk IN and bulk OUT for ACL.
//! Interface 1's isochronous SCO pair is left at its zero-bandwidth alternate
//! setting: nothing here carries voice.
//!
//! Inbound, [`IN_TDS`] max-packet-sized TDs stay posted on each IN endpoint.
//! Each completion is one USB packet; `akuma-bt-hci`'s reassemblers rebuild
//! whole events and ACL packets from their own length fields, and the result
//! goes to [`RX`], the queue the socket reads. Completions are taken in the
//! parent's `next_event`, the one place events are consumed, exactly as the
//! keyboard's are.
//!
//! Outbound, a command is one control transfer and an ACL packet one bulk TD,
//! each waited for before the write returns.
//!
//! # Vendor bring-up
//!
//! A MediaTek controller (`0e8d:*`, and the MT7925 on yoga7, `0489:e111`)
//! runs `akuma-bt-mtk`'s setup over EP0 before anything else: chip id,
//! firmware download, function on. Then, for every controller, the kernel
//! issues `HCI_Reset`, `Read_Local_Version` and `Read_BD_ADDR` itself and
//! prints the answers — the M1 evidence, and a cheap proof the event path
//! works before a user is let near it.
//!
//! # Polled
//!
//! As the rest of this driver: no interrupts. The socket's `read`, its
//! readiness check and a blocked reader's tick each drain the event ring
//! ([`poll`]), under `try_lock` so a disk transfer in progress is not waited
//! for.

use super::*;
use akuma_bt_hci::h4;
use akuma_bt_hci::queue::PacketQueue;
use akuma_bt_hci::reassembly::{Kind, Reassembler};
use akuma_bt_hci::usb::{self as btusb, Endpoints};
use akuma_irq_lock::IrqSpinlock;

/// TDs kept posted on each IN endpoint. The rings hold `XFER_TRBS - 1`.
pub(super) const IN_TDS: usize = 8;
/// Bytes per interrupt-IN TD buffer (the endpoint's packet size is at most this).
pub(super) const INT_SLOT: usize = 64;
/// Bytes per bulk-IN TD buffer: a high-speed bulk packet.
pub(super) const BULK_SLOT: usize = 512;
/// The largest ACL packet a write may carry: a 1021-byte payload and its header.
pub const MAX_ACL: usize = 4 + 1021;
/// Bytes of the bulk-OUT buffer.
pub(super) const OUT_LEN: usize = 1088;

/// A Bluetooth controller's waits: a command answered within a second is
/// normal, and firmware steps are bounded by `akuma-bt-mtk`'s own poll count.
const BT_BUDGET_MS: u64 = 2_000;
/// Transfer errors on an IN endpoint before it is left dead.
const MAX_RECOVERIES: u8 = 8;
/// Packets logged to `dmesg` (`[bt] <- ..`) before going quiet.
const LOG_CAP: u32 = 32;

/// What the socket reads, and the reassembly that fills it. A static, not a
/// field: 32 KiB must not be built on a 32 KiB kernel stack.
struct Rx {
    queue: PacketQueue<32768>,
    events: Reassembler<{ h4::MAX_EVENT }>,
    acl: Reassembler<MAX_ACL>,
}

static RX: IrqSpinlock<Rx> = IrqSpinlock::new(Rx {
    queue: PacketQueue::new(),
    events: Reassembler::new(Kind::Event),
    acl: Reassembler::new(Kind::Acl),
});

/// Set once the controller finished bring-up: `bind` may have it.
static UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// One IN endpoint's posted TDs.
pub(super) struct InEp {
    pub(super) dci: u8,
    ring: ProducerRing,
    /// Bytes requested per TD: the endpoint's max packet size.
    len: u32,
    /// Which buffer slot the TD at each ring index points at.
    slot_of: [u8; XFER_TRBS],
    recoveries: u8,
}

/// The Bluetooth controller's per-device state, in [`Xhci::bt`].
pub(super) struct Bt {
    pub(super) slot: u8,
    vid: u16,
    pid: u16,
    eps: Endpoints,
    ep0: ProducerRing,
    pub(super) int: InEp,
    pub(super) bulk_in: InEp,
    out: ProducerRing,
    out_dci: u8,
    logged: u32,
}

impl Bt {
    /// Is a Transfer Event for (`slot`, `dci`) one of the IN endpoints'?
    pub(super) fn owns_in(&self, slot: u8, dci: u8) -> bool {
        slot == self.slot && dci != 0 && (dci == self.int.dci || dci == self.bulk_in.dci)
    }
}

fn buffer_phys(which: Ring, slot: usize) -> u64 {
    match which {
        Ring::BtInt => phys_of(BT_INT_BUF.addr_of(slot * INT_SLOT)),
        _ => phys_of(BT_BULK_IN_BUF.addr_of(slot * BULK_SLOT)),
    }
}

impl Xhci {
    fn bt_mut(&mut self) -> Result<&mut Bt, &'static str> {
        self.bt.as_mut().ok_or("no Bluetooth slot")
    }

    /// Wait for the Transfer Event of the TRB at `trb_phys` on (`slot`,
    /// `dci`). Returns `(completion code, residual)`.
    fn bt_wait(&mut self, slot: u8, dci: u8, trb_phys: u64, budget: u64) -> Result<(u8, u32), &'static str> {
        let start = tsc();
        loop {
            if let Some(Event::Transfer { completion_code, slot: s, endpoint_dci, residual, trb_pointer, .. }) =
                self.next_event()
                && s == slot
                && endpoint_dci == dci
                && trb_pointer == trb_phys
            {
                return Ok((completion_code, residual));
            }
            if tsc().wrapping_sub(start) > budget {
                return Err("Bluetooth transfer timeout");
            }
            spin_us(10);
        }
    }

    /// Abandon whatever is on (`slot`, `dci`): Stop or Reset Endpoint, then
    /// point its dequeue at the producer's enqueue. Best effort.
    fn bt_resync(&mut self, dci: u8, halted: bool) {
        let Some(bt) = self.bt.as_ref() else { return };
        let slot = bt.slot;
        let (ring, pr) = match dci {
            1 => (Ring::BtEp0, &bt.ep0),
            d if d == bt.out_dci => (Ring::BtBulkOut, &bt.out),
            d if d == bt.int.dci => (Ring::BtInt, &bt.int.ring),
            _ => (Ring::BtBulkIn, &bt.bulk_in.ring),
        };
        let dq = ring_phys(ring) + (pr.enqueue_index() as u64) * 16;
        let cycle = pr.cycle();
        let first = if halted { trb::reset_endpoint(slot, dci) } else { trb::stop_endpoint(slot, dci) };
        let _ = self.command(first, "bt stop/reset endpoint");
        let _ = self.command(trb::set_tr_dequeue_pointer(slot, dci, dq, cycle), "bt set tr dequeue");
    }

    /// One control transfer on the Bluetooth device's EP0, `setup` as the
    /// 8-byte packet. OUT data is taken from `data`, IN data is copied into it.
    /// Returns the bytes the data stage moved.
    fn bt_control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, &'static str> {
        let w_length = u16::from_le_bytes([setup[6], setup[7]]);
        let len = usize::from(w_length);
        if len > BT_CTRL.len() || len > data.len() {
            return Err("control transfer too long");
        }
        let dir = if len == 0 {
            ControlDir::NoData
        } else if setup[0] & 0x80 != 0 {
            ControlDir::In
        } else {
            ControlDir::Out
        };
        if matches!(dir, ControlDir::Out) {
            for (i, b) in data[..len].iter().enumerate() {
                BT_CTRL.set(i, *b);
            }
        }
        let pkt = trb::setup_packet(
            setup[0],
            setup[1],
            u16::from_le_bytes([setup[2], setup[3]]),
            u16::from_le_bytes([setup[4], setup[5]]),
            w_length,
        );
        let mut td: [[u32; 4]; 3] = [[0; 4]; 3];
        let mut n = 0;
        td[n] = trb::setup_stage(pkt, dir);
        n += 1;
        let data_at = n;
        if len != 0 {
            td[n] = trb::data_stage_measured(phys_of(BT_CTRL.addr()), u32::from(w_length), dir);
            n += 1;
        }
        td[n] = trb::status_stage(dir, true);
        n += 1;

        let base = ring_phys(Ring::BtEp0);
        let mut phys = [0u64; 3];
        let slot = {
            let bt = self.bt_mut()?;
            for (i, &t) in td[..n].iter().enumerate() {
                let e = bt.ep0.enqueue(t, base);
                phys[i] = e.trb_phys;
                ring_set(Ring::BtEp0, e.index, e.trb);
                if let Some(link) = e.link {
                    ring_set(Ring::BtEp0, XFER_TRBS - 1, link);
                }
            }
            bt.slot
        };
        compiler_fence(Ordering::SeqCst);
        w32(self.db, regs::db::doorbell(usize::from(slot)), regs::db::endpoint_target(1));

        let budget = ticks_ms(BT_BUDGET_MS);
        let moved = if len == 0 {
            0
        } else {
            let (code, residual) = match self.bt_wait(slot, 1, phys[data_at], budget) {
                Ok(r) => r,
                Err(e) => {
                    self.bt_resync(1, false);
                    return Err(e);
                }
            };
            if code != cc::SUCCESS && code != cc::SHORT_PACKET {
                // A stalled EP0 is halted in the endpoint context until reset.
                self.bt_resync(1, true);
                return Err("Bluetooth control data stage failed");
            }
            len.saturating_sub(residual as usize)
        };
        let (code, _) = match self.bt_wait(slot, 1, phys[n - 1], budget) {
            Ok(r) => r,
            Err(e) => {
                self.bt_resync(1, false);
                return Err(e);
            }
        };
        if code != cc::SUCCESS {
            self.bt_resync(1, true);
            return Err("Bluetooth control transfer failed");
        }
        if matches!(dir, ControlDir::In) {
            for (i, b) in data[..moved].iter_mut().enumerate() {
                *b = BT_CTRL.get(i);
            }
        }
        Ok(moved)
    }

    /// Send one HCI command packet (no type byte).
    fn bt_command(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        let iface = self.bt_mut()?.eps.interface;
        let len = u16::try_from(packet.len()).map_err(|_| "command too long")?;
        let mut buf = [0u8; h4::MAX_COMMAND];
        let dst = buf.get_mut(..packet.len()).ok_or("command too long")?;
        dst.copy_from_slice(packet);
        self.bt_control(btusb::command_setup(iface, len), dst).map(|_| ())
    }

    /// Send one ACL packet (no type byte) and wait for the controller to take it.
    fn bt_acl(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        if packet.len() > OUT_LEN {
            return Err("ACL packet too long");
        }
        for (i, b) in packet.iter().enumerate() {
            BT_BULK_OUT_BUF.set(i, *b);
        }
        let (count, trbs) = trb::data_trbs(phys_of(BT_BULK_OUT_BUF.addr()), packet.len() as u32);
        let base = ring_phys(Ring::BtBulkOut);
        let (slot, dci, last) = {
            let bt = self.bt_mut()?;
            let mut last = 0;
            for &t in &trbs[..count] {
                let e = bt.out.enqueue(t, base);
                last = e.trb_phys;
                ring_set(Ring::BtBulkOut, e.index, e.trb);
                if let Some(link) = e.link {
                    ring_set(Ring::BtBulkOut, XFER_TRBS - 1, link);
                }
            }
            (bt.slot, bt.out_dci, last)
        };
        compiler_fence(Ordering::SeqCst);
        w32(self.db, regs::db::doorbell(usize::from(slot)), regs::db::endpoint_target(dci));
        match self.bt_wait(slot, dci, last, ticks_ms(BT_BUDGET_MS)) {
            Ok((code, _)) if code == cc::SUCCESS => Ok(()),
            Ok(_) => {
                self.bt_resync(dci, true);
                Err("Bluetooth bulk OUT failed")
            }
            Err(e) => {
                self.bt_resync(dci, false);
                Err(e)
            }
        }
    }

    /// Post one TD on an IN endpoint, into buffer `buf_slot`.
    fn bt_post(&mut self, which: Ring, buf_slot: u8) {
        let base = ring_phys(which);
        let Some(bt) = self.bt.as_mut() else { return };
        let ep = if matches!(which, Ring::BtInt) { &mut bt.int } else { &mut bt.bulk_in };
        if ep.dci == 0 {
            return;
        }
        let t = trb::normal(buffer_phys(which, usize::from(buf_slot)), ep.len, true);
        let e = ep.ring.enqueue(t, base);
        ep.slot_of[e.index] = buf_slot;
        ring_set(which, e.index, e.trb);
        if let Some(link) = e.link {
            ring_set(which, XFER_TRBS - 1, link);
        }
        let (slot, dci) = (bt.slot, ep.dci);
        compiler_fence(Ordering::SeqCst);
        w32(self.db, regs::db::doorbell(usize::from(slot)), regs::db::endpoint_target(dci));
    }

    /// Post a fresh set of TDs on both IN endpoints.
    fn bt_post_all(&mut self) {
        for which in [Ring::BtInt, Ring::BtBulkIn] {
            for s in 0..IN_TDS as u8 {
                self.bt_post(which, s);
            }
        }
    }

    /// A completion on one of the IN endpoints, from [`Xhci::next_event`].
    pub(super) fn bt_in_event(&mut self, dci: u8, code: u8, residual: u32, trb_pointer: u64) {
        let Some(bt) = self.bt.as_mut() else { return };
        let is_int = dci == bt.int.dci;
        let which = if is_int { Ring::BtInt } else { Ring::BtBulkIn };
        let ep = if is_int { &mut bt.int } else { &mut bt.bulk_in };
        let index = ((trb_pointer.wrapping_sub(ring_phys(which))) / 16) as usize;
        let buf_slot = ep.slot_of.get(index).copied().unwrap_or(0);

        if code == cc::SUCCESS || code == cc::SHORT_PACKET {
            let got = ep.len.saturating_sub(residual) as usize;
            let short = got < ep.len as usize;
            let mut chunk = [0u8; BULK_SLOT];
            let at = usize::from(buf_slot) * if is_int { INT_SLOT } else { BULK_SLOT };
            for (i, b) in chunk[..got].iter_mut().enumerate() {
                *b = if is_int { BT_INT_BUF.get(at + i) } else { BT_BULK_IN_BUF.get(at + i) };
            }
            let kind = if is_int { Kind::Event } else { Kind::Acl };
            let log = bt.logged < LOG_CAP;
            let mut emitted = 0u32;
            {
                let mut rx = RX.lock();
                let Rx { queue, events, acl } = &mut *rx;
                let r = |p: &[u8]| {
                    if log && emitted < 2 {
                        serial::puts("  [bt] <- ");
                        serial::put_hexn(u64::from(kind.h4_type()), 2);
                        for b in p.iter().take(12) {
                            serial::puts(" ");
                            serial::put_hexn(u64::from(*b), 2);
                        }
                        serial::puts(if p.len() > 12 { " ..\n" } else { "\n" });
                    }
                    emitted += 1;
                    queue.push(kind.h4_type(), p);
                };
                if is_int { events.feed(&chunk[..got], short, r) } else { acl.feed(&chunk[..got], short, r) }
            }
            bt.logged = bt.logged.saturating_add(emitted);
            self.bt_post(which, buf_slot);
            return;
        }

        puthex("  [bt] IN endpoint cc=", u32::from(code));
        let ep = if is_int { &mut bt.int } else { &mut bt.bulk_in };
        if ep.recoveries >= MAX_RECOVERIES {
            serial::puts("  [bt] giving up on the endpoint\n");
            return;
        }
        ep.recoveries += 1;
        {
            let mut rx = RX.lock();
            if is_int { rx.events.reset() } else { rx.acl.reset() }
        }
        // Everything posted is abandoned; post a fresh set.
        self.bt_resync(dci, code == cc::STALL_ERROR);
        for s in 0..IN_TDS as u8 {
            self.bt_post(which, s);
        }
    }

    /// Issue `opcode` with `params` and wait for its Command Complete, taking
    /// the controller's events off [`RX`] (which no user holds yet). Returns
    /// the return parameters, status first, copied into `out`.
    fn bt_sync(&mut self, opcode: u16, params: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
        let mut cmd = [0u8; h4::MAX_COMMAND];
        let n = h4::command(opcode, params, &mut cmd).ok_or("command too long")?;
        self.bt_command(&cmd[..n])?;
        let start = tsc();
        let mut pkt = [0u8; akuma_bt_hci::queue::MAX_RECORD];
        loop {
            while self.next_event().is_some() {}
            while let Some(len) = RX.lock().queue.pop_into(&mut pkt) {
                if pkt[0] == h4::EVENT
                    && let Some(ret) = h4::command_complete_for(&pkt[1..len], opcode)
                {
                    let k = ret.len().min(out.len());
                    out[..k].copy_from_slice(&ret[..k]);
                    return Ok(k);
                }
            }
            if tsc().wrapping_sub(start) > ticks_ms(BT_BUDGET_MS) {
                return Err("no Command Complete");
            }
            spin_us(100);
        }
    }
}

/// `akuma-bt-mtk`'s view of EP0.
struct MtkBus<'a>(&'a mut Xhci);

impl akuma_bt_mtk::Bus for MtkBus<'_> {
    type Error = &'static str;

    fn control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, Self::Error> {
        self.0.bt_control(setup, data)
    }

    fn delay_us(&mut self, us: u32) {
        // Keep the event ring drained across long waits: the controller may
        // post events (a vendor one, a Command Status) nobody is waiting for.
        let mut left = u64::from(us);
        while left > 0 {
            let step = left.min(1_000);
            spin_us(step);
            left -= step;
            while self.0.next_event().is_some() {}
        }
    }
}

/// A firmware file, read in place through the VFS.
struct FwFile {
    path: alloc::string::String,
    len: usize,
}

impl FwFile {
    fn open(name: &str) -> Option<Self> {
        use akuma_kernel_amd64::drivers::services::fs;
        const DIR: &str = "/lib/firmware/";
        let mut full = alloc::string::String::new();
        full.try_reserve(DIR.len() + name.len()).ok()?;
        full.push_str(DIR);
        full.push_str(name);
        let path = fs::resolve_symlinks(&full);
        let len = usize::try_from(fs::metadata(&path).ok()?.size).ok()?;
        Some(Self { path, len })
    }
}

impl akuma_bt_mtk::Firmware for FwFile {
    fn len(&self) -> usize {
        self.len
    }

    fn read_at(&mut self, offset: usize, buf: &mut [u8]) -> bool {
        use akuma_kernel_amd64::drivers::services::fs;
        let mut done = 0;
        while done < buf.len() {
            match fs::read_at(&self.path, offset + done, &mut buf[done..]) {
                Ok(0) | Err(_) => return false,
                Ok(n) => done += n,
            }
        }
        true
    }
}

/// Is this a MediaTek controller that needs `akuma-bt-mtk`'s setup?
const fn is_mediatek(vid: u16, pid: u16) -> bool {
    vid == 0x0e8d || (vid == 0x0489 && pid == 0xe111)
}

fn say(what: &str) {
    serial::puts("  [bt] ");
    serial::puts(what);
    serial::puts("\n");
}

/// Enumerate the device on `port` and, if it is a Bluetooth controller,
/// configure its HCI interface. Leaves `x.bt` set on success.
fn try_port(x: &mut Xhci, port: u8) -> Result<(), &'static str> {
    reset_port(x.op, port, x.protocols.is_superspeed(port))?;
    spin_us(20_000);
    let psc = PortSc(r32(x.op, op::portsc(port)));
    let speed = Speed::from_field(psc.speed_field()).ok_or("unknown port speed")?;
    let mut ep0_mps: u16 = match speed {
        Speed::High => 64,
        Speed::Super => 512,
        _ => 8,
    };
    let slot_type = x.protocols.slot_type(port);
    let (code, slot) = x.command(trb::enable_slot(slot_type), "bt enable slot")?;
    if code != cc::SUCCESS || slot == 0 || u32::from(slot) >= 64 {
        return Err("Enable Slot failed");
    }
    for r in [Ring::BtEp0, Ring::BtInt, Ring::BtBulkIn, Ring::BtBulkOut] {
        ring_clear(r);
        ring_set(r, XFER_TRBS - 1, trb::link(ring_phys(r), true));
    }
    BT_DEV_CTX.view_mut().fill(0);
    DCBAA.set(usize::from(slot), phys_of(BT_DEV_CTX.addr()));
    let in_ep = || InEp { dci: 0, ring: ProducerRing::new(XFER_TRBS), len: 0, slot_of: [0; XFER_TRBS], recoveries: 0 };
    let zero = btusb::Endpoint { address: 0, max_packet: 0, interval: 0 };
    x.bt = Some(Bt {
        slot,
        vid: 0,
        pid: 0,
        eps: Endpoints { configuration_value: 0, interface: 0, interrupt_in: zero, bulk_in: zero, bulk_out: zero },
        ep0: ProducerRing::new(XFER_TRBS),
        int: in_ep(),
        bulk_in: in_ep(),
        out: ProducerRing::new(XFER_TRBS),
        out_dci: 0,
        logged: 0,
    });

    let ep0 = |mps: u16| EndpointConfig {
        ep_type: EpType::Control,
        max_packet_size: mps,
        max_burst: 0,
        tr_dequeue_phys: ring_phys(Ring::BtEp0),
        dequeue_cycle: true,
        average_trb_length: 8,
        interval: 0,
        max_esit_payload: 0,
    };
    let slot_cfg = |entries: u8| SlotConfig { route_string: 0, speed: speed as u8, root_hub_port: port, context_entries: entries };
    let input_phys = phys_of(INPUT_CTX.addr());
    write_input_context(x.context_bytes, context::add_flag(0) | context::add_flag(1), slot_cfg(1), &[(1, ep0(ep0_mps))], 0);
    let (code, _) = x.command(trb::address_device(input_phys, slot, false), "bt address device")?;
    if code != cc::SUCCESS {
        puthex("  [bt] Address Device cc=", u32::from(code));
        return Err("Address Device failed");
    }

    let mut buf = [0u8; 512];
    let n = x.bt_control([0x80, 6, 0, 1, 0, 0, 8, 0], &mut buf)?;
    if n < 8 {
        return Err("short device descriptor");
    }
    let real = u16::from(buf[7]);
    if speed == Speed::Full && real != 0 && real != ep0_mps {
        ep0_mps = real;
        write_input_context(x.context_bytes, context::add_flag(1), slot_cfg(1), &[(1, ep0(ep0_mps))], 0);
        let (code, _) = x.command(trb::evaluate_context(input_phys, slot), "bt evaluate context")?;
        if code != cc::SUCCESS {
            return Err("Evaluate Context failed");
        }
    }
    let n = x.bt_control([0x80, 6, 0, 1, 0, 0, 18, 0], &mut buf)?;
    let dd = descriptor::DeviceDescriptor::parse(&buf[..n]).ok_or("bad device descriptor")?;
    serial::puts("  [bt] port ");
    serial::put_dec(u64::from(port));
    serial::puts(" device ");
    serial::put_hexn(u64::from(dd.vendor), 4);
    serial::puts(":");
    serial::put_hexn(u64::from(dd.product), 4);
    serial::puts(" class ");
    serial::put_hexn(u64::from(dd.class), 2);
    serial::puts(" speed ");
    serial::put_dec(u64::from(psc.speed_field()));
    serial::puts("\n");

    x.bt_control([0x80, 6, 0, 2, 0, 0, 9, 0], &mut buf)?;
    let total = u16::from_le_bytes([buf[2], buf[3]]).clamp(9, 512);
    let t = total.to_le_bytes();
    let n = x.bt_control([0x80, 6, 0, 2, 0, 0, t[0], t[1]], &mut buf)?;
    let eps = btusb::find_endpoints(&buf[..n]).ok_or("no Bluetooth HCI interface")?;
    serial::puts("  [bt] HCI interface ");
    serial::put_dec(u64::from(eps.interface));
    serial::puts(" int 0x");
    serial::put_hexn(u64::from(eps.interrupt_in.address), 2);
    serial::puts("/");
    serial::put_dec(u64::from(eps.interrupt_in.max_packet));
    serial::puts(" bulk 0x");
    serial::put_hexn(u64::from(eps.bulk_in.address), 2);
    serial::puts("/0x");
    serial::put_hexn(u64::from(eps.bulk_out.address), 2);
    serial::puts(" mps ");
    serial::put_dec(u64::from(eps.bulk_in.max_packet));
    serial::puts("\n");
    if usize::from(eps.interrupt_in.max_packet) > INT_SLOT || usize::from(eps.bulk_in.max_packet) > BULK_SLOT {
        return Err("endpoint larger than its buffers");
    }

    x.bt_control([0x00, 9, eps.configuration_value, 0, 0, 0, 0, 0], &mut [])?;

    let int_dci = context::dci(eps.interrupt_in.address);
    let in_dci = context::dci(eps.bulk_in.address);
    let out_dci = context::dci(eps.bulk_out.address);
    let max_dci = int_dci.max(in_dci).max(out_dci);
    let bulk = |ty: EpType, mps: u16, ring: Ring| EndpointConfig {
        ep_type: ty,
        max_packet_size: mps,
        max_burst: 0,
        tr_dequeue_phys: ring_phys(ring),
        dequeue_cycle: true,
        average_trb_length: 512,
        interval: 0,
        max_esit_payload: 0,
    };
    let int_mps = eps.interrupt_in.max_packet;
    write_input_context(
        x.context_bytes,
        context::configure_endpoint_add_flags(&[int_dci, in_dci, out_dci]),
        slot_cfg(max_dci),
        &[
            (1, ep0(ep0_mps)),
            (
                int_dci,
                EndpointConfig {
                    ep_type: EpType::InterruptIn,
                    max_packet_size: int_mps,
                    max_burst: 0,
                    tr_dequeue_phys: ring_phys(Ring::BtInt),
                    dequeue_cycle: true,
                    average_trb_length: int_mps,
                    interval: akuma_xhci::interrupt_interval(speed, eps.interrupt_in.interval),
                    max_esit_payload: int_mps,
                },
            ),
            (in_dci, bulk(EpType::BulkIn, eps.bulk_in.max_packet, Ring::BtBulkIn)),
            (out_dci, bulk(EpType::BulkOut, eps.bulk_out.max_packet, Ring::BtBulkOut)),
        ],
        eps.configuration_value,
    );
    let (code, _) = x.command(trb::configure_endpoint(input_phys, slot, false), "bt configure endpoint")?;
    if code != cc::SUCCESS {
        puthex("  [bt] Configure Endpoint cc=", u32::from(code));
        return Err("Configure Endpoint failed");
    }

    let bt = x.bt_mut()?;
    bt.vid = dd.vendor;
    bt.pid = dd.product;
    bt.eps = eps;
    bt.int.dci = int_dci;
    bt.int.len = u32::from(int_mps);
    bt.bulk_in.dci = in_dci;
    bt.bulk_in.len = u32::from(eps.bulk_in.max_packet);
    bt.out_dci = out_dci;
    Ok(())
}

/// Give a half-built slot back.
fn release_slot(x: &mut Xhci) {
    if let Some(b) = x.bt.take() {
        let _ = x.command(trb::disable_slot(b.slot), "bt disable slot");
        DCBAA.set(usize::from(b.slot), 0);
    }
}

/// Find a Bluetooth controller on `x`'s ports (other than the disk's and the
/// keyboard's).
fn find_on(x: &mut Xhci) -> Result<(), &'static str> {
    let mut last = "no Bluetooth controller on this xHCI";
    let kbd_port = x.kbd.as_ref().map(|k| k.port);
    for p in 1..=x.max_ports {
        let psc = PortSc(r32(x.op, op::portsc(p)));
        if (x.slot != 0 && p == x.port) || Some(p) == kbd_port || !psc.connected() {
            continue;
        }
        match try_port(x, p) {
            Ok(()) => return Ok(()),
            Err(e) => {
                serial::puts("  [bt] port ");
                serial::put_dec(u64::from(p));
                serial::puts(": ");
                serial::puts(e);
                serial::puts("\n");
                last = e;
                release_slot(x);
            }
        }
    }
    Err(last)
}

/// Vendor setup, then the kernel's own `HCI_Reset` / version / address.
fn bring_up(x: &mut Xhci) -> Result<(), &'static str> {
    // Events from here on: a controller answers HCI on the interrupt endpoint.
    x.bt_post_all();
    let (vid, pid) = x.bt.as_ref().map(|b| (b.vid, b.pid)).ok_or("no Bluetooth slot")?;
    if is_mediatek(vid, pid) {
        say("MediaTek controller: vendor setup");
        let cfg = akuma_bt_mtk::setup::Config { hci_interface: x.bt_mut()?.eps.interface, ..Default::default() };
        let start = tsc();
        let r = akuma_bt_mtk::setup::setup(&mut MtkBus(x), &cfg, FwFile::open);
        match r {
            Ok(rep) => {
                serial::puts("  [bt] chip 0x");
                serial::put_hexn(u64::from(rep.chip.dev_id), 4);
                serial::puts(" fw_ver 0x");
                serial::put_hexn(u64::from(rep.chip.fw_version), 8);
                serial::puts(" build ");
                serial::puts(rep.header.datetime_str());
                serial::puts(" sections sent ");
                serial::put_dec(u64::from(rep.sections_sent));
                serial::puts(" skipped ");
                serial::put_dec(u64::from(rep.sections_skipped));
                serial::puts(" wmt ");
                serial::put_dec(u64::from(rep.wmt_commands));
                serial::puts(" in ");
                serial::put_dec(tsc().wrapping_sub(start) / (tsc_hz() / 1000).max(1));
                serial::puts(" ms\n");
            }
            Err(e) => {
                serial::puts("  [bt] MediaTek setup failed: ");
                serial::puts(mtk_error(&e));
                serial::puts("\n");
                return Err("MediaTek setup failed");
            }
        }
    }
    // Anything the vendor setup left queued is not a user's.
    RX.lock().queue.clear();

    let mut ret = [0u8; 16];
    let n = x.bt_sync(h4::opcode::RESET, &[], &mut ret)?;
    if n < 1 || ret[0] != 0 {
        puthex("  [bt] HCI_Reset status=", u32::from(ret[0]));
        return Err("HCI_Reset failed");
    }
    say("HCI_Reset ok");
    let n = x.bt_sync(h4::opcode::READ_LOCAL_VERSION, &[], &mut ret)?;
    if n >= 9 && ret[0] == 0 {
        serial::puts("  [bt] HCI version ");
        serial::put_dec(u64::from(ret[1]));
        serial::puts(" rev 0x");
        serial::put_hexn(u64::from(u16::from_le_bytes([ret[2], ret[3]])), 4);
        serial::puts(" LMP ");
        serial::put_dec(u64::from(ret[4]));
        serial::puts(" manufacturer 0x");
        serial::put_hexn(u64::from(u16::from_le_bytes([ret[5], ret[6]])), 4);
        serial::puts(" subver 0x");
        serial::put_hexn(u64::from(u16::from_le_bytes([ret[7], ret[8]])), 4);
        serial::puts("\n");
    }
    let n = x.bt_sync(h4::opcode::READ_BD_ADDR, &[], &mut ret)?;
    if n >= 7 && ret[0] == 0 {
        serial::puts("  [bt] BD_ADDR ");
        for (i, b) in ret[1..7].iter().rev().enumerate() {
            if i > 0 {
                serial::puts(":");
            }
            serial::put_hexn(u64::from(*b), 2);
        }
        serial::puts("\n");
    }
    RX.lock().queue.clear();
    Ok(())
}

fn mtk_error(e: &akuma_bt_mtk::Error<&'static str>) -> &'static str {
    use akuma_bt_mtk::Error;
    match e {
        Error::Bus(s) | Error::Firmware(s) => s,
        Error::WmtTimeout(_) => "no WMT event",
        Error::WmtWrongOp(..) => "WMT event for another operation",
        Error::WmtMalformed => "malformed WMT event",
        Error::PatchStatus(_) => "firmware refused a section",
        Error::ShortRead(_) => "short register read",
        Error::Unsupported(_) => "unsupported chip",
        Error::ResetTimeout => "subsystem reset timed out",
    }
}

/// `bt` on the command line: find a USB Bluetooth controller and bring it up.
///
/// On the controller already running (a USB root disk) it is one more slot.
/// Otherwise each xHCI controller is started in turn until one has a
/// Bluetooth controller on a port; the ones that do not are halted again.
pub fn init(cmdline: &str) {
    if !cmdline.split_ascii_whitespace().any(|t| t == "bt") {
        return;
    }
    say("looking for a USB Bluetooth controller");
    let mut g = lock_xhci();
    if let Some(x) = g.as_mut() {
        match find_on(x).and_then(|()| bring_up(x)) {
            Ok(()) => UP.store(true, Ordering::Release),
            Err(e) => {
                say(e);
                release_slot(x);
            }
        }
        return;
    }
    let mut chosen: Option<Xhci> = None;
    pci::for_each(|d| {
        if chosen.is_some() || d.header.class_code != 0x0c || d.header.subclass != 0x03 || d.header.prog_if != 0x30 {
            return;
        }
        let Ok(mut x) = start(d) else { return };
        match find_on(&mut x).and_then(|()| bring_up(&mut x)) {
            Ok(()) => chosen = Some(x),
            Err(e) => {
                say(e);
                release_slot(&mut x);
                halt_controller(x.op);
            }
        }
    });
    if let Some(x) = chosen {
        *g = Some(x);
        UP.store(true, Ordering::Release);
    }
}

/// Drain the event ring, without waiting; `try_lock`, as `keyboard_poll`.
fn poll() {
    let _irq = akuma_primitives::irq::IrqGuard::new();
    let Some(mut g) = XHCI.try_lock() else { return };
    let Some(x) = g.as_mut() else { return };
    for _ in 0..64 {
        if x.next_event().is_none() {
            break;
        }
    }
}

pub fn present(dev: u16) -> bool {
    dev == 0 && UP.load(Ordering::Acquire)
}

pub fn send(dev: u16, packet: &[u8]) -> Result<(), u64> {
    use akuma_kernel_amd64::drivers::services::errno;
    if !present(dev) {
        return Err(errno::ENODEV);
    }
    let r = {
        let mut g = lock_xhci();
        let x = g.as_mut().ok_or(errno::ENODEV)?;
        match h4::classify(packet, MAX_ACL) {
            Ok(h4::Outbound::Command { packet, .. }) => x.bt_command(packet),
            Ok(h4::Outbound::Acl(p)) => x.bt_acl(p),
            Err(_) => return Err(errno::EINVAL),
        }
    };
    r.map_err(|e| {
        say(e);
        errno::EIO
    })
}

pub fn recv(dev: u16, out: &mut [u8]) -> Option<usize> {
    if !present(dev) {
        return None;
    }
    if RX.lock().queue.is_empty() {
        poll();
    }
    RX.lock().queue.pop_into(out)
}

pub fn has_packet(dev: u16) -> bool {
    if !present(dev) {
        return false;
    }
    if RX.lock().queue.is_empty() {
        poll();
    }
    !RX.lock().queue.is_empty()
}

/// The user let go: drop what is queued and reset the controller, so the next
/// user starts from a known state.
pub fn release(dev: u16) {
    if !present(dev) {
        return;
    }
    RX.lock().queue.clear();
    let mut g = lock_xhci();
    if let Some(x) = g.as_mut() {
        let mut ret = [0u8; 4];
        if x.bt_sync(h4::opcode::RESET, &[], &mut ret).is_err() {
            say("reset after release failed");
        }
    }
    drop(g);
    RX.lock().queue.clear();
}
