//! The vendor-neutral half of Akuma's Bluetooth support.
//!
//! A USB Bluetooth controller speaks HCI over four pipes: commands go out as a
//! class request on the control endpoint, events come in on an interrupt
//! endpoint, and ACL data moves over a bulk pair (Bluetooth Core Specification
//! v5.4, Vol 4, Part B, "USB Transport Layer"; the FreeBSD `ng_ubt` driver is
//! the permissive reference for the same mapping). Userspace sees one socket
//! per controller, `socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)` bound to
//! `HCI_CHANNEL_USER`, and exchanges whole packets with a one-byte H4 type
//! prefix.
//!
//! This crate is every *decision* in that path, with no I/O:
//!
//! - [`h4`]: the packet types and the validation of a packet userspace wrote;
//! - [`usb`]: the command setup packet, and finding the HCI interface's three
//!   endpoints in a configuration descriptor;
//! - [`reassembly`]: turning a stream of max-packet-sized USB transfers back
//!   into whole HCI events and ACL packets, keyed on their own length fields;
//! - [`queue`]: the bounded, allocation-free packet queue between the
//!   controller and its reader;
//! - [`sock`]: the `sockaddr_hci` ABI and the one-user-per-controller rule.
//!
//! It knows nothing about a vendor's bring-up (that is `akuma-bt-mtk`), nor
//! about L2CAP, pairing or audio: those live in userspace.
#![no_std]
#![forbid(unsafe_code)]

pub mod h4;
pub mod queue;
pub mod reassembly;
pub mod sock;
pub mod usb;
