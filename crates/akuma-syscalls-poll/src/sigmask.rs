//! Temporary-mask wire arguments (Linux pselect(2), poll(2), epoll_wait(2)).

use akuma_primitives::errno::Errno;

/// Decode `{ sigset address, byte length }` wire words.
///
/// pselect6 copies these
/// from its sixth argument's descriptor; ppoll/epoll_pwait supply them in two
/// registers. A null mask ignores the length; a kernel sigset is 8 bytes.
pub const fn address(words: [u64; 2]) -> Result<Option<u64>, Errno> {
    let [addr, size] = words;
    if addr == 0 { Ok(None) }
    else if size != 8 { Err(Errno::EINVAL) }
    else { Ok(Some(addr)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pselect_uses_the_inner_pointer_and_checks_its_size() {
        assert_eq!(address([0x1234, 8]), Ok(Some(0x1234)));
        for size in [0, 1, 7, 9, 128, u64::MAX] {
            assert_eq!(address([0x1234, size]), Err(Errno::EINVAL));
        }
    }

    #[test]
    fn a_null_mask_ignores_size_even_inside_the_pselect_descriptor() {
        for size in [0, 8, 128, u64::MAX] {
            assert_eq!(address([0, size]), Ok(None));
        }
    }
}
