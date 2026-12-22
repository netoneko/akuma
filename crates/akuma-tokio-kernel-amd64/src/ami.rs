//! EC2 devices for the shared Tokio kernel boot sequence.

use alloc::sync::Arc;
use akuma_nvme::amd64 as nvme;
use akuma_pci::amd64 as pci;
use akuma_vfs::Filesystem;

use crate::net::Amd64Net;

struct NvmeDisk;

impl akuma_ext2::BlockDevice for NvmeDisk {
    fn read_bytes(&self, offset: u64, buf: &mut [u8]) -> Result<(), ()> {
        nvme::read_bytes(offset, buf).map_err(|_| ())
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> Result<(), ()> {
        nvme::write_bytes(offset, data).map_err(|_| ())
    }

    fn flush(&self) -> Result<(), ()> {
        nvme::flush().map_err(|_| ())
    }
}

fn ticks_ms(ms: u64) -> u64 {
    let hz = akuma_lapic_amd64::tsc_hz();
    let hz = if hz == 0 { 4_000_000_000 } else { hz };
    hz / 1000 * ms
}

fn spin_us(us: u64) {
    let start = akuma_cpu::tsc::rdtsc();
    let ticks = ticks_ms(1) / 1000 * us;
    while akuma_cpu::tsc::rdtsc().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

pub(crate) fn disk_root(root: Option<&str>) -> Option<Arc<dyn Filesystem>> {
    let Some(part) = root
        .and_then(|path| path.strip_prefix("/dev/nvme0n1p"))
        .and_then(|number| number.parse::<u32>().ok())
        .filter(|&number| number != 0)
    else {
        crate::console::puts("  fs: AMI requires root=/dev/nvme0n1pN\n");
        return None;
    };
    let platform = nvme::Platform {
        tsc: akuma_cpu::tsc::rdtsc,
        ticks_ms,
        spin_us,
        puts: akuma_comconsole::puts,
        put_dec: akuma_comconsole::put_dec,
        put_hex: akuma_comconsole::put_hex,
    };
    if let Err(error) = nvme::init(platform).and_then(|()| nvme::open_partition(part)) {
        akuma_primitives::safe_print!(160, "  fs: NVMe root failed: {}\n", error);
        return None;
    }
    let Ok(fs) = akuma_ext2::Ext2Filesystem::new(NvmeDisk, crate::ext2_clock) else {
        crate::console::puts("  fs: NVMe root holds no readable ext2 image\n");
        return None;
    };
    akuma_primitives::safe_print!(80, "  fs: ext2 root on /dev/nvme0n1p{}\n", part);
    Some(Arc::new(fs))
}

pub(crate) fn net_init() -> bool {
    let mut ena = None;
    pci::for_each(|device| {
        if ena.is_none() && device.header.is_ethernet() && device.header.vendor_id == 0x1d0f {
            ena = Some(*device);
        }
    });
    let Some(device) = ena else {
        crate::console::puts("  net: no ENA device\n");
        return false;
    };
    let Some(bar) = device.bars[0] else {
        return false;
    };
    let (size, _) = pci::probe_bar_size(device.addr, 0);
    let Some(regs) = pci::map_bar_window(bar, size.max(0x1000)) else {
        return false;
    };
    pci::enable_full(device.addr, true, true);
    let device = match akuma_net::ExternalDevice::probe_ena(regs) {
        Ok(device) => device,
        Err(error) => {
            akuma_primitives::safe_print!(160, "  net: ENA bring-up failed: {}\n", error.why);
            return false;
        }
    };
    crate::console::puts("  nic: ENA up\n");

    use akuma_tokio_kernel_core::net as shared;
    if akuma_net::init_with_external(shared::runtime::<Amd64Net>(), true, device, None).is_err() {
        return false;
    }
    let _ = shared::start_dhcp::<Amd64Net>();
    true
}


struct Cmos;

impl akuma_cmos_rtc::Cmos for Cmos {
    fn read(&mut self, register: u8) -> u8 {
        akuma_port::CMOS.read(register)
    }

    fn write(&mut self, register: u8, value: u8) {
        akuma_port::CMOS.write(register, value);
    }
}

pub(crate) fn seed_clock() {
    if let Some(seconds) = akuma_cmos_rtc::read(&mut Cmos)
        .ok()
        .and_then(|time| akuma_cmos_rtc::unix_seconds(&time))
    {
        akuma_primitives::clock::set_utc_time_us(seconds * 1_000_000, crate::net::uptime_us());
    }
}
