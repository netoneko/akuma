//! The TX0 token pool: which frame slots the card still holds.
//!
//! A frame goes out in slot `t` under token `t` and the slot stays busy until
//! the card's TX-free notification returns `t` ([`crate::tx::tx_free`]). The
//! pool has room for [`MAX`] tokens, one per slot of `layout::TX0`'s buffer;
//! [`Tokens::set_limit`] lowers how many are handed out (the `wifitx=` boot
//! parameter). mt76 keeps 8192; 64 ran dry in bursts on the yoga7
//! (2,349 `ring full` drops in one evening, 2026-12-18).

/// Tokens the pool can hold: `layout::TX0.slots`.
pub const MAX: usize = crate::dma::layout::TX0.slots as usize;

const WORDS: usize = MAX.div_ceil(64);

/// One bit per token the card holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tokens {
    busy: [u64; WORDS],
    limit: u16,
}

impl Default for Tokens {
    fn default() -> Self {
        Self::new()
    }
}

impl Tokens {
    /// Every token free, all [`MAX`] of them usable.
    #[must_use]
    pub const fn new() -> Self {
        Self { busy: [0; WORDS], limit: MAX as u16 }
    }

    /// Hand out at most `n` tokens (clamped to `1..=MAX`). A token already
    /// held above the new limit still comes back normally.
    pub fn set_limit(&mut self, n: usize) {
        self.limit = n.clamp(1, MAX) as u16;
    }

    /// How many tokens may be held at once.
    #[must_use]
    pub const fn limit(&self) -> u16 {
        self.limit
    }

    /// The lowest free token below the limit, now marked held.
    pub fn take(&mut self) -> Option<u16> {
        for (w, word) in self.busy.iter_mut().enumerate() {
            let free = !*word;
            if free == 0 {
                continue;
            }
            let t = w * 64 + free.trailing_zeros() as usize;
            if t >= usize::from(self.limit) {
                return None;
            }
            *word |= 1 << (t % 64);
            return Some(t as u16);
        }
        None
    }

    /// The card returned `t`. Out-of-range tokens are ignored.
    pub fn give(&mut self, t: u16) {
        let t = usize::from(t);
        if t < MAX {
            self.busy[t / 64] &= !(1 << (t % 64));
        }
    }

    /// The card has returned `t` (or never had it).
    #[must_use]
    pub const fn is_free(&self, t: u16) -> bool {
        let t = t as usize;
        t >= MAX || self.busy[t / 64] & (1 << (t % 64)) == 0
    }

    /// Tokens held.
    #[must_use]
    pub fn held(&self) -> u32 {
        self.busy.iter().map(|w| w.count_ones()).sum()
    }

    /// Forget every token (the card stopped returning them); returns how many.
    pub fn clear(&mut self) -> u32 {
        let n = self.held();
        self.busy = [0; WORDS];
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_handed_out_lowest_first_and_come_back() {
        let mut p = Tokens::new();
        assert_eq!(p.take(), Some(0));
        assert_eq!(p.take(), Some(1));
        p.give(0);
        assert!(p.is_free(0) && !p.is_free(1));
        assert_eq!(p.take(), Some(0));
        assert_eq!(p.held(), 2);
    }

    #[test]
    fn the_pool_crosses_word_boundaries_up_to_max() {
        let mut p = Tokens::new();
        for want in 0..MAX {
            assert_eq!(p.take(), Some(want as u16));
        }
        assert_eq!(p.take(), None);
        assert_eq!(p.held() as usize, MAX);
        p.give(130);
        assert_eq!(p.take(), Some(130));
        assert_eq!(p.clear() as usize, MAX);
        assert_eq!(p.held(), 0);
    }

    #[test]
    fn the_limit_caps_what_is_handed_out() {
        let mut p = Tokens::new();
        p.set_limit(64);
        for _ in 0..64 {
            assert!(p.take().is_some());
        }
        assert_eq!(p.take(), None, "64 was the old fixed pool");
        p.set_limit(0);
        assert_eq!(p.limit(), 1);
        p.set_limit(100_000);
        assert_eq!(usize::from(p.limit()), MAX);
    }

    #[test]
    fn out_of_range_tokens_are_ignored() {
        let mut p = Tokens::new();
        p.give(u16::MAX);
        assert!(p.is_free(u16::MAX));
        assert_eq!(p.held(), 0);
    }
}
