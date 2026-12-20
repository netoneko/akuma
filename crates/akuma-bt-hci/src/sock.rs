//! The Linux-compatible HCI socket ABI, the part this kernel serves.
//!
//! Constants and layouts as Linux userspace sees them, taken from the
//! permissively licensed `bt-hci-linux` crate (MIT OR Apache-2.0) that
//! `bt-classic-rs`'s examples use, and from public man pages: `AF_BLUETOOTH`
//! is 31, `BTPROTO_HCI` 1, and `struct sockaddr_hci` is three `u16`s —
//! family, device index, channel.
//!
//! Only `HCI_CHANNEL_USER` is served: it gives one process exclusive use of
//! one controller and raw H4 packets in both directions, which is all a
//! userspace host stack needs. The raw, monitor and control channels are
//! refused rather than half-implemented.

/// `AF_BLUETOOTH` / `PF_BLUETOOTH`.
pub const AF_BLUETOOTH: u16 = 31;
/// `BTPROTO_HCI`.
pub const BTPROTO_HCI: i32 = 1;
/// `SOCK_RAW`.
pub const SOCK_RAW: i32 = 3;

/// `HCI_CHANNEL_RAW`.
pub const CHANNEL_RAW: u16 = 0;
/// `HCI_CHANNEL_USER`: exclusive, raw H4.
pub const CHANNEL_USER: u16 = 1;
/// `HCI_CHANNEL_MONITOR`.
pub const CHANNEL_MONITOR: u16 = 2;
/// `HCI_CHANNEL_CONTROL`.
pub const CHANNEL_CONTROL: u16 = 3;

/// `sizeof(struct sockaddr_hci)`.
pub const SOCKADDR_HCI_LEN: usize = 6;

/// A decoded `struct sockaddr_hci`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SockaddrHci {
    pub family: u16,
    pub dev: u16,
    pub channel: u16,
}

impl SockaddrHci {
    /// Decode the first six bytes of a `bind` address.
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        let b = b.get(..SOCKADDR_HCI_LEN)?;
        Some(Self {
            family: u16::from_le_bytes([b[0], b[1]]),
            dev: u16::from_le_bytes([b[2], b[3]]),
            channel: u16::from_le_bytes([b[4], b[5]]),
        })
    }

    /// Encode, for `getsockname`.
    #[must_use]
    pub fn to_bytes(self) -> [u8; SOCKADDR_HCI_LEN] {
        let (f, d, c) = (self.family.to_le_bytes(), self.dev.to_le_bytes(), self.channel.to_le_bytes());
        [f[0], f[1], d[0], d[1], c[0], c[1]]
    }
}

/// Why `socket` or `bind` was refused, named for the errno it becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `EINVAL`: a malformed address, or the socket is already bound.
    Invalid,
    /// `EPROTONOSUPPORT`: not `BTPROTO_HCI`.
    ProtocolNotSupported,
    /// `ESOCKTNOSUPPORT`: not `SOCK_RAW`.
    TypeNotSupported,
    /// `EOPNOTSUPP`: a channel other than `HCI_CHANNEL_USER`.
    ChannelNotSupported,
    /// `ENODEV`: no controller with that index is up.
    NoDevice,
    /// `EBUSY`: another socket holds the controller.
    Busy,
}

/// Check `socket(AF_BLUETOOTH, type, proto)`'s type (flags already removed)
/// and protocol.
///
/// # Errors
/// The [`Refusal`] for an unsupported type or protocol.
pub const fn check_socket(base_type: i32, proto: i32) -> Result<(), Refusal> {
    if proto != BTPROTO_HCI {
        return Err(Refusal::ProtocolNotSupported);
    }
    if base_type != SOCK_RAW {
        return Err(Refusal::TypeNotSupported);
    }
    Ok(())
}

/// The per-controller ownership table: which socket handle, if any, holds
/// each of up to `C` controllers on `HCI_CHANNEL_USER`.
#[derive(Debug, Clone, Copy)]
pub struct Owners<const C: usize> {
    owner: [Option<u32>; C],
}

impl<const C: usize> Default for Owners<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const C: usize> Owners<C> {
    #[must_use]
    pub const fn new() -> Self {
        Self { owner: [None; C] }
    }

    /// Bind socket `handle` (currently unbound) to `addr`. `present(dev)` says
    /// whether controller `dev` is up and ready for a user.
    ///
    /// # Errors
    /// The [`Refusal`] for the first rule `addr` breaks.
    pub fn bind(&mut self, handle: u32, addr_bytes: &[u8], present: impl Fn(u16) -> bool) -> Result<u16, Refusal> {
        let a = SockaddrHci::parse(addr_bytes).ok_or(Refusal::Invalid)?;
        if a.family != AF_BLUETOOTH {
            return Err(Refusal::Invalid);
        }
        if a.channel != CHANNEL_USER {
            return Err(Refusal::ChannelNotSupported);
        }
        if self.owner.contains(&Some(handle)) {
            return Err(Refusal::Invalid);
        }
        let slot = self.owner.get_mut(usize::from(a.dev)).ok_or(Refusal::NoDevice)?;
        if !present(a.dev) {
            return Err(Refusal::NoDevice);
        }
        if slot.is_some() {
            return Err(Refusal::Busy);
        }
        *slot = Some(handle);
        Ok(a.dev)
    }

    /// The controller `handle` holds, if bound.
    #[must_use]
    pub fn bound_to(&self, handle: u32) -> Option<u16> {
        self.owner.iter().position(|o| *o == Some(handle)).and_then(|i| u16::try_from(i).ok())
    }

    /// Who holds controller `dev`.
    #[must_use]
    pub fn owner_of(&self, dev: u16) -> Option<u32> {
        self.owner.get(usize::from(dev)).copied().flatten()
    }

    /// Release whatever `handle` holds; the controller it held, if any.
    pub fn release(&mut self, handle: u32) -> Option<u16> {
        let dev = self.bound_to(handle)?;
        self.owner[usize::from(dev)] = None;
        Some(dev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER0: [u8; 6] = [31, 0, 0, 0, 1, 0];

    #[test]
    fn sockaddr_layout_is_three_le_u16() {
        let a = SockaddrHci::parse(&[31, 0, 2, 0, 1, 0]).unwrap();
        assert_eq!(a, SockaddrHci { family: 31, dev: 2, channel: 1 });
        assert_eq!(a.to_bytes(), [31, 0, 2, 0, 1, 0]);
        assert!(SockaddrHci::parse(&[31, 0, 0, 0, 1]).is_none());
    }

    #[test]
    fn only_raw_hci_sockets() {
        assert_eq!(check_socket(SOCK_RAW, BTPROTO_HCI), Ok(()));
        assert_eq!(check_socket(SOCK_RAW, 0), Err(Refusal::ProtocolNotSupported));
        assert_eq!(check_socket(1, BTPROTO_HCI), Err(Refusal::TypeNotSupported));
    }

    #[test]
    fn user_channel_is_exclusive() {
        let mut o = Owners::<2>::new();
        assert_eq!(o.bind(7, &USER0, |_| true), Ok(0));
        assert_eq!(o.bind(8, &USER0, |_| true), Err(Refusal::Busy));
        assert_eq!(o.owner_of(0), Some(7));
        assert_eq!(o.release(7), Some(0));
        assert_eq!(o.bind(8, &USER0, |_| true), Ok(0));
    }

    #[test]
    fn bind_rules() {
        let mut o = Owners::<1>::new();
        assert_eq!(o.bind(1, &[2, 0, 0, 0, 1, 0], |_| true), Err(Refusal::Invalid));
        assert_eq!(o.bind(1, &[31, 0, 0, 0, 0, 0], |_| true), Err(Refusal::ChannelNotSupported));
        assert_eq!(o.bind(1, &[31, 0, 1, 0, 1, 0], |_| true), Err(Refusal::NoDevice));
        assert_eq!(o.bind(1, &USER0, |_| false), Err(Refusal::NoDevice));
        assert_eq!(o.bind(1, &USER0[..4], |_| true), Err(Refusal::Invalid));
        assert_eq!(o.bind(1, &USER0, |_| true), Ok(0));
        // Twice is refused, and does not disturb the first binding.
        assert_eq!(o.bind(1, &USER0, |_| true), Err(Refusal::Invalid));
        assert_eq!(o.bound_to(1), Some(0));
        assert_eq!(o.release(2), None);
    }
}
