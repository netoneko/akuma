use super::*;

/// The yoga7's Radeon 840M as `lspci` shows it: BAR0 the 512 MiB VRAM window, BAR2 the
/// doorbells, BAR5 the 512 KiB registers; the console's framebuffer at the start of VRAM.
const FB: (u64, u64) = (0x48_0000_0000, 0x48_0200_0000);
fn yoga() -> Device {
    Device {
        vendor: 0x1002,
        device: 0x1902,
        revision: 0xc1,
        bars: [
            Some(Bar { phys: 0x48_0000_0000, size: 512 << 20 }),
            None,
            Some(Bar { phys: 0x48_2000_0000, size: 2 << 20 }),
            None,
            None,
            Some(Bar { phys: 0xdc50_0000, size: 512 << 10 }),
        ],
        wc_bar: 0,
        reserved: [FB, (0, 0)],
        vram_mc_base: 0x80_0000_0000,
        sysmem: None,
    }
}

#[test]
fn registers_map_uncached() {
    let p = mmap_plan(&yoga(), 512 << 10, bar_offset(5, 0), true, false).unwrap();
    assert_eq!(p, Plan { phys: 0xdc50_0000, pages: 128, caching: Caching::Uncached });
}

#[test]
fn vram_past_the_framebuffer_maps_write_combining() {
    let at = FB.1 - FB.0;
    let p = mmap_plan(&yoga(), 1 << 20, bar_offset(0, at), true, false).unwrap();
    assert_eq!(p, Plan { phys: FB.1, pages: 256, caching: Caching::WriteCombine });
}

#[test]
fn doorbells_are_uncached_although_prefetchable() {
    assert_eq!(mmap_plan(&yoga(), 4096, bar_offset(2, 0), true, false).unwrap().caching, Caching::Uncached);
}

#[test]
fn the_framebuffer_is_refused_even_by_one_page() {
    let d = yoga();
    assert_eq!(mmap_plan(&d, 512 << 20, bar_offset(0, 0), true, false), Err(MapRefusal::Reserved));
    let last = FB.1 - FB.0 - 4096;
    assert_eq!(mmap_plan(&d, 8192, bar_offset(0, last), true, false), Err(MapRefusal::Reserved));
    assert!(mmap_plan(&d, 4096, bar_offset(0, last + 4096), true, false).is_ok());
}

#[test]
fn past_the_bar_is_invalid() {
    let d = yoga();
    assert_eq!(mmap_plan(&d, 8192, bar_offset(5, (512 << 10) - 4096), true, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, u64::MAX, bar_offset(5, 0), true, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, 4096, bar_offset(5, BAR_OFFSET_MASK & !4095), true, false), Err(MapRefusal::Invalid));
}

#[test]
fn absent_io_and_out_of_range_bars_are_no_bar() {
    let d = yoga();
    assert_eq!(mmap_plan(&d, 4096, bar_offset(1, 0), true, false), Err(MapRefusal::NoBar));
    assert_eq!(mmap_plan(&d, 4096, 6 << BAR_SHIFT, true, false), Err(MapRefusal::NoBar));
    assert_eq!(mmap_plan(&d, 4096, !4095, true, false), Err(MapRefusal::NoBar));
}

#[test]
fn private_unaligned_empty_and_exec_are_refused() {
    let d = yoga();
    assert_eq!(mmap_plan(&d, 4096, bar_offset(5, 0), false, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, 4096, bar_offset(5, 8), true, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, 0, bar_offset(5, 0), true, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, 4096, bar_offset(5, 0), true, true), Err(MapRefusal::Exec));
}

#[test]
fn len_rounds_up_to_pages() {
    assert_eq!(mmap_plan(&yoga(), 1, bar_offset(5, 0), true, false).unwrap().pages, 1);
}

#[test]
fn one_owner() {
    assert_eq!(open_decision(0, 7), Open::Acquire);
    assert_eq!(open_decision(7, 7), Open::AlreadyOwner);
    assert_eq!(open_decision(7, 8), Open::Busy);
}

#[test]
fn info_carries_bars_and_reserved() {
    let i = yoga().info();
    assert_eq!((i.vendor, i.device, i.revision, i.wc_bar), (0x1002, 0x1902, 0xc1, 0));
    assert_eq!(i.bars[0], WireBar { phys: 0x48_0000_0000, size: 512 << 20 });
    assert_eq!(i.bars[1], WireBar::default());
    assert_eq!(i.reserved[0], <[u64; 2]>::from(FB));
    assert_eq!(i.vram_mc_base, 0x80_0000_0000);
}

#[test]
fn ioctl_number_is_ior_g_0() {
    assert_eq!(GPU_IOC_INFO, 0x8000_0000 | (160 << 16) | (u32::from(b'g') << 8));
}

#[test]
fn sysmem_maps_write_back_and_only_when_present() {
    assert_eq!(mmap_plan(&yoga(), 4096, bar_offset(SYSMEM, 0), true, false), Err(MapRefusal::NoBar));
    let mut d = yoga();
    d.sysmem = Some(Bar { phys: 0x1_0000_0000, size: 64 << 20 });
    let p = mmap_plan(&d, 2 << 20, bar_offset(SYSMEM, 4 << 20), true, false).unwrap();
    assert_eq!(p, Plan { phys: 0x1_0040_0000, pages: 512, caching: Caching::WriteBack });
    assert_eq!(mmap_plan(&d, 4096, bar_offset(SYSMEM, 64 << 20), true, false), Err(MapRefusal::Invalid));
    assert_eq!(mmap_plan(&d, 4096, bar_offset(SYSMEM, 0), true, true), Err(MapRefusal::Exec));
    assert_eq!(mmap_plan(&d, 4096, bar_offset(SYSMEM + 1, 0), true, false), Err(MapRefusal::NoBar));
    let info = d.info();
    assert_eq!((info.sysmem.phys, info.sysmem.size), (0x1_0000_0000, 64 << 20));
    assert_eq!(yoga().info().sysmem, WireBar::default());
}

#[test]
fn gpumem_request() {
    assert_eq!(sysmem_request("console=ttyS0 gpumem=2048 quiet"), Some(2048 << 20));
    assert_eq!(sysmem_request("console=ttyS0"), None);
    assert_eq!(sysmem_request("gpumem=0"), None);
    assert_eq!(sysmem_request("gpumem=lots"), None);
    assert_eq!(sysmem_request("gpumem=99999999"), None);
}
