//! H4 packet types and the validation of an outbound packet.
//!
//! On an `HCI_CHANNEL_USER` socket every `write` carries exactly one packet,
//! prefixed with its one-byte type (Core v5.4, Vol 4, Part A, §2 "the HCI
//! packet indicator"), and every `read` returns one, prefixed the same way.

/// HCI Command packet (host -> controller).
pub const COMMAND: u8 = 0x01;
/// HCI ACL Data packet (both directions).
pub const ACL: u8 = 0x02;
/// HCI Synchronous Data packet (both directions).
pub const SCO: u8 = 0x03;
/// HCI Event packet (controller -> host).
pub const EVENT: u8 = 0x04;
/// HCI ISO Data packet (both directions).
pub const ISO: u8 = 0x05;

/// Command header: opcode (2, little-endian) and parameter length (1).
pub const COMMAND_HEADER: usize = 3;
/// Event header: event code (1) and parameter length (1).
pub const EVENT_HEADER: usize = 2;
/// ACL header: handle + flags (2) and data length (2, little-endian).
pub const ACL_HEADER: usize = 4;

/// The largest command: a header and 255 parameter bytes.
pub const MAX_COMMAND: usize = COMMAND_HEADER + 255;
/// The largest event: a header and 255 parameter bytes.
pub const MAX_EVENT: usize = EVENT_HEADER + 255;

/// A packet userspace handed to the controller, its type byte stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outbound<'a> {
    /// A command, `opcode` decoded; `packet` is header and parameters.
    Command { opcode: u16, packet: &'a [u8] },
    /// An ACL packet, header and data.
    Acl(&'a [u8]),
}

/// Why a write was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// Empty, or shorter than its type's header.
    TooShort,
    /// The header's length field disagrees with the bytes written.
    LengthMismatch,
    /// SCO, ISO, an event (controller -> host only), or an unknown type.
    Unsupported,
    /// An ACL packet longer than the transport takes in one transfer.
    TooLong,
}

/// Validate one packet as written to the socket, type byte first.
///
/// `max_acl` is the largest ACL packet (header included) the transport moves
/// in one bulk transfer.
///
/// # Errors
/// A [`WriteError`] naming the first rule the bytes break.
pub fn classify(write: &[u8], max_acl: usize) -> Result<Outbound<'_>, WriteError> {
    let (&ty, rest) = write.split_first().ok_or(WriteError::TooShort)?;
    match ty {
        COMMAND => {
            let hdr = rest.get(..COMMAND_HEADER).ok_or(WriteError::TooShort)?;
            if rest.len() != COMMAND_HEADER + usize::from(hdr[2]) {
                return Err(WriteError::LengthMismatch);
            }
            Ok(Outbound::Command { opcode: u16::from_le_bytes([hdr[0], hdr[1]]), packet: rest })
        }
        ACL => {
            let hdr = rest.get(..ACL_HEADER).ok_or(WriteError::TooShort)?;
            if rest.len() != ACL_HEADER + usize::from(u16::from_le_bytes([hdr[2], hdr[3]])) {
                return Err(WriteError::LengthMismatch);
            }
            if rest.len() > max_acl {
                return Err(WriteError::TooLong);
            }
            Ok(Outbound::Acl(rest))
        }
        _ => Err(WriteError::Unsupported),
    }
}

/// Build an HCI command packet (no type byte) into `out`; returns its length.
///
/// `None` if `params` exceeds 255 bytes or `out` is too small.
#[must_use]
pub fn command(opcode: u16, params: &[u8], out: &mut [u8]) -> Option<usize> {
    let plen = u8::try_from(params.len()).ok()?;
    let total = COMMAND_HEADER + params.len();
    let dst = out.get_mut(..total)?;
    dst[..2].copy_from_slice(&opcode.to_le_bytes());
    dst[2] = plen;
    dst[3..].copy_from_slice(params);
    Some(total)
}

/// Opcodes this kernel issues itself.
pub mod opcode {
    /// `HCI_Reset` (OGF 0x03, OCF 0x0003).
    pub const RESET: u16 = 0x0c03;
    /// `HCI_Read_Local_Version_Information` (OGF 0x04, OCF 0x0001).
    pub const READ_LOCAL_VERSION: u16 = 0x1001;
    /// `HCI_Read_BD_ADDR` (OGF 0x04, OCF 0x0009).
    pub const READ_BD_ADDR: u16 = 0x1009;
}

/// Event codes this kernel reads itself.
pub mod event {
    /// `HCI_Command_Complete`.
    pub const COMMAND_COMPLETE: u8 = 0x0e;
    /// `HCI_Command_Status`.
    pub const COMMAND_STATUS: u8 = 0x0f;
}

/// If `ev` (header first, no type byte) is a Command Complete for `opcode`,
/// its return parameters (status first).
#[must_use]
pub fn command_complete_for(ev: &[u8], opcode: u16) -> Option<&[u8]> {
    if ev.len() < 5 || ev[0] != event::COMMAND_COMPLETE || usize::from(ev[1]) != ev.len() - 2 {
        return None;
    }
    (u16::from_le_bytes([ev[3], ev[4]]) == opcode).then(|| &ev[5..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_command_classifies() {
        let w = [COMMAND, 0x03, 0x0c, 0x00];
        assert_eq!(classify(&w, 1024), Ok(Outbound::Command { opcode: 0x0c03, packet: &w[1..] }));
    }

    #[test]
    fn a_command_whose_length_lies_is_refused() {
        assert_eq!(classify(&[COMMAND, 0x03, 0x0c, 0x01], 1024), Err(WriteError::LengthMismatch));
        assert_eq!(classify(&[COMMAND, 0x03, 0x0c, 0x00, 0xff], 1024), Err(WriteError::LengthMismatch));
        assert_eq!(classify(&[COMMAND, 0x03], 1024), Err(WriteError::TooShort));
        assert_eq!(classify(&[], 1024), Err(WriteError::TooShort));
    }

    #[test]
    fn acl_lengths_are_checked_both_ways() {
        let w = [ACL, 0x01, 0x20, 0x02, 0x00, 0xaa, 0xbb];
        assert_eq!(classify(&w, 1024), Ok(Outbound::Acl(&w[1..])));
        assert_eq!(classify(&w, 5), Err(WriteError::TooLong));
        assert_eq!(classify(&w[..6], 1024), Err(WriteError::LengthMismatch));
    }

    #[test]
    fn host_cannot_send_events_or_sco_yet() {
        assert_eq!(classify(&[EVENT, 0x0e, 0x00], 1024), Err(WriteError::Unsupported));
        assert_eq!(classify(&[SCO, 0, 0, 0], 1024), Err(WriteError::Unsupported));
        assert_eq!(classify(&[0x42], 1024), Err(WriteError::Unsupported));
    }

    #[test]
    fn command_builder_round_trips() {
        let mut b = [0u8; 8];
        let n = command(opcode::READ_BD_ADDR, &[], &mut b).unwrap();
        assert_eq!(&b[..n], &[0x09, 0x10, 0x00]);
        assert!(command(1, &[0; 256], &mut [0u8; 300]).is_none());
        assert!(command(1, &[0; 4], &mut [0u8; 6]).is_none());
    }

    #[test]
    fn command_complete_matches_its_opcode_only() {
        // Command Complete, 1 credit, Read_BD_ADDR, status 0, address.
        let ev = [0x0e, 0x0a, 0x01, 0x09, 0x10, 0x00, 1, 2, 3, 4, 5, 6];
        assert_eq!(command_complete_for(&ev, opcode::READ_BD_ADDR), Some(&ev[5..]));
        assert_eq!(command_complete_for(&ev, opcode::RESET), None);
        assert_eq!(command_complete_for(&ev[..11], opcode::READ_BD_ADDR), None);
    }
}
