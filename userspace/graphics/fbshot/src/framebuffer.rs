use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use fbshot::{Bitfield, Image, Region};

const FBIOGET_VSCREENINFO: libc::Ioctl = 0x4600;
const AKUMA_FBIO_READ_SCREEN: libc::Ioctl = 0x4010_46A2;

#[repr(C)]
#[derive(Default)]
struct VarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    // Remaining Linux fields, from nonstd through reserved[3], are u32s.
    unused: [u32; 20],
}

const _: () = {
    assert!(size_of::<VarScreeninfo>() == 160);
    assert!(std::mem::offset_of!(VarScreeninfo, red) == 32);
};

fn open_framebuffer() -> Result<OwnedFd, String> {
    // SAFETY: The path is NUL-terminated and these flags require no mode argument.
    // A nonnegative result is a valid, newly owned descriptor that we adopt once.
    unsafe {
        let fd = libc::open(c"/dev/fb0".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            return Ok(OwnedFd::from_raw_fd(fd));
        }
    }
    let error = io::Error::last_os_error();
    Err(match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => "access to /dev/fb0 requires host root".to_owned(),
        Some(libc::ENOENT | libc::ENODEV) => "no framebuffer device at /dev/fb0".to_owned(),
        Some(libc::EBUSY) => "/dev/fb0 is busy (the kernel may lack the fbshot feature)".to_owned(),
        _ => format!("could not open /dev/fb0: {error}"),
    })
}

pub fn capture(region: Option<Region>) -> Result<Image, String> {
    let fd = open_framebuffer()?;
    let raw_fd = fd.as_raw_fd();
    let mut info = VarScreeninfo::default();
    // SAFETY: The descriptor stays open and info is a writable Linux-layout
    // fb_var_screeninfo buffer for the duration of the ioctl.
    let result = unsafe { libc::ioctl(raw_fd, FBIOGET_VSCREENINFO, &raw mut info) };
    if result < 0 {
        return Err(ioctl_error("query framebuffer geometry"));
    }
    if info.bits_per_pixel != 32 {
        return Err(format!(
            "unsupported framebuffer depth ({} bpp, expected 32 bpp)",
            info.bits_per_pixel
        ));
    }
    if info.xres == 0 || info.yres == 0 {
        return Err("framebuffer reports an empty screen".to_owned());
    }
    if let Some(region) = region {
        region.validate(info.xres, info.yres)?;
    }

    let len = u64::from(info.xres)
        .checked_mul(u64::from(info.yres))
        .and_then(|pixels| pixels.checked_mul(4))
        // libc::ioctl returns a signed int byte count.
        .filter(|&bytes| bytes <= libc::c_int::MAX as u64)
        .ok_or("framebuffer is too large for a screen read")? as usize;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| "could not allocate framebuffer capture buffer")?;
    pixels.resize(len, 0u8);
    let args = [pixels.as_mut_ptr() as u64, len as u64];
    // SAFETY: The descriptor stays open and args points to two initialized u64s.
    // Its embedded pointer refers to len writable bytes that stay allocated
    // and are not accessed by Rust during the call.
    let result = unsafe { libc::ioctl(raw_fd, AKUMA_FBIO_READ_SCREEN, args.as_ptr()) };
    if result < 0 {
        return Err(ioctl_error("read screen"));
    }
    drop(fd);
    if result as usize != len {
        return Err(format!(
            "incomplete framebuffer capture ({result} bytes, expected {len})"
        ));
    }

    Image::from_framebuffer(
        &pixels,
        info.xres,
        info.yres,
        [info.red, info.green, info.blue],
        region,
    )
    .map_err(str::to_owned)
}

fn ioctl_error(operation: &str) -> String {
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOTTY) => {
            "kernel lacks the fbshot feature (screen capture ioctl unavailable)".to_owned()
        }
        _ => format!("could not {operation} on /dev/fb0: {error}"),
    }
}
