#!/bin/sh
# Wifi stage W0 on yoga7: a register- and command-level recording of Linux's
# mt7925e bringing up the MediaTek MT7925 (`14c3:7925`). Run as root on yoga7.
# docs/archive/AKUMA_WIFI_MT7925.md § 6; adapted from overlays/ryzen/w0-trace.sh.
#
#   sh w0-trace.sh --check    # preflight only: changes nothing
#   sh w0-trace.sh            # run A: mmiotrace of unbind/bind/up/down (load +
#                             # firmware download + start). Detaches, returns at once
#   JOIN=1 sh w0-trace.sh     # run B: no mmiotrace; mt76's reg_rr/reg_wr
#                             # tracepoints, while NetworkManager scans and joins
#
# Why two runs. mmiotrace sees every MMIO access, including mt76's ring
# registers, which `dma.c` touches with bare readl/writel (Q_READ/Q_WRITE) and
# so never pass through `mt76_mmio_rr/wr` or their tracepoints. But mmiotrace
# faults on every access and offlines all CPUs but one, and on ryzen that made
# every hardware scan time out. So run A takes the full picture of load and
# start, and run B the scan and the join at normal speed, with the MMIO
# accesses that go through the bus ops (everything but the ring indices).
#
# Both runs also record, in a trace instance of their own (`instances/akw0`,
# file `cmd.txt`), on the same clock:
#   mcu  every raw TX (`mt76_dma_tx_queue_skb_raw`): MCU commands with their
#        TXD and UNI header, and firmware-download chunks (first 512 bytes)
#   evt  every RX on an MCU queue (`mt7925_queue_rx_skb`, q != MAIN): 512 bytes
#   rxd  every RX on the data queue: the first 64 bytes only, the RX descriptor
#        and no further, so never a beacon's SSID
#   txm  management frames handed to TX (`mt76_dma_tx_queue_skb`, filtered on
#        frame control: assoc/reassoc/probe request, auth, action)
#   rxm  management frames reaching mac80211 (`ieee80211_rx_list`, filtered:
#        assoc/reassoc response, auth, action, disassoc, deauth; never beacons
#        or probe responses, which carry neighbours' network names)
#   key / keyr  entry and return of `mt7925_mcu_add_key`, for `redact`
#   irq, lp   mt76:dev_irq, mt792x:lp_event
# No data frame is captured, so no EAPOL frame is either.
#
# Changes on the box while it runs, each undone by the EXIT trap:
#   - NetworkManager leaves the card alone (runtime drop-in under /run). Wifi,
#     the box's only network, drops here: ssh is gone for ~1-2 minutes.
#   - run A: mmiotrace takes every CPU but one offline; `nop` brings them back.
#   - tracefs buffer sizes are raised, then restored.
#   - the card is unbound and rebound; fallback a module reload, then an NM
#     restart. The script never reboots.
#
# Output: /var/tmp/akuma-w0/<stamp>/ (root, 0700). It holds the card's MAC
# address (efuse readout) but no keys and no network names (`redact`).
set -u
OUT_ROOT=/var/tmp/akuma-w0
T=/sys/kernel/tracing
I=$T/instances/akw0
NM_DROPIN=/run/NetworkManager/conf.d/90-akuma-w0.conf
TRACE_KB=32768
PCI_ID=14c3:7925
EVENTS="mcu evt rxd txm rxm key keyr"

die() { echo "w0: $*" >&2; exit 1; }

find_dev() {
    for d in /sys/bus/pci/devices/*; do
        [ "$(cat $d/vendor 2>/dev/null):$(cat $d/device 2>/dev/null)" = "0x${PCI_ID%%:*}:0x${PCI_ID##*:}" ] && { echo $d; return; }
    done
}

preflight() {
    [ "$(id -u)" = 0 ] || die "run as root"
    DEV=$(find_dev); [ -n "$DEV" ] || die "no $PCI_ID on the PCI bus"
    BDF=${DEV##*/}
    [ -L $DEV/driver ] || die "$BDF has no driver bound"
    DRV=$(basename "$(readlink $DEV/driver)")
    IF=$(ls $DEV/net 2>/dev/null | head -n1); [ -n "$IF" ] || die "$BDF has no network interface"
    [ -d $T/events ] || mount -t tracefs nodev $T 2>/dev/null
    grep -qw mmiotrace $T/available_tracers || die "no mmiotrace in this kernel"
    [ "$(cat $T/current_tracer)" = nop ] || die "tracer '$(cat $T/current_tracer)' in use"
    [ -d $T/events/mt76/reg_wr ] || die "no mt76:reg_wr tracepoint"
    [ -d $I ] && die "$I exists: a previous run did not clean up"
    command -v nmcli >/dev/null || die "no nmcli"
    command -v python3 >/dev/null || die "no python3 (needed by redact)"
    echo "w0: $BDF driver=$DRV if=$IF cpus=$(nproc) JOIN=${JOIN:-0}"
}

if [ "${1:-}" = --check ]; then preflight; exit 0; fi
if [ "${1:-}" != --run ]; then
    preflight
    systemctl reset-failed akuma-w0 2>/dev/null
    systemd-run --unit=akuma-w0 --collect --property=Type=exec \
        --setenv=JOIN="${JOIN:-0}" /bin/sh "$(readlink -f "$0")" --run || die "systemd-run failed"
    echo "w0: running as unit akuma-w0; wifi drops now, back in ~1-2 min."
    echo "w0: then: journalctl -u akuma-w0; ls $OUT_ROOT"
    exit 0
fi

# ---- detached from here on ----
preflight
O=$OUT_ROOT/$(date +%Y%m%d-%H%M%S)-$([ "${JOIN:-0}" = 1 ] && echo join || echo load)
mkdir -p $O && chmod 700 $OUT_ROOT $O
exec >>$O/log 2>&1
log() { echo "$(date +%T.%N | cut -c1-12) $*"; }
mark() {
    echo "w0: $*" > $T/trace_marker 2>/dev/null
    [ -d $I ] && echo "w0: $*" > $I/trace_marker 2>/dev/null
    log "mark: $*"
}
[ -f $OUT_ROOT/buffer_size_kb.orig ] || sed 's/.*expanded: \([0-9]*\).*/\1/' $T/buffer_size_kb > $OUT_ROOT/buffer_size_kb.orig
OLD_KB=$(cat $OUT_ROOT/buffer_size_kb.orig)
PIPE_PID= CMD_PID= CLEANED=

# Before anything leaves this box:
#  - every `mcu` command issued inside `mt7925_mcu_add_key` (between a `key`
#    and its `keyr` on the same task) keeps its first 48 bytes (TXD + UNI
#    header: which command, how long) and has the rest zeroed. That is the
#    only path by which a key reaches the card.
#  - every saved network's SSID is zeroed wherever it occurs in a payload
#    (probe requests, the hw-scan command's SSID list, BSS info).
# A run whose redaction fails deletes the command dump rather than keep it.
redact() {
    NAMES=""
    for c in $(nmcli -t -f UUID,TYPE connection show | grep ':802-11-wireless$' | cut -d: -f1); do
        h=$(nmcli -t -f 802-11-wireless.ssid connection show "$c" 2>/dev/null | cut -d: -f2- | tr -d '\n' | od -An -tx1 | tr -d ' \n')
        [ -n "$h" ] && NAMES="$NAMES $h"
    done
    log "redact: $(echo $NAMES | wc -w) saved network names"
    if [ "${JOIN:-0}" = 1 ] && [ -z "$NAMES" ]; then rm -f "$1"; log "no names on a JOIN run: dump deleted"; return 1; fi
    python3 -I - "$1" $NAMES <<'PY' || { rm -f "$1"; log "redaction failed: dump deleted"; return 1; }
import re, sys
path, ssids = sys.argv[1], [bytes.fromhex(h) for h in sys.argv[2:] if len(h) >= 4]
inkey = {}                      # task-pid -> depth inside mt7925_mcu_add_key
out, keys, names, unmatched = [], 0, 0, 0
for line in open(path, errors="replace"):
    m = re.search(r"^\s*(\S+-\d+)\s.*?\b(mcu|evt|rxd|txm|rxm|keyr|key): ", line)
    if not m:
        out.append(line); continue
    task, ev = m.group(1), m.group(2)
    if ev == "key":
        inkey[task] = inkey.get(task, 0) + 1; out.append(line); continue
    if ev == "keyr":
        if inkey.get(task): inkey[task] -= 1
        else: unmatched += 1
        out.append(line); continue
    words = []
    for arr in re.findall(r"d\d=\{([^}]*)\}", line):
        words += [int(w, 16) for w in arr.split(",")]
    data = bytearray(b"".join(w.to_bytes(8, "little") for w in words))
    if ev == "mcu" and inkey.get(task):
        data[48:] = bytes(max(0, len(data) - 48)); keys += 1
    for ssid in ssids:
        i = data.find(ssid)
        while i >= 0:
            data[i:i + len(ssid)] = bytes(len(ssid)); names += 1
            i = data.find(ssid, i + 1)
    it = iter(range(0, len(data), 8))
    def sub(mm):
        n = len(mm.group(2).split(","))
        return mm.group(1) + "{" + ",".join(hex(int.from_bytes(data[next(it):][:8], "little")) for _ in range(n)) + "}"
    out.append(re.sub(r"(d\d=)\{([^}]*)\}", sub, line))
if any(inkey.values()) or unmatched:
    sys.exit(f"key/keyr unbalanced ({dict(inkey)}, {unmatched} unmatched)")
open(path, "w").writelines(out)
print(f"redacted {keys} key commands, {names} name occurrences")
PY
}

cleanup() {
    [ -n "$CLEANED" ] && return; CLEANED=1
    log "cleanup"
    echo 0 > $T/tracing_on 2>/dev/null
    echo 0 > $I/tracing_on 2>/dev/null
    sleep 2
    [ -n "$PIPE_PID" ] && { kill $PIPE_PID 2>/dev/null; wait $PIPE_PID 2>/dev/null; }
    i=0
    until echo nop > $T/current_tracer 2>/dev/null || [ $i -ge 20 ]; do sleep 1; i=$((i+1)); done
    for e in $EVENTS; do echo 0 > $I/events/akw0/$e/enable 2>/dev/null; done
    echo 0 > $I/events/enable 2>/dev/null
    sleep 1
    [ -n "$CMD_PID" ] && { kill $CMD_PID 2>/dev/null; wait $CMD_PID 2>/dev/null; }
    rmdir $I 2>/dev/null || log "could not remove $I"
    for e in $EVENTS; do echo "-:akw0/$e" >> $T/dynamic_events 2>/dev/null; done
    [ -f $O/cmd.txt ] && redact $O/cmd.txt && gzip -9 $O/cmd.txt
    echo 1 > $T/tracing_on 2>/dev/null
    echo "$OLD_KB" > $T/buffer_size_kb 2>/dev/null
    log "tracer=$(cat $T/current_tracer) buffer_size_kb=$(cat $T/buffer_size_kb) cpus=$(nproc)"
    if [ ! -L $DEV/driver ]; then
        log "card unbound; bind again"
        echo $BDF > /sys/bus/pci/drivers/$DRV/bind 2>/dev/null; sleep 8
    fi
    if [ ! -L $DEV/driver ]; then
        log "bind failed; reload $DRV"
        modprobe -r $DRV; sleep 2; modprobe $DRV; sleep 8
    fi
    rm -f $NM_DROPIN
    nmcli general reload conf
    i=0
    until nmcli -t -f DEVICE,STATE device | grep -q ':connected$' || [ $i -ge 90 ]; do sleep 1; i=$((i+1)); done
    if ! nmcli -t -f DEVICE,STATE device | grep -q ':connected$'; then
        log "no connection after 90 s; restart NetworkManager"
        systemctl restart NetworkManager
        i=0
        until nmcli -t -f DEVICE,STATE device | grep -q ':connected$' || [ $i -ge 90 ]; do sleep 1; i=$((i+1)); done
    fi
    log "network: $(nmcli -t -f DEVICE,STATE device | grep wl) driver=$(basename "$(readlink $DEV/driver 2>/dev/null)" 2>/dev/null)"
    [ -f $O/mmiotrace.txt ] && gzip -9 $O/mmiotrace.txt
    [ -f $O/reg.txt ] && gzip -9 $O/reg.txt
    dmesg > $O/dmesg-after.txt
    log "files: $(cd $O && ls | tr '\n' ' ')"
    log "done"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP

# 1. Identity, nothing disturbed yet.
log "start $BDF $DRV $IF JOIN=${JOIN:-0}"
{ uname -a; cat /proc/cmdline; for m in mt7925e mt7925_common mt792x_lib mt76_connac_lib mt76; do modinfo $m 2>/dev/null | grep -E '^(filename|version|srcversion|vermagic|firmware):'; done; } > $O/kernel.txt
lspci -vvv -nn -s $BDF > $O/lspci.txt 2>&1
lspci -xxxx -s $BDF > $O/pci-config.txt 2>&1
cat $DEV/resource > $O/resource.txt
dmesg > $O/dmesg-before.txt
sha256sum /lib/firmware/mediatek/mt7925/WIFI_* > $O/fw-files.txt 2>&1

# 2. NetworkManager lets go of the card: wifi drops here. By MAC, since the
# rebound card comes back as wlan0 and is renamed a moment later.
mkdir -p ${NM_DROPIN%/*}
printf '[keyfile]\nunmanaged-devices=mac:%s\n' "$(cat /sys/class/net/$IF/address)" > $NM_DROPIN
nmcli general reload conf
sleep 3
log "nm: $(nmcli -t -f DEVICE,STATE device | grep "^$IF:")"

# 3. The command probes, in their own instance (the mmiotrace tracer's pipe
# drops foreign events). The reader runs before anything is enabled.
A=""; for i in 0 1 2 3; do A="$A d$i=+$((i*128))(skb->data):x64[16]"; done
mkdir -p $I && echo 32768 > $I/buffer_size_kb || exit 1
{   echo "f:akw0/mcu mt76_dma_tx_queue_skb_raw hw=q->hw_idx len=skb->len$A" >> $T/dynamic_events &&
    echo "f:akw0/evt mt7925_queue_rx_skb q=q len=skb->len$A" >> $T/dynamic_events &&
    echo "f:akw0/rxd mt7925_queue_rx_skb q=q len=skb->len d0=+0(skb->data):x64[8]" >> $T/dynamic_events &&
    echo "f:akw0/txm mt76_dma_tx_queue_skb hw=q->hw_idx qid=qid len=skb->len fc=+0(skb->data):u8 d0=+0(skb->data):x64[40]" >> $T/dynamic_events &&
    echo "f:akw0/rxm ieee80211_rx_list len=skb->len fc=+0(skb->data):u8 d0=+0(skb->data):x64[64]" >> $T/dynamic_events &&
    echo "f:akw0/key mt7925_mcu_add_key cmd=cmd" >> $T/dynamic_events &&
    echo 'f:akw0/keyr mt7925_mcu_add_key%return r=$retval' >> $T/dynamic_events &&
    echo "q != 0" > $I/events/akw0/evt/filter &&
    echo "q == 0" > $I/events/akw0/rxd/filter &&
    echo "fc == 0 || fc == 32 || fc == 64 || fc == 176 || fc == 208" > $I/events/akw0/txm/filter &&
    echo "fc == 16 || fc == 48 || fc == 176 || fc == 208 || fc == 160 || fc == 192" > $I/events/akw0/rxm/filter
} || { log "probe definitions FAILED"; exit 1; }
cat $I/trace_pipe > $O/cmd.txt & CMD_PID=$!
for e in $EVENTS; do echo 1 > $I/events/akw0/$e/enable || { log "enable $e FAILED"; exit 1; }; done
echo 1 > $I/events/mt76/dev_irq/enable
echo 1 > $I/events/mt792x/lp_event/enable
log "command probes on"

# 4. Register accesses.
echo $TRACE_KB > $T/buffer_size_kb || exit 1
if [ "${JOIN:-0}" = 1 ]; then
    cat $T/trace_pipe > $O/reg.txt & PIPE_PID=$!
    echo 1 > $T/events/mt76/reg_rr/enable && echo 1 > $T/events/mt76/reg_wr/enable || exit 1
    log "mt76 reg tracepoints on, cpus=$(nproc)"
else
    cat $T/trace_pipe > $O/mmiotrace.txt & PIPE_PID=$!
    echo mmiotrace > $T/current_tracer || exit 1
    log "mmiotrace on, cpus=$(nproc)"
fi

# 5. Unbind, bind. mt7925e downloads the firmware from an init work after
# probe and registers the wiphy only once it runs, so the interface appearing
# is the end of the download.
mark unbind
echo $BDF > /sys/bus/pci/drivers/$DRV/unbind
sleep 2
mark bind
echo $BDF > /sys/bus/pci/drivers/$DRV/bind || { log "bind refused"; exit 1; }
i=0; NEWIF=
while [ $i -lt 60 ]; do NEWIF=$(ls $DEV/net 2>/dev/null | head -n1); [ -n "$NEWIF" ] && break; sleep 1; i=$((i+1)); done
[ -n "$NEWIF" ] || { log "no interface 60 s after bind"; exit 1; }
udevadm settle --timeout=10
sleep 1
NEWIF=$(ls $DEV/net 2>/dev/null | head -n1)
log "interface: $NEWIF after ${i}s"

# 6J. JOIN=1: NetworkManager takes the card back under the trace and does
# the rest: up, scan, auth, assoc, 4-way handshake, DHCP.
if [ "${JOIN:-0}" = 1 ]; then
    mark join
    rm -f $NM_DROPIN
    nmcli general reload conf
    i=0
    until nmcli -t -f DEVICE,STATE device | grep -q "^$NEWIF:connected$" || [ $i -ge 90 ]; do sleep 1; i=$((i+1)); done
    log "join: $(nmcli -t -f DEVICE,STATE device | grep "^$NEWIF:") after ${i}s"
    sleep 5
    mark end
    sleep 1
    exit 0
fi

# 6. Run A: up (mt7925_start: MAC enable, channel domain, power), then down.
mark up
ip link set dev $NEWIF up || log "link up failed"
sleep 8
mark down
ip link set dev $NEWIF down
sleep 2
mark end
sleep 1
exit 0
