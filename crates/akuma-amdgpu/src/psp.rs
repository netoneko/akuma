//! The PSP (MP0 14.0.x) kernel-mode ring: how a driver hands the security processor
//! firmware to load.
//!
//! The sOS (the PSP's trusted OS) is already running on an APU: the platform firmware
//! started it. A driver creates one ring in GPU memory through the C2PMSG mailbox, then
//! submits 64-byte frames, each pointing at a 1 KiB command buffer and a fence; the PSP
//! answers in the command buffer's response area and writes the frame's fence value.
//!
//! From AMD's `psp_v14_0.c` (ring create/destroy, write pointer), `amdgpu_psp.c`
//! (`psp_cmd_submit_buf`, `psp_ring_cmd_submit`, `psp_load_toc`, `psp_tmr_init`,
//! `psp_prep_tmr_cmd_buf`, `psp_rlc_autoload_start`), `amdgpu_psp.h` and `psp_gfx_if.h`
//! (command ids, layouts, masks), all MIT, via OpenBSD's import. On an x86 APU the HDP flush
//! and invalidate around these accesses are no-ops (`amdgpu_device_{flush,invalidate}_hdp`),
//! so the caller's [`Vram`] only needs a store fence.

use crate::Regs;

/// `C2PMSG_n` is dword `mp0_base + 64 + n` (`mp_14_0` offsets, MP0 segment 0).
#[must_use]
pub const fn c2pmsg(mp0_base: u32, n: u32) -> u32 {
    mp0_base + 64 + n
}

/// Mailbox registers.
pub const MSG_RING_CMD: u32 = 64;
pub const MSG_RING_WPTR: u32 = 67;
pub const MSG_RING_ADDR_LO: u32 = 69;
pub const MSG_RING_ADDR_HI: u32 = 70;
pub const MSG_RING_SIZE: u32 = 71;
pub const MSG_SOS_VERSION: u32 = 81;

/// `GFX_FLAG_RESPONSE` and the two masks `MBOX_TOS_{READY,RESP}_MASK` combine.
pub const RESPONSE_FLAG: u32 = 0x8000_0000;
pub const STATUS_MASK: u32 = 0x0000_ffff;
const MBOX_MASK: u32 = RESPONSE_FLAG | STATUS_MASK;

/// `PSP_RING_TYPE__KM`; ring create writes it `<< 16` (`GFX_CTRL_CMD_ID_INIT_GPCOM_RING`).
pub const RING_TYPE_KM: u32 = 2;
/// `GFX_CTRL_CMD_ID_DESTROY_RINGS`.
pub const CTRL_DESTROY_RINGS: u32 = 0x0003_0000;

/// `psp_gfx_cmd_id`.
pub const CMD_SETUP_TMR: u32 = 0x05;
pub const CMD_LOAD_IP_FW: u32 = 0x06;
pub const CMD_LOAD_TOC: u32 = 0x20;
pub const CMD_AUTOLOAD_RLC: u32 = 0x21;

/// **The only commands this driver ever sends the PSP.**
///
/// Every one of them loads something into
/// memory (the TMR, VRAM) that a reset erases; none writes the SPI flash or the VBIOS. Flash
/// updates are a different command family and the bootloader mailbox, neither of which this
/// driver may reach: [`Psp::submit`] refuses any other id ([`Error::Forbidden`]) before it
/// touches the ring, and [`mailbox_write_allowed`] fences the mailbox registers.
pub const ALLOWED_COMMANDS: [u32; 4] = [CMD_SETUP_TMR, CMD_LOAD_IP_FW, CMD_LOAD_TOC, CMD_AUTOLOAD_RLC];

/// Mailbox registers this driver writes: the ring's command, write pointer, address and size.
pub const WRITABLE_MAILBOX: [u32; 5] = [MSG_RING_CMD, MSG_RING_WPTR, MSG_RING_ADDR_LO, MSG_RING_ADDR_HI, MSG_RING_SIZE];
/// The C2PMSG block, `C2PMSG_0..C2PMSG_127`.
pub const MAILBOX_REGS: u32 = 128;

/// May a register write land at dword `index`?
///
/// Everything outside MP0's mailbox block is
/// another IP's business; inside it, only the ring registers ([`WRITABLE_MAILBOX`]). The
/// bootloader's mailbox (`C2PMSG_35`/`36`, where the PSP takes firmware and flash images) and
/// every other C2PMSG register are refused, so no write through this driver's register access
/// can start a PSP bootloader or flash operation.
#[must_use]
pub fn mailbox_write_allowed(mp0_base: u32, index: u32) -> bool {
    let Some(n) = index.checked_sub(c2pmsg(mp0_base, 0)) else { return true };
    n >= MAILBOX_REGS || WRITABLE_MAILBOX.contains(&n)
}

/// Sizes and alignment (`amdgpu_psp.h`; the ring size is the driver's choice, 64 KiB).
pub const RING_BYTES: u32 = 0x1_0000;
pub const CMD_BUF_BYTES: u64 = 0x1000;
pub const FENCE_BYTES: u64 = 0x1000;
pub const FW_BUF_BYTES: u64 = 0x10_0000;
pub const TMR_ALIGN: u64 = 0x10_0000;

/// `psp_gfx_cmd_resp` is 1 KiB: `cmd_id` at 8, the command union at 28, the response at 864.
pub const CMD_RESP_BYTES: usize = 1024;
const CMD_ID: usize = 8;
const CMD: usize = 28;
const RESP: usize = 864;
/// `psp_gfx_rb_frame` is 64 bytes.
pub const FRAME_BYTES: usize = 64;

/// Byte access to VRAM at offsets from its start, through the CPU's BAR.
pub trait Vram {
    fn write(&mut self, offset: u64, bytes: &[u8]);
    fn read(&mut self, offset: u64, out: &mut [u8]);
    /// Order every earlier write before the next register write (a store fence: the BAR
    /// is write-combining).
    fn fence(&mut self);
}

/// Where the driver's PSP structures live, as VRAM offsets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    pub ring: u64,
    pub cmd: u64,
    pub fence: u64,
    /// The firmware staging buffer (`fw_pri`), [`FW_BUF_BYTES`].
    pub fw: u64,
}

/// How a VRAM offset is named to the PSP.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Addressing {
    /// The GPU's address of VRAM offset 0 (`FB_LOCATION_BASE << 24`).
    pub mc_base: u64,
    /// The system physical address of VRAM offset 0 (`FB_OFFSET << 24` on an APU).
    pub sys_base: u64,
}

/// The mailbox's state, read without changing anything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub sos_version: u32,
    pub ring_cmd: u32,
    pub wptr: u32,
    pub ring_addr: u64,
    pub ring_size: u32,
}

impl State {
    /// The sOS answers a ring create (bit 31 set, status 0).
    #[must_use]
    pub const fn ready(&self) -> bool {
        self.ring_cmd & MBOX_MASK == RESPONSE_FLAG
    }
}

/// Read the mailbox.
pub fn state(regs: &mut impl Regs, mp0_base: u32) -> State {
    let mut r = |n| regs.read(c2pmsg(mp0_base, n));
    State {
        sos_version: r(MSG_SOS_VERSION),
        ring_cmd: r(MSG_RING_CMD),
        wptr: r(MSG_RING_WPTR),
        ring_addr: u64::from(r(MSG_RING_ADDR_LO)) | (u64::from(r(MSG_RING_ADDR_HI)) << 32),
        ring_size: r(MSG_RING_SIZE),
    }
}

/// The PSP's answer to a command (`psp_gfx_resp`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Resp {
    pub status: u32,
    pub fw_addr: u64,
    pub tmr_size: u32,
}

/// What went wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The sOS is not running (C2PMSG_81 reads 0).
    NoSos,
    /// The mailbox did not show ready before a ring create; the register's value.
    NotReady(u32),
    /// A ring already exists (C2PMSG_71 nonzero); destroying someone else's ring is the
    /// caller's explicit choice, never automatic.
    RingExists(u32),
    /// The ring create or destroy was not acknowledged; the register's value.
    NoAck(u32),
    /// A command's fence never arrived.
    Timeout { cmd_id: u32, fence: u32, seen: u32 },
    /// The PSP answered with a nonzero status.
    Status { cmd_id: u32, status: u32 },
    /// The write pointer the PSP reports is not on a frame boundary inside the ring.
    BadWptr(u32),
    /// Firmware larger than the staging buffer, or empty.
    BadSize(usize),
    /// An address the PSP requires 4 KiB- (or TMR-) aligned is not.
    Unaligned(u64),
    /// A command outside [`ALLOWED_COMMANDS`]; nothing was written.
    Forbidden(u32),
}

/// A command buffer, encoded.
#[must_use]
pub fn encode(cmd_id: u32, words: &[u32]) -> [u8; CMD_RESP_BYTES] {
    let mut b = [0u8; CMD_RESP_BYTES];
    b[CMD_ID..CMD_ID + 4].copy_from_slice(&cmd_id.to_le_bytes());
    for (i, w) in words.iter().enumerate() {
        b[CMD + i * 4..CMD + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    b
}

const fn lo(v: u64) -> u32 {
    v as u32
}
const fn hi(v: u64) -> u32 {
    (v >> 32) as u32
}

/// `LOAD_TOC`: `psp_gfx_cmd_load_toc { addr_lo, addr_hi, size }`.
#[must_use]
pub fn cmd_load_toc(mc: u64, size: u32) -> [u8; CMD_RESP_BYTES] {
    encode(CMD_LOAD_TOC, &[lo(mc), hi(mc), size])
}

/// `SETUP_TMR`: `{ buf_lo, buf_hi, size, flags, sys_lo, sys_hi }`, flags `virt_phy_addr`
/// (bit 1): the driver passes both the GPU and the system physical address.
#[must_use]
pub fn cmd_setup_tmr(mc: u64, sys: u64, size: u32) -> [u8; CMD_RESP_BYTES] {
    encode(CMD_SETUP_TMR, &[lo(mc), hi(mc), size, 1 << 1, lo(sys), hi(sys)])
}

/// `LOAD_IP_FW`: `{ addr_lo, addr_hi, size, fw_type }`.
#[must_use]
pub fn cmd_load_ip_fw(mc: u64, size: u32, fw_type: u32) -> [u8; CMD_RESP_BYTES] {
    encode(CMD_LOAD_IP_FW, &[lo(mc), hi(mc), size, fw_type])
}

/// `AUTOLOAD_RLC`: no arguments.
#[must_use]
pub fn cmd_autoload_rlc() -> [u8; CMD_RESP_BYTES] {
    encode(CMD_AUTOLOAD_RLC, &[])
}

/// A ring frame: `{ cmd_lo, cmd_hi, cmd_size (0), fence_lo, fence_hi, fence_value, ... }`.
#[must_use]
pub fn frame(cmd_mc: u64, fence_mc: u64, fence_value: u32) -> [u8; FRAME_BYTES] {
    let mut f = [0u8; FRAME_BYTES];
    for (i, w) in [lo(cmd_mc), hi(cmd_mc), 0, lo(fence_mc), hi(fence_mc), fence_value].iter().enumerate() {
        f[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    f
}

/// The response area of a command buffer.
#[must_use]
pub fn decode_resp(b: &[u8; CMD_RESP_BYTES]) -> Resp {
    let w = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    Resp {
        status: w(RESP),
        fw_addr: u64::from(w(RESP + 8)) | (u64::from(w(RESP + 12)) << 32),
        tmr_size: w(RESP + 16),
    }
}

/// The write pointer after one frame (dwords, modulo the ring), and the byte offset of the
/// frame to fill, from the pointer the PSP reports (`psp_ring_cmd_submit`).
///
/// # Errors
/// A pointer off a frame boundary or past the ring.
pub fn next_frame(wptr: u32, ring_bytes: u32) -> Result<(u32, u64), Error> {
    let ring_dw = ring_bytes / 4;
    let frame_dw = (FRAME_BYTES / 4) as u32;
    let at = wptr % ring_dw;
    if wptr >= ring_dw || !at.is_multiple_of(frame_dw) {
        return Err(Error::BadWptr(wptr));
    }
    Ok(((at + frame_dw) % ring_dw, u64::from(at) * 4))
}

/// Poll `reg` until `value & mask == want`, up to `timeout_us`.
fn wait(regs: &mut impl Regs, reg: u32, mask: u32, want: u32, timeout_us: u32) -> Result<u32, u32> {
    let mut waited = 0;
    loop {
        let v = regs.read(reg);
        if v & mask == want {
            return Ok(v);
        }
        if waited >= timeout_us {
            return Err(v);
        }
        regs.delay_us(100);
        waited += 100;
    }
}

/// One driver's conversation with the PSP.
pub struct Psp<'a, R: Regs, V: Vram> {
    pub regs: &'a mut R,
    pub vram: &'a mut V,
    pub mp0_base: u32,
    pub layout: Layout,
    pub addr: Addressing,
    /// The last fence value used; the next command uses one more.
    pub fence_value: u32,
    /// How long a command may take, in microseconds (`psp_timeout`: 20000 polls of 60-100 us).
    pub timeout_us: u32,
}

impl<R: Regs, V: Vram> Psp<'_, R, V> {
    fn mc(&self, offset: u64) -> u64 {
        self.addr.mc_base + offset
    }

    /// Create the kernel-mode ring at `layout.ring` (`psp_v14_0_ring_create`).
    ///
    /// # Errors
    /// No sOS, an existing ring, a mailbox that never shows ready, or no acknowledgement.
    pub fn create_ring(&mut self) -> Result<(), Error> {
        let s = state(self.regs, self.mp0_base);
        if s.sos_version == 0 {
            return Err(Error::NoSos);
        }
        if s.ring_size != 0 {
            return Err(Error::RingExists(s.ring_size));
        }
        let cmd = c2pmsg(self.mp0_base, MSG_RING_CMD);
        wait(self.regs, cmd, MBOX_MASK, RESPONSE_FLAG, self.timeout_us).map_err(Error::NotReady)?;
        // A fresh ring and fence: zeroes, so no stale frame or fence value is read.
        let zero = [0u8; 4096];
        for at in (0..u64::from(RING_BYTES)).step_by(zero.len()) {
            self.vram.write(self.layout.ring + at, &zero);
        }
        self.vram.write(self.layout.fence, &zero);
        self.vram.fence();
        let ring_mc = self.mc(self.layout.ring);
        self.regs.write(c2pmsg(self.mp0_base, MSG_RING_ADDR_LO), lo(ring_mc));
        self.regs.write(c2pmsg(self.mp0_base, MSG_RING_ADDR_HI), hi(ring_mc));
        self.regs.write(c2pmsg(self.mp0_base, MSG_RING_SIZE), RING_BYTES);
        self.regs.write(cmd, RING_TYPE_KM << 16);
        // "there might be handshake issue with hardware which needs delay" (psp_v14_0.c).
        self.regs.delay_us(20_000);
        wait(self.regs, cmd, MBOX_MASK, RESPONSE_FLAG, self.timeout_us).map_err(Error::NoAck)?;
        self.fence_value = 0;
        Ok(())
    }

    /// Continue on a ring an earlier run of this driver created: the mailbox names our
    /// ring's address and size, so take the fence value from fence memory. `Ok(false)`
    /// when there is no ring yet.
    ///
    /// # Errors
    /// A ring that is not ours ([`Error::RingExists`]).
    pub fn adopt(&mut self) -> Result<bool, Error> {
        let s = state(self.regs, self.mp0_base);
        if s.ring_size == 0 {
            return Ok(false);
        }
        if s.ring_addr != self.mc(self.layout.ring) || s.ring_size != RING_BYTES {
            return Err(Error::RingExists(s.ring_size));
        }
        let mut v = [0u8; 4];
        self.vram.read(self.layout.fence, &mut v);
        self.fence_value = u32::from_le_bytes(v);
        Ok(true)
    }

    /// Destroy every ring (`psp_v14_0_ring_stop`). Only on the caller's explicit request.
    ///
    /// # Errors
    /// No acknowledgement.
    pub fn destroy_rings(&mut self) -> Result<(), Error> {
        let cmd = c2pmsg(self.mp0_base, MSG_RING_CMD);
        self.regs.write(cmd, CTRL_DESTROY_RINGS);
        self.regs.delay_us(20_000);
        wait(self.regs, cmd, MBOX_MASK, RESPONSE_FLAG, self.timeout_us).map_err(Error::NoAck)?;
        Ok(())
    }

    /// Submit one command and wait for its fence (`psp_cmd_submit_buf`).
    ///
    /// # Errors
    /// A bad write pointer, a timeout, or a nonzero status.
    pub fn submit(&mut self, cmd: &[u8; CMD_RESP_BYTES]) -> Result<Resp, Error> {
        let cmd_id = u32::from_le_bytes([cmd[CMD_ID], cmd[CMD_ID + 1], cmd[CMD_ID + 2], cmd[CMD_ID + 3]]);
        if !ALLOWED_COMMANDS.contains(&cmd_id) {
            return Err(Error::Forbidden(cmd_id));
        }
        let mut buf = [0u8; 4096];
        buf[..CMD_RESP_BYTES].copy_from_slice(cmd);
        self.vram.write(self.layout.cmd, &buf);
        let wptr_reg = c2pmsg(self.mp0_base, MSG_RING_WPTR);
        let (next, at) = next_frame(self.regs.read(wptr_reg), RING_BYTES)?;
        self.fence_value = self.fence_value.wrapping_add(1);
        let value = self.fence_value;
        let f = frame(self.mc(self.layout.cmd), self.mc(self.layout.fence), value);
        self.vram.write(self.layout.ring + at, &f);
        self.vram.fence();
        self.regs.write(wptr_reg, next);
        let mut waited = 0;
        loop {
            let mut v = [0u8; 4];
            self.vram.read(self.layout.fence, &mut v);
            let seen = u32::from_le_bytes(v);
            if seen == value {
                break;
            }
            if waited >= self.timeout_us {
                return Err(Error::Timeout { cmd_id, fence: value, seen });
            }
            self.regs.delay_us(100);
            waited += 100;
        }
        let mut back = [0u8; CMD_RESP_BYTES];
        self.vram.read(self.layout.cmd, &mut back);
        let resp = decode_resp(&back);
        if resp.status != 0 {
            return Err(Error::Status { cmd_id, status: resp.status });
        }
        Ok(resp)
    }

    /// Copy firmware into the staging buffer (`psp_copy_fw`: zeroed, then copied).
    fn stage(&mut self, bytes: &[u8]) -> Result<u64, Error> {
        if bytes.is_empty() || bytes.len() as u64 > FW_BUF_BYTES {
            return Err(Error::BadSize(bytes.len()));
        }
        let zero = [0u8; 4096];
        let used = (bytes.len() as u64).div_ceil(4096) * 4096;
        for at in (0..used).step_by(zero.len()) {
            self.vram.write(self.layout.fw + at, &zero);
        }
        self.vram.write(self.layout.fw, bytes);
        self.vram.fence();
        Ok(self.mc(self.layout.fw))
    }

    /// `LOAD_TOC`; the answer is the TMR size the PSP needs.
    ///
    /// # Errors
    /// As [`Self::submit`], or a TOC that does not fit the staging buffer.
    pub fn load_toc(&mut self, toc: &[u8]) -> Result<u32, Error> {
        let mc = self.stage(toc)?;
        Ok(self.submit(&cmd_load_toc(mc, toc.len() as u32))?.tmr_size)
    }

    /// `SETUP_TMR` for `size` bytes at VRAM offset `offset`.
    ///
    /// # Errors
    /// As [`Self::submit`], or a TMR not on a [`TMR_ALIGN`] boundary.
    pub fn setup_tmr(&mut self, offset: u64, size: u32) -> Result<Resp, Error> {
        if !offset.is_multiple_of(TMR_ALIGN) {
            return Err(Error::Unaligned(offset));
        }
        self.submit(&cmd_setup_tmr(self.mc(offset), self.addr.sys_base + offset, size))
    }

    /// `LOAD_IP_FW` for one piece.
    ///
    /// # Errors
    /// As [`Self::submit`], or a piece that does not fit the staging buffer.
    pub fn load_ip_fw(&mut self, fw_type: u32, bytes: &[u8]) -> Result<Resp, Error> {
        let mc = self.stage(bytes)?;
        self.submit(&cmd_load_ip_fw(mc, bytes.len() as u32, fw_type))
    }

    /// `AUTOLOAD_RLC`: every graphics piece is in; the RLC starts the rest.
    ///
    /// # Errors
    /// As [`Self::submit`].
    pub fn autoload_rlc(&mut self) -> Result<Resp, Error> {
        self.submit(&cmd_autoload_rlc())
    }
}
