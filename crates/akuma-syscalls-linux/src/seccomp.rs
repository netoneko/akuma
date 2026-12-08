// SPDX-License-Identifier: BSD-2-Clause
//! Linux seccomp and prctl wire ABI for the two native 64-bit targets.

pub const SET_MODE_FILTER: u32 = 1;
pub const GET_ACTION_AVAIL: u32 = 2;
/// `SECCOMP_SET_MODE_FILTER` flags.
pub mod filter_flag {
    /// Install on every thread of the group; fail with the id of a thread whose chain differs.
    pub const TSYNC: u32 = 1 << 0;
    /// Log every non-allow action. Logging only; accepted and ignored here.
    pub const LOG: u32 = 1 << 1;
    /// Do not enable speculative-store-bypass mitigation. Accepted and ignored here.
    pub const SPEC_ALLOW: u32 = 1 << 2;
    /// Return a user-notification listener fd. Not supported.
    pub const NEW_LISTENER: u32 = 1 << 3;
    /// With `TSYNC`: fail with `ESRCH` instead of a thread id.
    pub const TSYNC_ESRCH: u32 = 1 << 4;
    /// Killable wait for a listener's reply. Not supported.
    pub const WAIT_KILLABLE_RECV: u32 = 1 << 5;
}
pub const MODE_FILTER: u64 = 2;

pub const PR_GET_SECCOMP: i32 = 21;
pub const PR_SET_SECCOMP: i32 = 22;
pub const PR_SET_NO_NEW_PRIVS: i32 = 38;
pub const PR_GET_NO_NEW_PRIVS: i32 = 39;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SockFprog {
    pub len: u16,
    pub padding: [u8; 6],
    pub filter: u64,
}

akuma_pod::pod!(SockFprog {
    len: u16,
    padding: [u8; 6],
    filter: u64
});

const _: () = {
    assert!(core::mem::size_of::<SockFprog>() == 16);
    assert!(core::mem::offset_of!(SockFprog, filter) == 8);
};
