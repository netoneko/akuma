//! The admin queue: commands, completions and the async event queue.
//!
//! Entry layouts follow `ena_admin_defs.h` and `ena_common_defs.h` (revision
//! `77facd6719172a5f39ea5c810b126a8b40b7e4fe`): every entry is 64 bytes —
//! sixteen little-endian words. Word 0 of a submission carries
//! `command_id[15:0] | opcode[23:16] | flags[31:24]`; word 0 of a completion
//! carries `command[15:0] | status[23:16] | flags[31:24]` with the phase bit in
//! `flags[0]`. The driver is single-outstanding-command, so `command_id` is a
//! rolling counter and a completion is matched by id *and* phase.
//!
//! Everything here is word-array arithmetic over [`mem::DmaMem`]; there is no
//! pointer, no alloc, no `unsafe`.


use crate::mem::DmaMem;

/// Bytes per admin/AENQ entry.
pub const ENTRY_BYTES: usize = 64;
pub const ENTRY_WORDS: usize = ENTRY_BYTES / 4;

/// `enum ena_admin_aq_opcode`.
pub mod opcode {
    pub const CREATE_SQ: u8 = 1;
    pub const DESTROY_SQ: u8 = 2;
    pub const CREATE_CQ: u8 = 3;
    pub const DESTROY_CQ: u8 = 4;
    pub const GET_FEATURE: u8 = 8;
    pub const SET_FEATURE: u8 = 9;
    pub const GET_STATS: u8 = 11;
}

/// `enum ena_admin_aq_completion_status`.
pub mod status {
    pub const SUCCESS: u8 = 0;
    pub const RESOURCE_ALLOCATION_FAILURE: u8 = 1;
    pub const BAD_OPCODE: u8 = 2;
    pub const UNSUPPORTED_OPCODE: u8 = 3;
    pub const MALFORMED_REQUEST: u8 = 4;
    /// Detail lands in the completion's `extended_status`.
    pub const ILLEGAL_PARAMETER: u8 = 5;
    pub const UNKNOWN_ERROR: u8 = 6;
    pub const RESOURCE_BUSY: u8 = 7;
}

/// AQ submission flags (word 0 byte 3).
pub const FLAG_PHASE: u32 = 1 << 0;
/// `ctrl_data`: `control_buffer` (words 1-3) is valid.
pub const FLAG_CTRL_DATA: u32 = 1 << 1;
/// `ctrl_data_indirect`: the control buffer lists pages. Never set here —
/// every control payload this driver sends fits one 64-byte-granular buffer.
pub const FLAG_CTRL_DATA_INDIRECT: u32 = 1 << 2;

/// `enum ena_admin_aq_feature_id`.
pub mod feature {
    pub const DEVICE_ATTRIBUTES: u8 = 1;
    pub const MAX_QUEUES_NUM: u8 = 2;
    pub const HW_HINTS: u8 = 3;
    pub const LLQ: u8 = 4;
    pub const EXTRA_PROPERTIES_STRINGS: u8 = 5;
    pub const EXTRA_PROPERTIES_FLAGS: u8 = 6;
    pub const MAX_QUEUES_EXT: u8 = 7;
    pub const RSS_HASH_FUNCTION: u8 = 10;
    pub const STATELESS_OFFLOAD_CONFIG: u8 = 11;
    pub const RSS_INDIRECTION_TABLE_CONFIG: u8 = 12;
    pub const MTU: u8 = 14;
    pub const RSS_HASH_INPUT: u8 = 18;
    pub const INTERRUPT_MODERATION: u8 = 20;
    pub const AENQ_CONFIG: u8 = 26;
    pub const LINK_CONFIG: u8 = 27;
    pub const HOST_ATTR_CONFIG: u8 = 28;
    pub const PHC_CONFIG: u8 = 29;
}

/// `get_set_feature_common_desc.flags`: 0x1 = *current value*. The device
/// also accepts 0x3 = *default*; the driver only ever asks for current.
pub const FEATURE_SELECT_CURRENT: u32 = 0x1;

/// `enum ena_admin_placement_policy`.
pub const PLACEMENT_HOST: u8 = 1;
/// Low-latency queue (descriptors in device memory) — out of scope, per the
/// AWS_ENA_DRIVER first milestone.
pub const PLACEMENT_DEVICE: u8 = 3;

/// `enum ena_admin_sq_direction`.
pub const SQ_DIRECTION_TX: u8 = 1;
pub const SQ_DIRECTION_RX: u8 = 2;

/// `enum ena_admin_completion_policy`: a completion for every descriptor.
pub const COMPLETION_POLICY_DESC: u8 = 0;

// ---------------------------------------------------------------------------
// Submission entries
// ---------------------------------------------------------------------------

/// Common four-byte header for all admin submissions.
pub struct Submission {
    pub command_id: u16,
    pub opcode: u8,
    pub flags: u32,
}

/// Write the common header and the command-specific body, clearing unused words.
pub fn write_submission(
    mem: &mut dyn DmaMem,
    slot: usize,
    sub: &Submission,
    body: &[u32],
) {
    let base = slot * ENTRY_BYTES;
    let w0 = u32::from(sub.command_id)
        | u32::from(sub.opcode) << 16
        | ((sub.flags & 0xff) << 24);
    mem.set32(base, w0);
    for i in 0..ENTRY_WORDS - 1 {
        mem.set32(base + 4 + i * 4, body.get(i).copied().unwrap_or(0));
    }
}

// ---------------------------------------------------------------------------
// Completions
// ---------------------------------------------------------------------------

/// One parsed admin completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcqEntry {
    pub command_id: u16,
    pub status: u8,
    pub phase: bool,
    pub extended_status: u16,
    /// Which submission entry the device consumed (informational).
    pub sq_head_indx: u16,
    /// The 14 response words, copied verbatim from the entry.
    pub response: [u32; 14],
}

impl AcqEntry {
    /// Read the completion at `slot`, if its phase bit matches `phase`.
    pub fn read(mem: &dyn DmaMem, slot: usize, phase: bool) -> Option<Self> {
        let base = slot * ENTRY_BYTES;
        let w0 = mem.get32(base);
        if (w0 >> 24) & 0x1 != u32::from(phase) {
            return None;
        }
        let mut response = [0u32; 14];
        for (i, r) in response.iter_mut().enumerate() {
            *r = mem.get32(base + 8 + i * 4);
        }
        let w1 = mem.get32(base + 4);
        Some(Self {
            command_id: (w0 & 0xffff) as u16,
            status: ((w0 >> 16) & 0xff) as u8,
            phase,
            extended_status: (w1 & 0xffff) as u16,
            sq_head_indx: (w1 >> 16) as u16,
            response,
        })
    }
}

// ---------------------------------------------------------------------------
// Command payloads (inline words, after the fixed header)
// ---------------------------------------------------------------------------

/// GET_FEATURE / SET_FEATURE descriptor (submission word 4):
/// `flags[1:0]=select | feature_id[15:8] | feature_version[23:16]`.
#[must_use]
pub const fn feature_common(flags: u32, feature_id: u8, feature_version: u8) -> u32 {
    (flags & 0xff) | ((feature_id as u32) << 8) | ((feature_version as u32) << 16)
}

/// CREATE_SQ payload, submission words 1-6.
///
/// Layout (`ena_admin_aq_create_sq_cmd`, bytes 4-24 of the entry):
/// byte 4 direction<<5, byte 6 placement[3:0]|completion[6:4], byte 7
/// contiguous bit 0, word 2 `cq_idx:16|sq_depth:16`, words 3-4 the ring base
/// (`ena_common_mem_addr`), words 5-6 the head-writeback address (unset here:
/// completion policy is per-descriptor, so the device never writes one).
pub struct CreateSq {
    pub direction: u8,
    pub placement: u8,
    pub completion_policy: u8,
    pub contiguous: bool,
    pub cq_idx: u16,
    pub depth: u16,
    pub base_addr: u64,
}

impl CreateSq {
    /// Words 1-4 of the entry (bytes 4-19); the rest stay zero.
    #[must_use]
    pub const fn words(&self) -> [u32; 11] {
        let mut p = [0u32; 11];
        // Entry word 1, bytes 4-7: byte 4 sq_identity (direction << 5),
        // byte 5 reserved, byte 6 sq_caps_2 (placement [3:0] | completion
        // [6:4] shifted 16), byte 7 sq_caps_3 (contiguous bit 0, shifted 24).
        p[0] = (self.direction as u32) << 5
            | ((self.placement as u32 & 0xf) << 16)
            | ((self.completion_policy as u32 & 0x7) << 20)
            | ((self.contiguous as u32) << 24);
        // Entry word 2, bytes 8-11: cq_idx:16 | sq_depth:16.
        p[1] = self.cq_idx as u32 | ((self.depth as u32) << 16);
        // Entry word 3/4: sq_ba (ena_common_mem_addr: low u32, high u16).
        p[2] = self.base_addr as u32;
        p[3] = ((self.base_addr >> 32) & 0xffff) as u32;
        p
    }
}

/// CREATE_CQ payload, submission words 1-4.
///
/// Layout (`ena_admin_aq_create_cq_cmd`, bytes 4-19): word 1 = byte 4
/// cq_caps_1 (bit 5 interrupt-mode), byte 5 cq_caps_2
/// (`entry_size_words[4:0]`, 32-bit words), bytes 6-7 `cq_depth` (power
/// of 2); word 2 = `msix_vector` in full; words 3-4 the ring base.
pub struct CreateCq {
    pub interrupt_mode: bool,
    /// Entry size in 32-bit words (2 for TX and 4 for base RX completions).
    pub entry_size_words: u8,
    pub depth: u16,
    pub msix_vector: u32,
    pub base_addr: u64,
}

impl CreateCq {
    /// Words 1-4 of the entry (bytes 4-19); the rest stay zero.
    #[must_use]
    pub const fn words(&self) -> [u32; 11] {
        let mut p = [0u32; 11];
        // Entry word 1, bytes 4-7: byte 4 cq_caps_1 (interrupt-mode bit 5),
        // byte 5 cq_caps_2 (entry_size_words [4:0] shifted 8), bytes 6-7
        // cq_depth.
        p[0] = ((self.interrupt_mode as u32) << 5)
            | (((self.entry_size_words & 0x1f) as u32) << 8)
            | ((self.depth as u32) << 16);
        // Entry word 2, bytes 8-11: the whole msix vector (0 for polling).
        p[1] = self.msix_vector;
        // Entry word 3/4: cq_ba (`ena_common_mem_addr`: u32 low, u16 high,
        // u16 MBZ).
        p[2] = self.base_addr as u32;
        p[3] = ((self.base_addr >> 32) & 0xffff) as u32;
        p
    }
}

/// DESTROY_SQ payload: word 1 = `sq_idx:16`.
#[must_use]
pub const fn destroy_sq_words(sq_idx: u16) -> [u32; 11] {
    let mut p = [0u32; 11];
    p[0] = sq_idx as u32;
    p
}

/// DESTROY_CQ payload: word 1 = `cq_idx:16`.
#[must_use]
pub const fn destroy_cq_words(cq_idx: u16) -> [u32; 11] {
    let mut p = [0u32; 11];
    p[0] = cq_idx as u32;
    p
}

/// SET_FEATURE(AENQ_CONFIG) payload: the feature descriptor sits at inline
/// words 0-1 (entry bytes 20-27): `supported_groups`, `enabled_groups`.
#[must_use]
pub const fn aenq_config_words(supported: u32, enabled: u32) -> [u32; 11] {
    let mut p = [0u32; 11];
    p[0] = supported;
    p[1] = enabled;
    p
}

// ---------------------------------------------------------------------------
// Parsed responses
// ---------------------------------------------------------------------------

/// GET_FEATURE(DEVICE_ATTRIBUTES): `ena_admin_device_attr_feature_desc`,
/// offset 8 (word 2) within the completion.
#[derive(Clone, Copy, Debug)]
pub struct DeviceAttr {
    pub impl_id: u32,
    pub device_version: u32,
    /// Bitmap of `feature::` ids the device accepts on SET/GET FEATURE.
    pub supported_features: u32,
    /// `phys_addr_width` as the device reports it (bits of DMA addressability).
    pub phys_addr_width: u32,
    pub virt_addr_width: u32,
    pub mac_addr: [u8; 6],
    pub max_mtu: u32,
}

impl DeviceAttr {
    /// Parse from the completion's response words. Response word `i` is entry
    /// bytes `8+4i..12+4i`: the MAC (entry bytes 32-38) is words 6-7, and
    /// `max_mtu` (entry bytes 40-43) is word 8.
    #[must_use]
    pub fn parse(entry: &AcqEntry) -> Self {
        let lo = entry.response[6].to_le_bytes();
        let hi = (entry.response[7] & 0xffff).to_le_bytes();
        let mut mac_addr = [0u8; 6];
        mac_addr[..4].copy_from_slice(&lo);
        mac_addr[4..].copy_from_slice(&hi[..2]);
        Self {
            impl_id: entry.response[0],
            device_version: entry.response[1],
            supported_features: entry.response[2],
            phys_addr_width: entry.response[4],
            virt_addr_width: entry.response[5],
            mac_addr,
            max_mtu: entry.response[8],
        }
    }
}

/// MAX_QUEUES_NUM fields: `ena_admin_queue_feature_desc`.
#[derive(Clone, Copy, Debug)]
pub struct MaxQueues {
    pub max_sq_num: u32,
    pub max_sq_depth: u32,
    pub max_cq_num: u32,
    pub max_cq_depth: u32,
    pub max_header_size: u32,
    pub max_packet_tx_descs: u16,
    pub max_packet_rx_descs: u16,
}

impl MaxQueues {
    #[must_use]
    pub fn parse(entry: &AcqEntry) -> Self {
        Self {
            max_sq_num: entry.response[0],
            max_sq_depth: entry.response[1],
            max_cq_num: entry.response[2],
            max_cq_depth: entry.response[3],
            max_header_size: entry.response[6],
            max_packet_tx_descs: (entry.response[7] & 0xffff) as u16,
            max_packet_rx_descs: (entry.response[7] >> 16) as u16,
        }
    }
}

pub const MAX_QUEUES_EXT_VERSION: u8 = 1;

/// Limits for host-backed queues, with one SQ and one CQ per direction.
pub(crate) struct IoQueueLimits {
    pub count: u32,
    pub tx_depth: u32,
    pub rx_depth: u32,
}

impl IoQueueLimits {
    pub fn legacy(entry: &AcqEntry) -> Self {
        let queues = MaxQueues::parse(entry);
        let depth = queues.max_sq_depth.min(queues.max_cq_depth);
        Self {
            count: queues.max_sq_num.min(queues.max_cq_num),
            tx_depth: depth,
            rx_depth: depth,
        }
    }

    pub fn extended(entry: &AcqEntry) -> Option<Self> {
        let words = &entry.response;
        if words[0] as u8 != MAX_QUEUES_EXT_VERSION {
            return None;
        }
        Some(Self {
            count: words[1].min(words[2]).min(words[3]).min(words[4]),
            tx_depth: words[5].min(words[6]),
            rx_depth: words[7].min(words[8]),
        })
    }
}

/// CREATE_SQ response: `ena_admin_acq_create_sq_resp_desc` (word 2 onward).
#[derive(Clone, Copy, Debug)]
pub struct CreatedSq {
    pub sq_idx: u16,
    /// Doorbell register offset within the register BAR.
    pub sq_doorbell_offset: u32,
}

impl CreatedSq {
    #[must_use]
    pub const fn parse(entry: &AcqEntry) -> Self {
        Self {
            sq_idx: (entry.response[0] & 0xffff) as u16,
            sq_doorbell_offset: entry.response[1],
        }
    }
}

/// CREATE_CQ response: `ena_admin_acq_create_cq_resp_desc` (word 2 onward).
#[derive(Clone, Copy, Debug)]
pub struct CreatedCq {
    pub cq_idx: u16,
    pub cq_actual_depth: u16,
    /// Head doorbell offset within the register BAR (write the consumed head).
    pub cq_head_db_offset: u32,
}

impl CreatedCq {
    #[must_use]
    pub const fn parse(entry: &AcqEntry) -> Self {
        Self {
            cq_idx: (entry.response[0] & 0xffff) as u16,
            cq_actual_depth: (entry.response[0] >> 16) as u16,
            cq_head_db_offset: entry.response[2],
        }
    }
}

// ---------------------------------------------------------------------------
// AENQ
// ---------------------------------------------------------------------------

/// `enum ena_admin_aenq_group`.
pub mod aenq_group {
    pub const LINK_CHANGE: u16 = 0;
    pub const FATAL_ERROR: u16 = 1;
    pub const WARNING: u16 = 2;
    pub const NOTIFICATION: u16 = 3;
    pub const KEEP_ALIVE: u16 = 4;
    pub const REFRESH_CAPABILITIES: u16 = 5;
    pub const CONF_NOTIFICATIONS: u16 = 6;
    pub const DEVICE_REQUEST_RESET: u16 = 7;
    /// Bitmask of the groups above, for SET_FEATURE(AENQ_CONFIG).
    pub const ALL_MASK: u32 = 0xff;
}

/// One parsed AENQ entry. The payload words are carried verbatim; group
/// handlers pick out what they need (`LINK_CHANGE`: word 4 bit 0 = link up).
#[derive(Clone, Copy, Debug)]
pub struct AenqEntry {
    pub group: u16,
    pub syndrome: u16,
    pub phase: bool,
    pub timestamp_low: u32,
    pub timestamp_high: u32,
    pub payload: [u32; 12],
}

impl AenqEntry {
    /// Read the entry at `slot`, if its phase bit matches `phase`.
    pub fn read(mem: &dyn DmaMem, slot: usize, phase: bool) -> Option<Self> {
        let base = slot * ENTRY_BYTES;
        let w0 = mem.get32(base);
        let w1 = mem.get32(base + 4);
        if w1 & 0x1 != u32::from(phase) {
            return None;
        }
        let mut payload = [0u32; 12];
        for (i, p) in payload.iter_mut().enumerate() {
            *p = mem.get32(base + 16 + i * 4);
        }
        Some(Self {
            group: (w0 & 0xffff) as u16,
            syndrome: (w0 >> 16) as u16,
            phase,
            timestamp_low: mem.get32(base + 8),
            timestamp_high: mem.get32(base + 12),
            payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::DmaMem;

    /// A region standing in for one entry, backed by a word array.
    struct EntryMem([u32; ENTRY_WORDS]);
    impl DmaMem for EntryMem {
        fn len(&self) -> usize {
            ENTRY_BYTES
        }
        fn phys(&self) -> u64 {
            0
        }
        fn get32(&self, off: usize) -> u32 {
            self.0[off / 4]
        }
        fn set32(&mut self, off: usize, v: u32) {
            self.0[off / 4] = v;
        }
        fn read_bytes(&self, off: usize, dst: &mut [u8]) {
            for (i, b) in dst.iter_mut().enumerate() {
                let w = self.0[(off + i) / 4];
                *b = (w >> (((off + i) % 4) * 8)) as u8;
            }
        }
        fn write_bytes(&mut self, off: usize, src: &[u8]) {
            for (i, b) in src.iter().enumerate() {
                let idx = (off + i) / 4;
                let shift = ((off + i) % 4) * 8;
                self.0[idx] = (self.0[idx] & !(0xff << shift)) | (u32::from(*b) << shift);
            }
        }
    }

    #[test]
    fn submission_writes_the_amazon_layout() {
        let mut m = EntryMem([0; ENTRY_WORDS]);
        write_submission(
            &mut m,
            0,
            &Submission {
                command_id: 0x123,
                opcode: opcode::GET_FEATURE,
                flags: FLAG_PHASE,
            },
            &[0, 0, 0, feature_common(FEATURE_SELECT_CURRENT, feature::DEVICE_ATTRIBUTES, 0)],
        );
        let base = 0;
        // command_id 0x123 | opcode 8 << 16 | phase bit in flags byte
        assert_eq!(m.get32(base), 0x0123 | (8 << 16) | (1 << 24));
        assert_eq!(m.get32(base + 4), 0);
        assert_eq!(m.get32(base + 16), 0x0000_0101); // select current, feature 1
    }

    #[test]
    fn create_sq_words_lay_out_the_amazon_command() {
        let sq = CreateSq {
            direction: SQ_DIRECTION_RX,
            placement: PLACEMENT_HOST,
            completion_policy: COMPLETION_POLICY_DESC,
            contiguous: true,
            cq_idx: 1,
            depth: 128,
            base_addr: 0x1234_5678_9abc,
        };
        let w = sq.words();
        // Entry word 1 bytes: [dir<<5][0][placement<<16][contiguous<<24]
        assert_eq!(w[0], 2 << 5 | 1 << 16 | 1 << 24);
        // Entry word 2: cq_idx:16 | depth:16.
        assert_eq!(w[1], 1 | 128 << 16);
        assert_eq!(w[2], 0x5678_9abc);
        assert_eq!(w[3], 0x1234);
    }

    #[test]
    fn create_cq_words_lay_out_the_amazon_command() {
        let cq = CreateCq {
            interrupt_mode: false,
            entry_size_words: 4,
            depth: 128,
            msix_vector: 0,
            base_addr: 0xaaaa_0000_bbbb,
        };
        let w = cq.words();
        let mut mem = EntryMem([u32::MAX; ENTRY_WORDS]);
        write_submission(
            &mut mem,
            0,
            &Submission { command_id: 0, opcode: opcode::CREATE_CQ, flags: FLAG_PHASE },
            &w,
        );
        assert_eq!(mem.get32(4), w[0]);
        assert_eq!(mem.get32(8), w[1]);
        assert_eq!(mem.get32(12), w[2]);
        assert_eq!(mem.get32(16), w[3]);
        assert_eq!(mem.get32(60), 0);
        // Header layout: word 1 = cq_caps_1 | cq_caps_2 << 8 | cq_depth << 16,
        // word 2 = the whole msix vector, words 3-4 = cq_ba (lo, hi16).
        assert_eq!(w[0], (4 << 8) | (128 << 16)); // entry size + depth
        assert_eq!(w[1], 0); // msix vector, polling
        assert_eq!(w[2], 0x0000_bbbb);
        assert_eq!(w[3], 0xaaaa);
        // Interrupt mode sets cq_caps_1 bit 5 and carries a full 32-bit msix.
        let int = CreateCq {
            interrupt_mode: true,
            entry_size_words: 4,
            depth: 128,
            msix_vector: 0x1234_5678,
            base_addr: 0,
        };
        let w = int.words();
        assert_eq!(w[0], (1 << 5) | (4 << 8) | (128 << 16));
        assert_eq!(w[1], 0x1234_5678);
    }

    #[test]
    fn acq_roundtrip_parses_status_phase_and_response() {
        let mut m = EntryMem([0; ENTRY_WORDS]);
        // command 0x77, status 6, phase 1; ext status 0x42, sq head 9.
        m.set32(0, 0x77 | 6 << 16 | 1 << 24);
        m.set32(4, 0x42 | 9 << 16);
        m.set32(8, 0x1111_1111);
        let e = AcqEntry::read(&m, 0, true).expect("phase matches");
        assert_eq!((e.command_id, e.status, e.phase), (0x77, 6, true));
        assert_eq!((e.extended_status, e.sq_head_indx), (0x42, 9));
        assert_eq!(e.response[0], 0x1111_1111);
        assert!(AcqEntry::read(&m, 0, false).is_none(), "phase mismatch");
    }

    #[test]
    fn device_attr_reads_mac_from_the_response_words() {
        // mac_addr sits at entry bytes 32-38 = response words 6-7 (LE bytes):
        // 06:11:22:33:44:55. max_mtu (entry bytes 40-43) is word 8.
        let entry = AcqEntry {
            command_id: 0,
            status: 0,
            phase: true,
            extended_status: 0,
            sq_head_indx: 0,
            response: {
                let mut r = [0u32; 14];
                r[0] = 0x1234_0001;
                r[4] = 48; // phys_addr_width
                r[5] = 64; // virt_addr_width
                r[6] = 0x3322_1106;
                r[7] = 0x5544;
                r[8] = 8192;
                r
            },
        };
        let attr = DeviceAttr::parse(&entry);
        assert_eq!(attr.mac_addr, [0x06, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert_eq!(attr.phys_addr_width, 48);
        assert_eq!(attr.max_mtu, 8192);
    }

    #[test]
    fn max_queues_parses_the_amazon_desc() {
        let mut entry = AcqEntry {
            command_id: 0,
            status: 0,
            phase: true,
            extended_status: 0,
            sq_head_indx: 0,
            response: [0; 14],
        };
        entry.response[0] = 8; // max_sq_num
        entry.response[1] = 1024; // max_sq_depth
        entry.response[3] = 1024; // max_cq_depth
        entry.response[7] = 32 | 16 << 16; // tx/rx descs per packet
        let q = MaxQueues::parse(&entry);
        assert_eq!((q.max_sq_num, q.max_sq_depth, q.max_cq_depth), (8, 1024, 1024));
        assert_eq!((q.max_packet_tx_descs, q.max_packet_rx_descs), (32, 16));
    }

    #[test]
    fn aenq_reads_group_from_word0_and_phase_from_word1() {
        let mut m = EntryMem([0; ENTRY_WORDS]);
        m.set32(0, 4 | 0x1234 << 16); // KEEP_ALIVE, syndrome
        m.set32(4, 1); // phase
        m.set32(16, 0xcafe);
        let e = AenqEntry::read(&m, 0, true).expect("phase matches");
        assert_eq!(e.group, aenq_group::KEEP_ALIVE);
        assert_eq!(e.syndrome, 0x1234);
        assert_eq!(e.payload[0], 0xcafe);
        assert!(AenqEntry::read(&m, 0, false).is_none());
    }
}
