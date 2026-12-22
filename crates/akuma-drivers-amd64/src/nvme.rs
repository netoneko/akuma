//! The full kernel's timing and diagnostics for the shared NVMe controller.
use akuma_kernel_amd64::drivers::services::{polltime, serial};

pub use akuma_nvme::amd64::{
    aux_read, aux_write, close_aux_partition, close_guest_partition, flush, guest_read,
    guest_write, open_guest_partition, open_partition, power_states, read_bytes, set_apst,
    shutdown, write_bytes,
};

pub fn init() -> Result<(), &'static str> {
    akuma_nvme::amd64::init(akuma_nvme::amd64::Platform {
        tsc: polltime::tsc,
        ticks_ms: polltime::ticks_ms,
        spin_us: polltime::spin_us,
        puts: serial::puts,
        put_dec: serial::put_dec,
        put_hex: serial::put_hex,
    })
}

pub fn open_aux_partition(partition: u32) -> Result<u64, &'static str> {
    init()?;
    akuma_nvme::amd64::open_aux_partition(partition)
}
