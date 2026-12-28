//! The machine half's two edges with its device drivers (`crates/akuma-drivers-amd64`).
//!
//! **Registration, one call per class.** A driver crate cannot be a dependency of this one
//! (the drivers call into the kernel, so that would be a cycle), so each class of device the
//! boot paths probe is a [`Registered`] table of function pointers. The bin's `before_main`
//! hook (`akuma_kernel::entry!`'s argument) runs `akuma_drivers_amd64::register()`, which
//! fills a slot for every driver its features compiled in. The boot paths call the
//! forwarding functions below; a class nobody registered is a no-op, which is exactly what a
//! build without that driver must be. So turning a driver's feature off removes its code and
//! its probe and leaves no `cfg` here.
//!
//! **Services, one re-export per item.** [`services`] is everything a driver may reach in the
//! machine half. Like `crate::testing`, its list is the whole interface.

use akuma_primitives::Registered;
use akuma_ryzen_amd64::MachineDescription;

/// Sound: one controller, probed once PCI has been scanned.
#[derive(Clone, Copy)]
pub struct Sound {
    /// Find the controller, bring it and its codec up and register `/dev/dsp`'s backend.
    /// `selftest` (the `hdatest` command-line flag) also plays a test tone.
    pub init: fn(selftest: bool),
    /// Start the bounded playback refill task after scheduler bring-up.
    pub spawn: fn(),
}

static SOUND: Registered<Sound> = Registered::new("no sound driver registered");

/// Install the sound driver. Idempotent by `Registered`'s contract: a second call is ignored.
pub fn register_sound(driver: Sound) {
    SOUND.register(driver);
}

/// Probe for a sound controller. Nothing when no driver is compiled in.
pub fn sound_init(selftest: bool) {
    if let Some(d) = SOUND.get() {
        (d.init)(selftest);
    }
}

/// Start sound service once the scheduler runs. No-op without a sound driver.
pub fn sound_spawn() {
    if let Some(d) = SOUND.get() { (d.spawn)(); }
}

/// Backlight: the panel's own luminance, the lever `crate::power` drives with the user's
/// level and the power daemon's dim factor. Probed once PCI has been scanned.
#[derive(Clone, Copy)]
pub struct Backlight {
    /// Find the panel and read what it shows now, as a percent of its range. `None`: no
    /// backlight this driver can set; nothing was written.
    pub init: fn(cmdline: &str) -> Option<u8>,
    /// Show `pct` (`1..=100`) of the range. False when the write did not complete.
    pub set_pct: fn(pct: u8) -> bool,
}

static BACKLIGHT: Registered<Backlight> = Registered::new("no backlight driver registered");

/// Install the backlight driver. Idempotent by `Registered`'s contract.
pub fn register_backlight(driver: Backlight) {
    BACKLIGHT.register(driver);
}

/// Probe for a backlight; `None` without a driver.
pub fn backlight_init(cmdline: &str) -> Option<u8> {
    BACKLIGHT.get().and_then(|d| (d.init)(cmdline))
}

/// Set the backlight; false without a driver.
pub fn backlight_set(pct: u8) -> bool {
    BACKLIGHT.get().is_some_and(|d| (d.set_pct)(pct))
}

/// GPU power: the integrated GPU's power-management firmware (the SMU) reached through its
/// driver mailbox, with no graphics driver. Probed once PCI has been scanned.
#[derive(Clone, Copy)]
pub struct GpuPower {
    /// Find the GPU and ask its firmware for its version. `None`: no GPU this driver knows,
    /// or the mailbox did not answer; nothing else was sent.
    pub init: fn(cmdline: &str) -> Option<u32>,
    /// Allow (`true`) or forbid the firmware to power the graphics engine off. False when the
    /// firmware refused or did not answer.
    pub set_gfxoff: fn(allow: bool) -> bool,
    /// Allow (`true`) or forbid the display hub's memory self-refresh. False without the
    /// register window.
    pub set_stutter: fn(allow: bool) -> bool,
    /// amdgpu's watermarks (`true`) or the boot firmware's back. False without the window.
    pub set_watermarks: fn(linux: bool) -> bool,
    /// Power-gate the spare display pipes (`true`) or power them up. False without the window
    /// or when a pipe did not reach the state.
    pub set_spare_pipes: fn(gate: bool) -> bool,
    /// One raw SMU message on the graphics (`false`) or display (`true`) mailbox: `Ok` is the
    /// argument register after, `Err` the response code (0: no answer; `u32::MAX`: no window).
    pub smu_raw: fn(display: bool, msg: u16, arg: u32) -> Result<u32, u32>,
    /// Have the firmware copy its metrics table out and decode it; `None` when it could not.
    pub smu_metrics: fn() -> Option<akuma_amdgpu::metrics::Metrics>,
    /// Upload the display watermark-ranges table; false when the firmware refused it.
    pub upload_wm_ranges: fn() -> bool,
    /// Read / write one segment-2 display register (`dcn36::PEEK_RANGE` checked by the caller).
    pub dcn_read: fn(u32) -> Option<u32>,
    pub dcn_write: fn(u32, u32) -> bool,
    /// The display registers `/proc/power` reports; `None` without the register window.
    pub dcn: fn() -> Option<akuma_amdgpu::dcn36::Dcn>,
}

static GPU_POWER: Registered<GpuPower> = Registered::new("no GPU power driver registered");

/// Install the GPU power driver. Idempotent by `Registered`'s contract.
pub fn register_gpu_power(driver: GpuPower) {
    GPU_POWER.register(driver);
}

/// Probe the GPU's SMU; `None` without a driver.
pub fn gpu_power_init(cmdline: &str) -> Option<u32> {
    GPU_POWER.get().and_then(|d| (d.init)(cmdline))
}

/// Call the driver without the big kernel lock; `None` without a driver.
///
/// A message to the power firmware waits up to 4 s for a chip that no longer answers. The driver's mailbox has a lock of
/// its own, and every caller takes it here, so nobody holds the big lock while waiting for it.
fn with_gpu_power<R>(f: impl FnOnce(&GpuPower) -> R) -> Option<R> {
    let d = GPU_POWER.get()?;
    akuma_bkl::bkl::dropped_window_open();
    let r = f(&d);
    akuma_bkl::bkl::dropped_window_close();
    Some(r)
}

/// Set GFXOFF; false without a driver.
#[must_use]
pub fn gpu_power_set_gfxoff(allow: bool) -> bool {
    with_gpu_power(|d| (d.set_gfxoff)(allow)).unwrap_or(false)
}

/// Allow or forbid display stutter; false without a driver.
#[must_use]
pub fn gpu_power_set_stutter(allow: bool) -> bool {
    with_gpu_power(|d| (d.set_stutter)(allow)).unwrap_or(false)
}

/// Switch the display watermarks; false without a driver.
#[must_use]
pub fn gpu_power_set_watermarks(linux: bool) -> bool {
    with_gpu_power(|d| (d.set_watermarks)(linux)).unwrap_or(false)
}

/// Gate or power the spare display pipes; false without a driver.
#[must_use]
pub fn gpu_power_set_spare_pipes(gate: bool) -> bool {
    with_gpu_power(|d| (d.set_spare_pipes)(gate)).unwrap_or(false)
}

/// One raw SMU message; `Err(u32::MAX)` without a driver.
pub fn gpu_power_smu_raw(display: bool, msg: u16, arg: u32) -> Result<u32, u32> {
    with_gpu_power(|d| (d.smu_raw)(display, msg, arg)).unwrap_or(Err(u32::MAX))
}

/// The power firmware's metrics; `None` without a driver.
#[must_use]
pub fn gpu_power_smu_metrics() -> Option<akuma_amdgpu::metrics::Metrics> {
    with_gpu_power(|d| (d.smu_metrics)()).flatten()
}

/// Read a display register; `None` without a driver.
#[must_use]
pub fn gpu_power_dcn_read(off: u32) -> Option<u32> {
    with_gpu_power(|d| (d.dcn_read)(off)).flatten()
}

/// Write a display register; false without a driver.
#[must_use]
pub fn gpu_power_dcn_write(off: u32, val: u32) -> bool {
    with_gpu_power(|d| (d.dcn_write)(off, val)).unwrap_or(false)
}

/// Upload the display watermark ranges; false without a driver.
#[must_use]
pub fn gpu_power_upload_wm_ranges() -> bool {
    with_gpu_power(|d| (d.upload_wm_ranges)()).unwrap_or(false)
}

/// The display registers; `None` without a driver.
#[must_use]
pub fn gpu_power_dcn() -> Option<akuma_amdgpu::dcn36::Dcn> {
    with_gpu_power(|d| (d.dcn)()).flatten()
}

/// Platform events: the embedded controller's query events (brightness keys, lid), handed
/// to `crate::power::platform_event`.
#[derive(Clone, Copy)]
pub struct PlatformEvents {
    /// Decide from the ACPI tables whether the EC is usable and which queries mean what.
    pub discover: fn(&MachineDescription, &str),
    /// Drain pending events; the console pump calls this every pass.
    pub poll: fn(),
}

static PLATFORM_EVENTS: Registered<PlatformEvents> = Registered::new("no platform-event driver registered");

/// Install the platform-event driver. Idempotent by `Registered`'s contract.
pub fn register_platform_events(driver: PlatformEvents) {
    PLATFORM_EVENTS.register(driver);
}

pub fn platform_events_discover(machine: &MachineDescription, cmdline: &str) {
    if let Some(d) = PLATFORM_EVENTS.get() {
        (d.discover)(machine, cmdline);
    }
}

pub fn platform_events_poll() {
    if let Some(d) = PLATFORM_EVENTS.get() {
        (d.poll)();
    }
}

/// Pointer: `/dev/input/mouse0` and the console's mouse reports. Found by a table scan on the
/// multiboot2 path and brought up just before `init`.
#[derive(Clone, Copy)]
pub struct Pointer {
    /// Decide whether the machine has the device (ACPI tables, `touchpad=`). No bring-up.
    pub discover: fn(&MachineDescription, &str),
    /// Bring up what [`Pointer::discover`] found.
    pub init: fn(),
    /// Drain the device into its queues; the console pump calls this every pass.
    pub poll: fn(),
    /// The device came up: `/dev/input/mouse0` exists.
    pub present: fn() -> bool,
    /// A `/dev/input/mouse0` read would not block.
    pub has_events: fn() -> bool,
    /// `read(2)` on `/dev/input/mouse0`: whole records, or `EAGAIN`.
    pub dev_read: fn(buf: u64, len: usize) -> u64,
    /// `write(2)` on `/dev/input/mouse0`: control lines.
    pub dev_write: fn(buf: u64, len: usize) -> u64,
    /// Mouse reports for a console program that turned reporting on, typed in like keys.
    pub console_bridge: fn(out: &mut [u8]) -> usize,
}

static POINTER: Registered<Pointer> = Registered::new("no pointer driver registered");

/// Install the pointer driver. Idempotent by `Registered`'s contract.
pub fn register_pointer(driver: Pointer) {
    POINTER.register(driver);
}

pub fn pointer_discover(machine: &MachineDescription, cmdline: &str) {
    if let Some(d) = POINTER.get() {
        (d.discover)(machine, cmdline);
    }
}

pub fn pointer_init() {
    if let Some(d) = POINTER.get() {
        (d.init)();
    }
}

pub fn pointer_poll() {
    if let Some(d) = POINTER.get() {
        (d.poll)();
    }
}

#[must_use]
pub fn pointer_present() -> bool {
    POINTER.get().is_some_and(|d| (d.present)())
}

#[must_use]
pub fn pointer_has_events() -> bool {
    POINTER.get().is_some_and(|d| (d.has_events)())
}

/// `ENODEV` without a driver; unreachable in practice, because `open` refuses the node
/// while [`pointer_present`] is false.
#[must_use]
pub fn pointer_dev_read(buf: u64, len: usize) -> u64 {
    POINTER.get().map_or(crate::fd::errno::ENODEV, |d| (d.dev_read)(buf, len))
}

/// As [`pointer_dev_read`].
#[must_use]
pub fn pointer_dev_write(buf: u64, len: usize) -> u64 {
    POINTER.get().map_or(crate::fd::errno::ENODEV, |d| (d.dev_write)(buf, len))
}

#[must_use]
pub fn pointer_console_bridge(out: &mut [u8]) -> usize {
    POINTER.get().map_or(0, |d| (d.console_bridge)(out))
}

/// What a display driver's [`Display::init`] brought up, for the `font:`/`fb:` lines of the
/// multiboot2 banner.
pub struct ConsoleUp {
    pub fb: akuma_multiboot2::Framebuffer,
    pub font: &'static str,
    pub fw: usize,
    pub fh: usize,
    pub fcols: usize,
    pub frows: usize,
    pub fscale: usize,
}

/// Display: the framebuffer console GRUB's linear framebuffer becomes (and, through it,
/// `/dev/fb0`, the boot splash and the console's pointer cell).
///
/// Registered as a `&'static` table rather than by value because [`mirror_byte`] runs for
/// every byte the kernel prints. Without a driver every entry reads as "no framebuffer
/// console": the console is the serial port, the splash and the colour band draw nothing,
/// `/dev/fb0` is never registered, and what the console would have drawn goes to the
/// `fbtrace` stand-in (`multiboot2::fb_trace_byte`) exactly as on a machine without a
/// framebuffer.
pub struct Display {
    /// Bring the console up on the firmware framebuffer, or say why there is none.
    pub init: fn(&akuma_multiboot2::BootInfo<'_>) -> Result<ConsoleUp, &'static str>,
    /// Draw into a heap copy from now on; whether that took.
    pub enable_double_buffer: fn() -> bool,
    /// Draw one byte; `false` if there is no console to draw it on.
    pub mirror_byte: fn(u8) -> bool,
    /// Stop drawing (a program owns `/dev/fb0`).
    pub mute: fn(),
    /// Resume drawing and repaint the grid.
    pub unmute_and_repaint: fn(),
    /// A `/dev/fb0` owner's region: draw outside it (`Some`), or nowhere (`None`).
    pub set_region: fn(Option<akuma_fbdev::region::Rect>),
    /// The console's text grid in pixels (origin, cell size, cols, rows).
    pub text_grid: fn() -> Option<akuma_fbdev::region::TextGrid>,
    /// The owner's region, if it claimed one (for the pointer router).
    pub region: fn() -> Option<akuma_fbdev::region::Rect>,
    /// Pixels of row `y` from `x0` as the panel shows them (a screenshot).
    pub read_span: fn(y: usize, x0: usize, out: &mut [u32]) -> bool,
    /// Backlight-style dimming, percent.
    pub set_dim: fn(u8),
    /// Draw again whatever muted it: the crash path.
    pub force_unmute: fn(),
    /// The console pump's quiet lap: draw the cursor; a changed `(rows, cols)` once.
    pub cursor_idle: fn() -> Option<(u16, u16)>,
    /// The console's `(rows, cols)`.
    pub grid: fn() -> Option<(u16, u16)>,
    /// Apply a `/etc/fbcon.conf` text; the new `(rows, cols)`.
    pub apply_config: fn(&str) -> Option<(u16, u16)>,
    /// One splash frame: the mark, the info lines, `t_ms` into the boot.
    pub splash_frame: fn(&str, &[&str], u64),
    /// End the splash, optionally applying a config; the new `(rows, cols)`.
    pub splash_end: fn(Option<&str>, bool) -> Option<(u16, u16)>,
    /// Bytes the terminal answers a query with (`CSI 6 n`, ...), typed in like keys.
    pub take_reply: fn(&mut [u8]) -> usize,
    /// What the program on the console asked of the pointer, and the grid to place it on.
    pub mouse: fn() -> Option<(u16, bool, [u32; 6])>,
    /// Where to draw the pointer cell, or hide it.
    pub set_pointer: fn(Option<(usize, usize)>),
    /// `TIOCSWINSZ`: a smaller view of the grid; the `(rows, cols)` that took.
    pub set_view: fn(u16, u16) -> Option<(u16, u16)>,
    /// The `[fb]` summary line.
    pub summary: fn(),
    /// Give this application processor the write-combining PAT entry the BSP set.
    pub pat_init_ap: fn(),
    /// [`crate::multiboot2`]'s `cycle_forever` colour band, step `i`.
    pub band: fn(usize),
    /// The splash's colour for an art character, as `(r, g, b)`.
    pub art_color: fn(u8, usize, usize, u64) -> (u8, u8, u8),
}

static DISPLAY: Registered<&'static Display> = Registered::new("no display driver registered");

/// Install the display driver. Idempotent by `Registered`'s contract.
pub fn register_display(driver: &'static Display) {
    DISPLAY.register(driver);
}

/// [`Display::init`]; `Err` without a driver, which the multiboot2 banner reports as
/// `fb: none, headless (..)`.
///
/// # Errors
/// Why there is no framebuffer console.
pub fn display_init(info: &akuma_multiboot2::BootInfo<'_>) -> Result<ConsoleUp, &'static str> {
    DISPLAY.get().map_or(Err("no display driver in this build (`fbcon` off)"), |d| (d.init)(info))
}

#[must_use]
pub fn fb_enable_double_buffer() -> bool {
    DISPLAY.get().is_some_and(|d| (d.enable_double_buffer)())
}

/// One byte to the framebuffer console; without one, to the `fbtrace` stand-in.
pub fn mirror_byte(byte: u8) {
    if !DISPLAY.get().is_some_and(|d| (d.mirror_byte)(byte)) {
        crate::multiboot2::fb_trace_byte(byte);
    }
}

pub fn fb_mute() {
    if let Some(d) = DISPLAY.get() {
        (d.mute)();
    }
}

pub fn fb_unmute_and_repaint() {
    if let Some(d) = DISPLAY.get() {
        (d.unmute_and_repaint)();
    }
}

pub fn fb_set_region(region: Option<akuma_fbdev::region::Rect>) {
    if let Some(d) = DISPLAY.get() {
        (d.set_region)(region);
    }
}

#[must_use]
pub fn fb_read_span(y: usize, x0: usize, out: &mut [u32]) -> bool {
    DISPLAY.get().is_some_and(|d| (d.read_span)(y, x0, out))
}

#[must_use]
pub fn fb_region() -> Option<akuma_fbdev::region::Rect> {
    DISPLAY.get().and_then(|d| (d.region)())
}

#[must_use]
pub fn fb_text_grid() -> Option<akuma_fbdev::region::TextGrid> {
    DISPLAY.get().and_then(|d| (d.text_grid)())
}

pub fn fb_set_dim(pct: u8) {
    if let Some(d) = DISPLAY.get() {
        (d.set_dim)(pct);
    }
}

pub fn fb_force_unmute() {
    if let Some(d) = DISPLAY.get() {
        (d.force_unmute)();
    }
}

#[must_use]
pub fn cursor_idle() -> Option<(u16, u16)> {
    DISPLAY.get().and_then(|d| (d.cursor_idle)())
}

#[must_use]
pub fn fb_grid() -> Option<(u16, u16)> {
    DISPLAY.get().and_then(|d| (d.grid)())
}

pub fn fb_apply_config(text: &str) -> Option<(u16, u16)> {
    DISPLAY.get().and_then(|d| (d.apply_config)(text))
}

pub fn fb_splash_frame(art: &str, info: &[&str], t_ms: u64) {
    if let Some(d) = DISPLAY.get() {
        (d.splash_frame)(art, info, t_ms);
    }
}

pub fn fb_splash_end(conf: Option<&str>, blocking: bool) -> Option<(u16, u16)> {
    DISPLAY.get().and_then(|d| (d.splash_end)(conf, blocking))
}

#[must_use]
pub fn fb_take_reply(out: &mut [u8]) -> usize {
    DISPLAY.get().map_or(0, |d| (d.take_reply)(out))
}

#[must_use]
pub fn fb_mouse() -> Option<(u16, bool, [u32; 6])> {
    DISPLAY.get().and_then(|d| (d.mouse)())
}

pub fn fb_set_pointer(cell: Option<(usize, usize)>) {
    if let Some(d) = DISPLAY.get() {
        (d.set_pointer)(cell);
    }
}

pub fn fb_set_view(cols: u16, rows: u16) -> Option<(u16, u16)> {
    DISPLAY.get().and_then(|d| (d.set_view)(cols, rows))
}

pub fn fb_summary() {
    if let Some(d) = DISPLAY.get() {
        (d.summary)();
    }
}

pub fn pat_init_ap() {
    if let Some(d) = DISPLAY.get() {
        (d.pat_init_ap)();
    }
}

pub fn display_band(i: usize) {
    if let Some(d) = DISPLAY.get() {
        (d.band)(i);
    }
}

#[must_use]
pub fn display_art_color(ch: u8, x: usize, y: usize, t_ms: u64) -> Option<(u8, u8, u8)> {
    DISPLAY.get().map(|d| (d.art_color)(ch, x, y, t_ms))
}

/// Wireless: `/dev/wifi0` and the card that can be the network link.
///
/// The control device has its own backends (`wifisim`, the card). Probed in three steps because the card's firmware is a file: the device at
/// boot, the card after the root mount, the station daemon once the scheduler runs.
///
/// The RTL8169 is not in this class: it is the machine half's wired NIC (`net`), driven
/// through `akuma-net`'s own `ExternalDevice`. A wireless driver hands `net` its frame queues
/// ([`Wireless::link`]) and `net` makes them the interface, so the class is the edge between
/// a radio and the stack, not a general net-device registry.
pub struct Wireless {
    /// `/dev/wifi0`'s backend from the command line (`wifisim`), before the root mount.
    pub init: fn(&str),
    /// The card, after the root mount (its firmware is a file).
    pub card_init: fn(&str),
    /// The station daemon, once the scheduler runs.
    pub spawn: fn(),
    /// The card was kept up as a station and is the network link.
    pub is_link: fn() -> bool,
    /// The station's frame queues, which `net` makes the interface when [`Wireless::is_link`].
    pub link: &'static akuma_net::queued::FrameQueues,
    /// Stop the card's DMA before a warm reset.
    pub shutdown_for_reset: fn(),
    /// `/dev/wifi0` exists.
    pub present: fn() -> bool,
    /// `read(2)` on `/dev/wifi0`, per `(tgid, fd)` cursor.
    pub dev_read: fn(tgid: u32, fd: u32, buf: u64, len: usize) -> u64,
    /// `write(2)` on `/dev/wifi0`: one command line.
    pub dev_write: fn(buf: u64, len: usize) -> u64,
    /// A `/dev/wifi0` descriptor closed: drop its cursor.
    pub release: fn(tgid: u32, fd: u32),
}

static WIRELESS: Registered<&'static Wireless> = Registered::new("no wireless driver registered");

/// Install the wireless driver. Idempotent by `Registered`'s contract.
pub fn register_wireless(driver: &'static Wireless) {
    WIRELESS.register(driver);
}

pub fn wireless_init(cmdline: &str) {
    if let Some(d) = WIRELESS.get() {
        (d.init)(cmdline);
    }
}

pub fn wireless_card_init(cmdline: &str) {
    if let Some(d) = WIRELESS.get() {
        (d.card_init)(cmdline);
    }
}

pub fn wireless_spawn() {
    if let Some(d) = WIRELESS.get() {
        (d.spawn)();
    }
}

#[must_use]
pub fn wireless_is_link() -> bool {
    WIRELESS.get().is_some_and(|d| (d.is_link)())
}

/// The station's frame queues when the card is the link.
#[must_use]
pub fn wireless_link() -> Option<&'static akuma_net::queued::FrameQueues> {
    WIRELESS.get().filter(|d| (d.is_link)()).map(|d| d.link)
}

pub fn wireless_shutdown_for_reset() {
    if let Some(d) = WIRELESS.get() {
        (d.shutdown_for_reset)();
    }
}

#[must_use]
pub fn wireless_present() -> bool {
    WIRELESS.get().is_some_and(|d| (d.present)())
}

/// `ENODEV` without a driver; unreachable in practice, because `open` refuses the node
/// while [`wireless_present`] is false.
#[must_use]
pub fn wireless_dev_read(tgid: u32, fd: u32, buf: u64, len: usize) -> u64 {
    WIRELESS.get().map_or(crate::fd::errno::ENODEV, |d| (d.dev_read)(tgid, fd, buf, len))
}

/// As [`wireless_dev_read`].
#[must_use]
pub fn wireless_dev_write(buf: u64, len: usize) -> u64 {
    WIRELESS.get().map_or(crate::fd::errno::ENODEV, |d| (d.dev_write)(buf, len))
}

pub fn wireless_release(tgid: u32, fd: u32) {
    if let Some(d) = WIRELESS.get() {
        (d.release)(tgid, fd);
    }
}

/// Hypervisor: the AMD SVM host (`/dev/kvm0`, the `/dev/kvm` ioctl surface, the
/// `/dev/net/tun` tap behind its gateway).
///
/// Every node it serves is a char device, so the class is the char-device edge for those
/// three nodes: `fd`'s `open`/`read`/`ioctl` and `usermode`'s `write`/`writev`/`readv`/`close`
/// arms forward here, as do `fork` and `mmap`'s notes for the ioctl surface. The descriptor
/// kinds (`FileDescriptor::DevKvm`, ..) stay in `fd`: they are the fd table's vocabulary.
/// Without a driver none of the nodes opens (`ENOENT`, as on a CPU without SVM).
pub struct Hypervisor {
    /// The SVM probe and, by command line, the rehearsal guests (BSP, after `mem::init`).
    pub init: fn(&str),
    /// After the root mount and the LAPIC timer: the guests that read a kernel off disk.
    pub late: fn(&str),
    /// Once the host's network runs: a service guest (`kvmserve`).
    pub spawn_service: fn(&str),
    /// Per application processor: its host save area and `EFER.SVME`.
    pub ap_hook: fn(),
    /// `/dev/kvm0` opens (`kvmctl` armed the hypervisor).
    pub armed: fn() -> bool,
    /// `read(2)` on `/dev/kvm0`: the guest's console stream.
    pub ctl_read: fn(buf: u64, len: usize) -> u64,
    /// `write(2)` on `/dev/kvm0`: a VM spec, `stop` or `status`.
    pub ctl_write: fn(buf: u64, len: usize) -> u64,
    /// `/dev/kvm` opens (`kvmapi`/`kvmctl`).
    pub api_enabled: fn() -> bool,
    pub api_open: fn(flags: u32) -> u64,
    pub api_ioctl: fn(fd: u64, id: u32, req: u32, arg: u64) -> u64,
    /// A `fork` is about to copy the descriptors.
    pub api_note_fork: fn(),
    /// An `mmap` of a `/dev/kvm` descriptor, recorded.
    pub api_note_mmap: fn(fd: u64, addr: u64, len: u64, prot: u64, flags: u64, off: u64),
    /// Map a vCPU's run page; `ENODEV` for a descriptor that is not a vCPU.
    pub api_mmap_vcpu: fn(id: u32, addr: u64, len: u64, prot: u64, flags: u64) -> u64,
    pub tun_open: fn(flags: u32) -> u64,
    pub tun_release: fn(),
    pub tun_read: fn(buf: u64, len: usize) -> u64,
    pub tun_write: fn(buf: u64, len: usize) -> u64,
    pub tun_readv: fn(iov: u64, cnt: usize) -> u64,
    pub tun_writev: fn(iov: u64, cnt: usize) -> u64,
    pub tun_ioctl: fn(req: u32, arg: u64) -> u64,
    /// The gateway has a frame for the tap (the poll family's readiness).
    pub tun_has_frame: fn() -> bool,
}

static HYPERVISOR: Registered<&'static Hypervisor> = Registered::new("no hypervisor registered");

/// Install the hypervisor. Idempotent by `Registered`'s contract.
pub fn register_hypervisor(driver: &'static Hypervisor) {
    HYPERVISOR.register(driver);
}

#[must_use]
pub fn hypervisor_present() -> bool {
    HYPERVISOR.is_registered()
}

pub fn hypervisor_init(cmdline: &str) {
    if let Some(d) = HYPERVISOR.get() {
        (d.init)(cmdline);
    }
}

pub fn hypervisor_late(cmdline: &str) {
    if let Some(d) = HYPERVISOR.get() {
        (d.late)(cmdline);
    }
}

pub fn hypervisor_spawn_service(cmdline: &str) {
    if let Some(d) = HYPERVISOR.get() {
        (d.spawn_service)(cmdline);
    }
}

pub fn hypervisor_ap_hook() {
    if let Some(d) = HYPERVISOR.get() {
        (d.ap_hook)();
    }
}

#[must_use]
pub fn hypervisor_armed() -> bool {
    HYPERVISOR.get().is_some_and(|d| (d.armed)())
}

#[must_use]
pub fn hypervisor_api_enabled() -> bool {
    HYPERVISOR.get().is_some_and(|d| (d.api_enabled)())
}

pub fn hypervisor_note_fork() {
    if let Some(d) = HYPERVISOR.get() {
        (d.api_note_fork)();
    }
}

pub fn hypervisor_api_note_mmap(
    fd: u64,
    addr: akuma_primitives::addr::VirtAddr,
    len: u64,
    prot: u64,
    flags: u64,
    off: u64,
) {
    if let Some(d) = HYPERVISOR.get() {
        (d.api_note_mmap)(fd, addr.get() as u64, len, prot, flags, off);
    }
}

pub fn hypervisor_tun_release() {
    if let Some(d) = HYPERVISOR.get() {
        (d.tun_release)();
    }
}

#[must_use]
pub fn hypervisor_tun_has_frame() -> bool {
    HYPERVISOR.get().is_some_and(|d| (d.tun_has_frame)())
}

/// The rest answer `ENOENT` (an open) or `ENODEV` without a driver. Only the opens are
/// reachable then: no descriptor of these kinds can exist without one.
macro_rules! hypervisor_forward {
    ($($(#[$m:meta])* fn $name:ident => $field:ident ($($a:ident: $t:ty),*) -> u64 or $none:ident;)*) => {$(
        $(#[$m])*
        #[must_use]
        pub fn $name($($a: $t),*) -> u64 {
            HYPERVISOR.get().map_or(crate::fd::errno::$none, |d| (d.$field)($($a),*))
        }
    )*};
}

hypervisor_forward! {
    fn hypervisor_ctl_read => ctl_read(buf: u64, len: usize) -> u64 or ENODEV;
    fn hypervisor_ctl_write => ctl_write(buf: u64, len: usize) -> u64 or ENODEV;
    fn hypervisor_api_open => api_open(flags: u32) -> u64 or ENOENT;
    fn hypervisor_api_ioctl => api_ioctl(fd: u64, id: u32, req: u32, arg: u64) -> u64 or ENODEV;
    fn hypervisor_api_mmap_vcpu => api_mmap_vcpu(id: u32, addr: u64, len: u64, prot: u64, flags: u64)
        -> u64 or ENODEV;
    fn hypervisor_tun_open => tun_open(flags: u32) -> u64 or ENOENT;
    fn hypervisor_tun_read => tun_read(buf: u64, len: usize) -> u64 or ENODEV;
    fn hypervisor_tun_write => tun_write(buf: u64, len: usize) -> u64 or ENODEV;
    fn hypervisor_tun_readv => tun_readv(iov: u64, cnt: usize) -> u64 or ENODEV;
    fn hypervisor_tun_writev => tun_writev(iov: u64, cnt: usize) -> u64 or ENODEV;
    fn hypervisor_tun_ioctl => tun_ioctl(req: u32, arg: u64) -> u64 or ENODEV;
}

/// What a storage forwarder answers when no driver is compiled in.
const NO_DRIVER: &str = "no driver for this device in this build";

/// USB: the xHCI host controller, its mass-storage disk (`/dev/sda`) and its boot keyboard.
///
/// Brought up by the multiboot2 root search (`root=/dev/sda1` or `usb`).
/// Stopping a controller the *firmware* left running is not here: the machine half does that on
/// every boot (`pci::quiesce_xhci_controllers`), with or without this driver.
#[derive(Clone, Copy)]
pub struct Usb {
    pub init: fn() -> Result<(), &'static str>,
    pub is_initialized: fn() -> bool,
    /// Halt the controller this kernel brought up (reboot, before the reset).
    pub shutdown: fn(),
    pub read_bytes: fn(offset: u64, buf: &mut [u8]) -> Result<(), &'static str>,
    pub write_bytes: fn(offset: u64, data: &[u8]) -> Result<(), &'static str>,
    pub flush: fn() -> Result<(), &'static str>,
    pub init_keyboard: fn() -> Result<(), &'static str>,
    pub keyboard_getb: fn() -> Option<u8>,
    pub keyboard_has_byte: fn() -> bool,
    /// The boot suite's USB checks; `None` in a `no-tests` build.
    pub smoke_test: Option<fn(&mut akuma_selftest::Suite, bool)>,
}

static USB: Registered<Usb> = Registered::new("no USB driver registered");

/// Install the USB driver. Idempotent by `Registered`'s contract.
pub fn register_usb(driver: Usb) {
    USB.register(driver);
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn usb_init() -> Result<(), &'static str> {
    USB.get().map_or(Err(NO_DRIVER), |d| (d.init)())
}

#[must_use]
pub fn usb_is_initialized() -> bool {
    USB.get().is_some_and(|d| (d.is_initialized)())
}

pub fn usb_shutdown() {
    if let Some(d) = USB.get() {
        (d.shutdown)();
    }
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn usb_read_bytes(offset: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    USB.get().map_or(Err(NO_DRIVER), |d| (d.read_bytes)(offset, buf))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn usb_write_bytes(offset: u64, data: &[u8]) -> Result<(), &'static str> {
    USB.get().map_or(Err(NO_DRIVER), |d| (d.write_bytes)(offset, data))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn usb_flush() -> Result<(), &'static str> {
    USB.get().map_or(Err(NO_DRIVER), |d| (d.flush)())
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn usb_init_keyboard() -> Result<(), &'static str> {
    USB.get().map_or(Err(NO_DRIVER), |d| (d.init_keyboard)())
}

#[must_use]
pub fn usb_keyboard_getb() -> Option<u8> {
    USB.get().and_then(|d| (d.keyboard_getb)())
}

#[must_use]
pub fn usb_keyboard_has_byte() -> bool {
    USB.get().is_some_and(|d| (d.keyboard_has_byte)())
}

/// The boot suite's USB checks, or a note that this build has no USB driver.
pub fn usb_smoke_test(t: &mut akuma_selftest::Suite, present: bool) {
    match USB.get().and_then(|d| d.smoke_test) {
        Some(f) => f(t, present),
        None => t.note("xhci: no USB driver in this build", 0),
    }
}

/// Bluetooth: HCI controllers behind `socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)`.
///
/// `akuma-syscalls-glue`'s `bt` is registered by [`crate::boot`] with these forwarders. Brought
/// up after the root mount, because a controller may need firmware from it.
#[derive(Clone, Copy)]
pub struct Bluetooth {
    /// Find controllers (`bt` on the command line) and bring them up to standard HCI.
    pub init: fn(cmdline: &str),
    /// Is controller `dev` up?
    pub present: fn(dev: u16) -> bool,
    /// One H4 packet to controller `dev`; `Err` is a negated errno.
    pub send: fn(dev: u16, packet: &[u8]) -> Result<(), u64>,
    /// The next H4 packet from `dev`, polling it first.
    pub recv: fn(dev: u16, out: &mut [u8]) -> Option<usize>,
    /// Is a packet from `dev` waiting? Polls it.
    pub has_packet: fn(dev: u16) -> bool,
    /// Its user let go: reset `dev` and drop its queue.
    pub release: fn(dev: u16),
    /// The largest ACL packet one write may carry.
    pub max_acl: usize,
}

static BLUETOOTH: Registered<Bluetooth> = Registered::new("no Bluetooth driver registered");

/// Install the Bluetooth driver. Idempotent by `Registered`'s contract.
pub fn register_bluetooth(driver: Bluetooth) {
    BLUETOOTH.register(driver);
}

/// A Bluetooth driver is compiled in.
#[must_use]
pub fn bluetooth_registered() -> bool {
    BLUETOOTH.get().is_some()
}

pub fn bluetooth_init(cmdline: &str) {
    if let Some(d) = BLUETOOTH.get() {
        (d.init)(cmdline);
    }
}

#[must_use]
pub fn bluetooth_present(dev: u16) -> bool {
    BLUETOOTH.get().is_some_and(|d| (d.present)(dev))
}

/// # Errors
/// The driver's negated errno, or `ENODEV` without one.
pub fn bluetooth_send(dev: u16, packet: &[u8]) -> Result<(), u64> {
    BLUETOOTH.get().map_or(Err(crate::fd::errno::ENODEV), |d| (d.send)(dev, packet))
}

#[must_use]
pub fn bluetooth_recv(dev: u16, out: &mut [u8]) -> Option<usize> {
    BLUETOOTH.get().and_then(|d| (d.recv)(dev, out))
}

#[must_use]
pub fn bluetooth_has_packet(dev: u16) -> bool {
    BLUETOOTH.get().is_some_and(|d| (d.has_packet)(dev))
}

pub fn bluetooth_release(dev: u16) {
    if let Some(d) = BLUETOOTH.get() {
        (d.release)(dev);
    }
}

#[must_use]
pub fn bluetooth_max_acl() -> usize {
    BLUETOOTH.get().map_or(0, |d| d.max_acl)
}

/// NVMe: the bare-metal root disk (`root=/dev/nvme0n1pN`) and, through the hypervisor, a guest
/// disk on a second partition. Every access is confined to the partition opened for it.
#[derive(Clone, Copy)]
pub struct Nvme {
    pub init: fn() -> Result<(), &'static str>,
    pub open_partition: fn(number: u32) -> Result<(), &'static str>,
    pub read_bytes: fn(offset: u64, buf: &mut [u8]) -> Result<(), &'static str>,
    pub write_bytes: fn(offset: u64, data: &[u8]) -> Result<(), &'static str>,
    pub flush: fn() -> Result<(), &'static str>,
    /// Flush, normal shutdown, bus mastering off (reboot).
    pub shutdown: fn(),
    pub open_guest_partition: fn(number: u32) -> Result<u64, &'static str>,
    pub close_guest_partition: fn(),
    pub guest_read: fn(offset: u64, buf: &mut [u8]) -> Result<(), &'static str>,
    pub guest_write: fn(offset: u64, data: &[u8]) -> Result<(), &'static str>,
    /// A third window, for the EFI System Partition the host mounts as `vfat`: opened by GPT
    /// number (refused when it is the root's or overlaps it), size in bytes.
    pub open_aux_partition: fn(number: u32) -> Result<u64, &'static str>,
    pub close_aux_partition: fn(),
    pub aux_read: fn(offset: u64, buf: &mut [u8]) -> Result<(), &'static str>,
    pub aux_write: fn(offset: u64, data: &[u8]) -> Result<(), &'static str>,
    /// The drive's power-state table into the array; `(count, APST supported)`.
    pub power_states: fn(&mut [akuma_power::disk::PowerState; 32]) -> Option<(u8, bool)>,
    /// APST on after `idle_ms` (the state it ends in) or off (`0`, `None`).
    pub set_apst: fn(idle_ms: u32) -> Result<Option<u8>, &'static str>,
}

static NVME: Registered<Nvme> = Registered::new("no NVMe driver registered");

/// Install the NVMe driver. Idempotent by `Registered`'s contract.
pub fn register_nvme(driver: Nvme) {
    NVME.register(driver);
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_init() -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.init)())
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_open_partition(number: u32) -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.open_partition)(number))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_read_bytes(offset: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    #[cfg(feature = "power-stats")]
    crate::diskstat::note(akuma_power::disk::Op::Read, offset, buf.len());
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.read_bytes)(offset, buf))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_write_bytes(offset: u64, data: &[u8]) -> Result<(), &'static str> {
    #[cfg(feature = "power-stats")]
    crate::diskstat::note(akuma_power::disk::Op::Write, offset, data.len());
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.write_bytes)(offset, data))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_flush() -> Result<(), &'static str> {
    #[cfg(feature = "power-stats")]
    crate::diskstat::note(akuma_power::disk::Op::Flush, 0, 0);
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.flush)())
}

/// The drive's power-state table; `None` without a driver or a table.
pub fn nvme_power_states(out: &mut [akuma_power::disk::PowerState; 32]) -> Option<(u8, bool)> {
    NVME.get().and_then(|d| (d.power_states)(out))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_set_apst(idle_ms: u32) -> Result<Option<u8>, &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.set_apst)(idle_ms))
}

pub fn nvme_shutdown() {
    if let Some(d) = NVME.get() {
        (d.shutdown)();
    }
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_open_guest_partition(number: u32) -> Result<u64, &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.open_guest_partition)(number))
}

pub fn nvme_close_guest_partition() {
    if let Some(d) = NVME.get() {
        (d.close_guest_partition)();
    }
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_open_aux_partition(number: u32) -> Result<u64, &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.open_aux_partition)(number))
}

pub fn nvme_close_aux_partition() {
    if let Some(d) = NVME.get() {
        (d.close_aux_partition)();
    }
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_aux_read(offset: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.aux_read)(offset, buf))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_aux_write(offset: u64, data: &[u8]) -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.aux_write)(offset, data))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_guest_read(offset: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.guest_read)(offset, buf))
}

/// # Errors
/// The driver's, or [`NO_DRIVER`].
pub fn nvme_guest_write(offset: u64, data: &[u8]) -> Result<(), &'static str> {
    NVME.get().map_or(Err(NO_DRIVER), |d| (d.guest_write)(offset, data))
}

/// Key events: `/dev/input/kbd0`.
///
/// Every press and release from the i8042 and USB keyboards as evdev codes (`akuma-keys`). The
/// console's byte stream is the other half of the same keys. Registered by whichever keyboard
/// driver is built; the first registration wins.
#[derive(Clone, Copy)]
pub struct KeyEvents {
    /// A keyboard came up: `/dev/input/kbd0` exists.
    pub present: fn() -> bool,
    /// A `/dev/input/kbd0` read would not block.
    pub pending: fn() -> bool,
    /// `read(2)` on `/dev/input/kbd0`: whole records, or `EAGAIN`.
    pub dev_read: fn(buf: u64, len: usize) -> u64,
}

static KEY_EVENTS: Registered<KeyEvents> = Registered::new("no key-event driver registered");

/// Install the key-event source. Idempotent by `Registered`'s contract.
pub fn register_key_events(driver: KeyEvents) {
    KEY_EVENTS.register(driver);
}

#[must_use]
pub fn key_events_present() -> bool {
    KEY_EVENTS.get().is_some_and(|d| (d.present)())
}

#[must_use]
pub fn key_events_pending() -> bool {
    KEY_EVENTS.get().is_some_and(|d| (d.pending)())
}

/// `ENODEV` without a driver; `open` refuses the node while [`key_events_present`] is false.
#[must_use]
pub fn key_events_dev_read(buf: u64, len: usize) -> u64 {
    KEY_EVENTS.get().map_or(crate::fd::errno::ENODEV, |d| (d.dev_read)(buf, len))
}

/// Keyboard: the i8042 (PS/2, or the firmware's USB legacy emulation of one), one of the
/// console's three input sources (`input`).
#[derive(Clone, Copy)]
pub struct Keyboard {
    /// Probe and enable the controller; `false` when there is none.
    pub init: fn() -> bool,
    pub getb: fn() -> Option<u8>,
    pub has_byte: fn() -> bool,
}

static KEYBOARD: Registered<Keyboard> = Registered::new("no keyboard driver registered");

/// Install the keyboard driver. Idempotent by `Registered`'s contract.
pub fn register_keyboard(driver: Keyboard) {
    KEYBOARD.register(driver);
}

#[must_use]
pub fn keyboard_init() -> bool {
    KEYBOARD.get().is_some_and(|d| (d.init)())
}

#[must_use]
pub fn keyboard_getb() -> Option<u8> {
    KEYBOARD.get().and_then(|d| (d.getb)())
}

#[must_use]
pub fn keyboard_has_byte() -> bool {
    KEYBOARD.get().is_some_and(|d| (d.has_byte)())
}

/// What a driver may use of the machine half.
pub mod services {
    /// The VFS's view of driver-owned device nodes.
    pub mod vfs {
        pub use akuma_vfs_glue::{set_kvm_present, set_mixer_present, set_wifi_present};
    }
    /// The EGA text line, the output of last resort before any console exists.
    pub mod boot {
        pub use crate::multiboot2::{ega_text, framebuffer_window};
        /// The boot command line as kept by `boot::keep_cmdline` (`""` before it), for
        /// a driver's own debug tokens.
        pub use akuma_params::line as cmdline;
    }
    /// `/dev/fb0`'s registration (the display driver offers its framebuffer there).
    pub mod fbdev {
        pub use crate::fbdev::register;
    }
    /// `/dev/gpu0`'s registration (the GPU driver offers its BARs to a userspace driver).
    pub mod gpudev {
        pub use crate::gpudev::register;
    }
    /// The framebuffer console's pointer cell and `/dev/fb0`'s geometry (the touchpad
    /// maps motion onto the screen).
    pub mod display {
        pub use crate::drivers::{fb_mouse, fb_region, fb_set_pointer};
        pub use crate::fbdev::geometry;
    }
    /// Reading a firmware file off the root filesystem.
    pub mod fs {
        pub use crate::fs::{SDA1_OFFSET, mbr_looks_right, metadata, read_at, resolve_symlinks};
    }
    pub mod errno {
        pub use crate::fd::errno::{
            E2BIG, EAGAIN, EBADF, EBUSY, EEXIST, EFAULT, EINTR, EINVAL, EIO, EMFILE, ENODEV,
            ENOENT, ENOMEM, ENOTTY, EOPNOTSUPP, ESRCH,
        };
    }
    /// The fd table's view a driver needs: `O_CLOEXEC` and an eventfd's identity.
    pub mod fd {
        pub use crate::fd::eventfd_id_of;
        pub mod open_flags {
            pub use crate::fd::open_flags::O_CLOEXEC;
        }
    }
    /// User mappings of physical frames (the hypervisor's guest RAM and run pages).
    pub mod mm {
        pub use crate::mm::{mmap_frames, remap_user_to_phys};
    }
    /// A guest disk on an NVMe partition (through the NVMe class: absent without its driver).
    pub mod nvme {
        pub use crate::drivers::{
            nvme_close_guest_partition as close_guest_partition, nvme_flush as flush,
            nvme_guest_read as guest_read, nvme_guest_write as guest_write,
            nvme_open_guest_partition as open_guest_partition,
        };
    }
    pub mod phys {
        pub use crate::phys::{FreshFrame, KERNEL_VMA};
    }
    /// Cores: which one, how many, waking and starting them, the BKL window.
    pub mod smp {
        pub use crate::smp::{
            bkl_drop_window, bkl_window_close, bkl_window_open, cpu_index, ensure_started, is_deferred, kick_core, online_cpus,
            MAX_CPUS,
        };
        pub use crate::shootdown::masked_wait_assist;
    }
    pub mod input {
        pub use crate::input::note_input;
    }
    /// Where platform events (brightness keys, lid) go.
    pub mod power {
        pub use crate::power::platform_event;
    }
    pub mod machine {
        pub use crate::machine::Physmap;
    }
    pub mod net {
        pub use crate::net::{rng_fill_checked, uptime_us, wake_netpoll};
    }
    pub mod paging {
        pub use crate::paging::map_device_window;
    }
    pub mod polltime {
        pub use crate::polltime::{spin_us, ticks_ms, tsc, tsc_hz};
    }
    pub mod uaccess {
        pub use crate::uaccess::{read_bytes, read_val, write_bytes, write_val};
    }
    pub mod lapic {
        pub use crate::lapic::{arm_oneshot_in_us, tsc_hz, tsc_uptime_us, US_PER_TICK_TARGET};
    }
    pub mod pci {
        pub use crate::pci::{
            config_space, enable, enable_bridges_above, enable_full, find_class, for_each, Device,
            map_bar_window, probe_bar_size, quiesce, quiesce_xhci_controllers,
            read_u16_config, write_u16_config,
        };
    }
    pub mod sched {
        pub use crate::sched::{
            affinity_of, allow_tick, block_until_deadline, fpu_restore_live, fpu_save_live,
            halted_tsc, is_blocked, repin_current, reserve_cores, spawn_daemon, spawn_daemon_large, spawn_daemon_on,
            spawn_daemon_on_large, unpin_current,
            wake, yield_now, FxArea,
        };
    }
    pub mod serial {
        pub use crate::serial::{put_dec, put_hex, put_hexn, puts};
    }
    pub mod usermode {
        pub use crate::usermode::current_process;
    }
}
