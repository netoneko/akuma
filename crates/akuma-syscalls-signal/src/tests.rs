extern crate std;
use super::*;

#[test]
fn check_order_is_size_then_range_then_unchangeable() {
    assert_eq!(SigTable::check(2, false, 8), Ok(()));
    assert_eq!(SigTable::check(2, false, 4), Err(SigError::Inval));
    assert_eq!(SigTable::check(0, false, 8), Err(SigError::Inval));
    assert_eq!(SigTable::check(65, false, 8), Err(SigError::Inval));
    assert_eq!(SigTable::check(64, true, 8), Ok(()));
    // SIGKILL/SIGSTOP: readable, not changeable.
    for s in [SIGKILL, SIGSTOP] {
        assert_eq!(SigTable::check(s, false, 8), Ok(()));
        assert_eq!(SigTable::check(s, true, 8), Err(SigError::Inval));
    }
}

/// Exhaustive over every signal number around the range and both `has_act`s.
#[test]
fn check_is_exhaustively_the_old_inline_rule() {
    for sig in 0..=70u64 {
        for has_act in [false, true] {
            for size in [0u64, 7, 8, 16] {
                let old = if size != 8 || sig == 0 || sig > 64 {
                    Err(SigError::Inval)
                } else if has_act && (sig == 9 || sig == 19) {
                    Err(SigError::Inval)
                } else {
                    Ok(())
                };
                assert_eq!(SigTable::check(sig, has_act, size), old, "sig {sig} act {has_act} size {size}");
            }
        }
    }
}

#[test]
fn replace_reads_back_the_old_action_the_musl_signal_regression() {
    let mut t = SigTable::new();
    // First install: the OLD action is the default, never garbage.
    assert_eq!(t.replace(13, [SIG_IGN, 0, 0, 0]), [0; 4]);
    // std's child-side signal(SIGPIPE, SIG_DFL) reads back SIG_IGN.
    assert_eq!(t.replace(13, [SIG_DFL, 0, 0, 0]), [SIG_IGN, 0, 0, 0]);
    assert_eq!(t.get(13), [0; 4]);
}

#[test]
fn out_of_range_never_panics_and_never_stores() {
    let mut t = SigTable::new();
    for s in [0u64, 65, 66, u64::MAX] {
        assert_eq!(t.replace(s, [5, 5, 5, 5]), [0; 4]);
        assert_eq!(t.get(s), [0; 4]);
    }
    assert_eq!(t, SigTable::new());
}

#[test]
fn exec_resets_caught_keeps_ignored() {
    let mut t = SigTable::new();
    t.replace(2, [0xdead_beef, 4, 0x1000, 7]); // caught
    t.replace(13, [SIG_IGN, 0, 0, 0]); // ignored
    t.replace(15, [SIG_DFL, 0x1234, 0, 0]); // default action with flags
    t.reset_for_exec();
    assert_eq!(t.get(2), [0; 4]);
    assert_eq!(t.get(13), [SIG_IGN, 0, 0, 0]);
    assert_eq!(t.get(15), [0; 4]);
}

#[test]
fn fork_inherits_by_value() {
    let mut parent = SigTable::new();
    parent.replace(13, [SIG_IGN, 0, 0, 0]);
    let mut child = parent;
    child.replace(13, [SIG_DFL, 0, 0, 0]);
    assert_eq!(parent.get(13), [SIG_IGN, 0, 0, 0]);
}

#[test]
fn wire_round_trip_and_layout() {
    let a: SigAction = [0x1122_3344_5566_7788, 0x0400_0000, 0xaabb_ccdd_eeff_0011, u64::MAX];
    let w = to_wire(&a);
    assert_eq!(&w[..8], &0x1122_3344_5566_7788u64.to_le_bytes());
    assert_eq!(&w[16..24], &0xaabb_ccdd_eeff_0011u64.to_le_bytes());
    assert_eq!(from_wire(&w), a);
}

#[test]
fn procmask_semantics() {
    let size = SIGSET_SIZE;
    assert_eq!(procmask(0, 0b0101, Some(0b0010), size), Ok(0b0111)); // BLOCK
    assert_eq!(procmask(1, 0b0111, Some(0b0010), size), Ok(0b0101)); // UNBLOCK
    assert_eq!(procmask(2, 0b0111, Some(0b1000), size), Ok(0b1000)); // SETMASK
    // No set: pure read, `how` is not even looked at.
    assert_eq!(procmask(99, 0b11, None, size), Ok(0b11));
    // Bad how with a set; bad size always.
    assert_eq!(procmask(3, 0, Some(1), size), Err(SigError::Inval));
    assert_eq!(procmask(0, 0, None, 4), Err(SigError::Inval));
}

#[test]
fn sigkill_and_sigstop_can_never_be_blocked() {
    for how in 0..=2 {
        let got = procmask(how, 0, Some(u64::MAX), SIGSET_SIZE).unwrap();
        assert_eq!(got & UNBLOCKABLE, 0, "how {how}");
    }
    // ...and a mask that somehow holds them is not made worse by UNBLOCK.
    assert_eq!(procmask(1, UNBLOCKABLE | 1, Some(1), SIGSET_SIZE), Ok(UNBLOCKABLE));
    assert_eq!(UNBLOCKABLE, (1 << 8) | (1 << 18));
}

/// SIG_BLOCK then SIG_UNBLOCK of the same set restores the mask for any
/// unblockable-free set (what musl's `pthread_sigmask` pair relies on).
#[test]
fn block_then_unblock_restores() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..1000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let cur = x & !UNBLOCKABLE;
        let set = x.rotate_left(17) & !UNBLOCKABLE & !cur; // disjoint from cur
        let blocked = procmask(0, cur, Some(set), SIGSET_SIZE).unwrap();
        assert_eq!(procmask(1, blocked, Some(set), SIGSET_SIZE), Ok(cur));
    }
}

/// `rt_sigprocmask` before the AArch64/amd64 glue adopted this crate: the formula it inlined, kept here
/// verbatim as the oracle. Exhaustive over `how` (including invalid values) and over masks that exercise
/// the unblockable bits (8 = SIGKILL, 18 = SIGSTOP) alone and with company.
#[test]
fn procmask_matches_the_glue_formula_it_replaced() {
    fn old(how: u64, cur: u64, new_mask: u64) -> Result<u64, ()> {
        let unblockable = (1u64 << 8) | (1u64 << 18);
        Ok(match how {
            0 => cur | (new_mask & !unblockable),
            1 => cur & !new_mask,
            2 => new_mask & !unblockable,
            _ => return Err(()),
        })
    }
    let masks = [
        0u64,
        1,
        1 << 8,
        1 << 18,
        (1 << 8) | (1 << 18),
        0xFFFF_FFFF_FFFF_FFFF,
        0x0000_0000_0004_0100,
        0x8000_0000_0000_0001,
        0x5555_5555_5555_5555,
        0xAAAA_AAAA_AAAA_AAAA,
    ];
    for how in 0..6u64 {
        for &cur in &masks {
            for &new in &masks {
                assert_eq!(
                    procmask(how, cur, Some(new), 8).map_err(|_| ()),
                    old(how, cur, new),
                    "how {how} cur {cur:#x} new {new:#x}"
                );
            }
        }
    }
}

#[test]
fn altstack_flag_rules() {
    // Disable wins over any size, autodisarm may ride along.
    assert_eq!(altstack_change(SS_DISABLE, 0), Ok(AltStackChange::Disable));
    assert_eq!(altstack_change(SS_DISABLE | i32::MIN, 0), Ok(AltStackChange::Disable));
    // SS_ONSTACK (1) and unknown bits are refused before the size is looked at.
    assert_eq!(altstack_change(1, 1 << 20), Err(AltStackError::Inval));
    assert_eq!(altstack_change(4, 1 << 20), Err(AltStackError::Inval));
    // Enabled: the MINSIGSTKSZ boundary is inclusive.
    assert_eq!(altstack_change(0, MINSIGSTKSZ - 1), Err(AltStackError::NoMem));
    assert_eq!(altstack_change(0, MINSIGSTKSZ), Ok(AltStackChange::Install));
    assert_eq!(altstack_change(i32::MIN, MINSIGSTKSZ), Ok(AltStackChange::Install));
}

// ── tkill_action ─────────────────────────────────────────────────────────────

const DISPOSITIONS: [Disposition; 3] = [Disposition::Ignore, Disposition::Default, Disposition::Handler];

/// Every target `tkill_action` can be asked about: no process, or one of the
/// three dispositions.
fn targets() -> impl Iterator<Item = Option<Disposition>> {
    core::iter::once(None).chain(DISPOSITIONS.into_iter().map(Some))
}

#[test]
fn fatal_by_default_is_linuxs_table() {
    // Ignored by default, or stop/continue (a no-op here): everything else kills.
    let not_fatal = [17, 18, 19, 20, 21, 22, 23, 28];
    for sig in 1..=64 {
        assert_eq!(fatal_by_default(sig), !not_fatal.contains(&sig), "sig {sig}");
    }
    for sig in [0, 65, 100, u64::MAX] {
        assert!(!fatal_by_default(sig), "sig {sig} is not a signal");
    }
    // The ones the pre-2026-11-04 table left out are fatal now.
    for sig in [10, 12, 16, 29, 30, 32, 34, 64] {
        assert!(fatal_by_default(sig), "sig {sig}");
    }
}

#[test]
fn a_thread_with_no_process_drops_everything() {
    for sig in 1..=64 {
        for mask in [0, u64::MAX, bit(sig)] {
            assert_eq!(tkill_action(sig, None, mask), TkillAction::Drop, "sig {sig} mask {mask:#x}");
        }
    }
}

#[test]
fn each_branch() {
    use Disposition::{Default, Handler, Ignore};
    use TkillAction::{Drop, Pend, PendInterrupt};
    const TERM: u64 = 15;
    const CHLD: u64 = 17;
    // SIGKILL: no mask, no handler, no ignore.
    for d in DISPOSITIONS {
        assert_eq!(tkill_action(SIGKILL, Some(d), u64::MAX), PendInterrupt);
        assert_eq!(tkill_action(SIGKILL, Some(d), 0), PendInterrupt);
    }
    assert_eq!(tkill_action(TERM, Some(Ignore), 0), Drop);
    assert_eq!(tkill_action(TERM, Some(Handler), 0), Pend);
    assert_eq!(tkill_action(TERM, Some(Handler), bit(TERM)), Pend);
    assert_eq!(tkill_action(CHLD, Some(Default), 0), Drop);
    assert_eq!(tkill_action(TERM, Some(Default), bit(TERM)), Pend);
    // A fatal default never acts inside `tkill`: pend and interrupt, and the
    // target's own return to user mode runs the exit (2026-11-11).
    assert_eq!(tkill_action(TERM, Some(Default), 0), PendInterrupt);
    // SIGUSR1 to a sibling thread with no handler kills the group, as on Linux.
    assert_eq!(tkill_action(10, Some(Default), 0), PendInterrupt);
    // Blocked signals are never discarded, whatever the disposition (Linux).
    assert_eq!(tkill_action(CHLD, Some(Default), bit(CHLD)), Pend);
    assert_eq!(tkill_action(TERM, Some(Ignore), bit(TERM)), Pend);
}

/// Exhaustive: every signal, target and blocked state, against the rules
/// stated as properties rather than as the function's own branches.
#[test]
fn exhaustive_sweep_holds_the_invariants() {
    let mut seen = [false; 3];
    for sig in 1..=64 {
        for target in targets() {
            for blocked in [false, true] {
                let mask = if blocked { bit(sig) } else { 0 };
                let a = tkill_action(sig, target, mask);
                seen[a as usize] = true;
                let ctx = (sig, target, blocked, a);
                let interrupts = a == TkillAction::PendInterrupt;
                // A thread with no process is never acted on.
                let Some(d) = target else {
                    assert_eq!(a, TkillAction::Drop, "{ctx:?}");
                    continue;
                };
                if sig == SIGKILL {
                    // SIGKILL cannot be blocked, ignored or handled.
                    assert!(interrupts, "{ctx:?}");
                    continue;
                }
                if blocked {
                    // Blocked: never lost, never an interrupt.
                    assert_eq!(a, TkillAction::Pend, "{ctx:?}");
                    continue;
                }
                // Unblocked: only a fatal default interrupts.
                assert_eq!(interrupts, d == Disposition::Default && fatal_by_default(sig), "{ctx:?}");
                if d == Disposition::Ignore {
                    assert_eq!(a, TkillAction::Drop, "{ctx:?}");
                }
                if d == Disposition::Handler {
                    assert_eq!(a, TkillAction::Pend, "{ctx:?}");
                }
            }
        }
    }
    assert!(seen.iter().all(|&s| s), "every action is reachable: {seen:?}");
}

/// Fuzz the mask: only the signal's own bit may matter. A seeded xorshift so a
/// failure reproduces.
#[test]
fn only_the_signals_own_mask_bit_matters() {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let all: std::vec::Vec<_> = targets().collect();
    for _ in 0..200_000 {
        let sig = next() % 64 + 1;
        let target = all[(next() % all.len() as u64) as usize];
        let mask = next();
        assert_eq!(
            tkill_action(sig, target, mask),
            tkill_action(sig, target, mask & bit(sig)),
            "sig {sig} target {target:?} mask {mask:#x}"
        );
    }
}

#[test]
fn action_words_and_disposition() {
    let a = Action::of(&[0x4000, SA_SIGINFO | SA_RESTORER, 0x5000, bit(10)]);
    assert_eq!((a.handler, a.restorer, a.mask), (0x4000, 0x5000, bit(10)));
    assert_eq!(a.disposition(), Disposition::Handler);
    assert_eq!(Action::of(&[SIG_DFL, 0, 0, 0]).disposition(), Disposition::Default);
    assert_eq!(Action::of(&[SIG_IGN, 0, 0, 0]).disposition(), Disposition::Ignore);
}

#[test]
fn mask_during_adds_the_signal_unless_nodefer_and_never_kill() {
    let a = Action::of(&[0x4000, 0, 0, bit(10) | bit(SIGKILL)]);
    assert_eq!(a.mask_during(2, bit(15)), bit(15) | bit(10) | bit(2));
    let nodefer = Action::of(&[0x4000, SA_NODEFER, 0, 0]);
    assert_eq!(nodefer.mask_during(2, 0), 0);
}

#[test]
fn restarts_needs_sa_restart_and_a_restartable_call() {
    let r = Action::of(&[0x4000, SA_RESTART, 0, 0]);
    assert!(r.restarts(63, &[101]));
    assert!(!r.restarts(101, &[101]));
    assert!(!Action::of(&[0x4000, 0, 0, 0]).restarts(63, &[]));
}

#[test]
fn next_deliverable_is_the_lowest_unblocked() {
    assert_eq!(next_deliverable(0, 0), None);
    assert_eq!(next_deliverable(bit(2) | bit(15), 0), Some(2));
    assert_eq!(next_deliverable(bit(2) | bit(15), bit(2)), Some(15));
    assert_eq!(next_deliverable(bit(2), bit(2)), None);
    // SIGKILL ignores the mask.
    assert_eq!(next_deliverable(bit(SIGKILL), u64::MAX), Some(SIGKILL));
}

#[test]
fn group_handler_thread_prefers_the_target_then_the_first_unblocking_sibling() {
    let term = 15;
    let blocks_term = bit(term);
    assert_eq!(group_handler_thread(&[], term), None);
    assert_eq!(group_handler_thread(&[0, 0, 0], term), Some(0), "target's own thread first");
    assert_eq!(group_handler_thread(&[blocks_term, blocks_term, 0, 0], term), Some(2), "first sibling that takes it");
    assert_eq!(group_handler_thread(&[blocks_term, blocks_term], term), Some(0), "all block: wait on the target");
    // Another signal's block is not this one's.
    assert_eq!(group_handler_thread(&[bit(10), 0], term), Some(0));
    // Exactly one index, never more, whatever the masks: the property the bug broke.
    for m in 0u64..16 {
        let masks = [m & 1, m & 2, m & 4, m & 8].map(|x| if x != 0 { blocks_term } else { 0 });
        let i = group_handler_thread(&masks, term).unwrap();
        assert!(masks[i] == 0 || masks.iter().all(|&x| x != 0));
    }
}

#[test]
fn handler_pick_folds_to_group_handler_thread() {
    let term = 15;
    let b = bit(term);
    let cases: [&[u64]; 6] = [&[], &[0], &[b, 0, 0], &[b, b], &[bit(10), b, 0], &[b, b, b, 0]];
    for masks in cases {
        let mut pick = HandlerPick::new(term);
        let mut stopped_at = None;
        for (i, &m) in masks.iter().enumerate() {
            if pick.offer(m) {
                stopped_at = Some(i);
                break;
            }
        }
        assert_eq!(pick.finish(), group_handler_thread(masks, term), "{masks:?}");
        if let Some(i) = stopped_at {
            assert_eq!(pick.finish(), Some(i), "stops at the thread it chose");
            assert!(pick.offer(0) && pick.finish() == Some(i), "later offers change nothing");
        }
    }
    // SIGKILL cannot be blocked: the target's own thread takes it even with every bit set.
    let mut pick = HandlerPick::new(9);
    assert!(pick.offer(u64::MAX));
    assert_eq!(pick.finish(), Some(0));
}
#[test]
fn sigchld_wait_uses_the_temporary_mask_and_defers_restore_only_for_delivery() {
    let chld = bit(17);
    let wait = WaitMask::new(chld, 0);
    assert_eq!(wait.saved, chld);
    assert_eq!(wait.effective, 0);
    assert!(wait.defer_restore(true, chld));
    assert!(!wait.defer_restore(false, chld)); // ready/timeout/error
    assert!(!wait.defer_restore(true, 0)); // external interruption, no handler
    let blocked = WaitMask::new(0, chld);
    assert!(!blocked.defer_restore(true, chld));
    assert!(blocked.defer_restore(true, chld | bit(10)));
}

#[test]
fn wait_masks_cannot_block_kill_or_stop_and_wakes_use_the_effective_mask() {
    let wait = WaitMask::new(0, u64::MAX);
    assert_eq!(wait.effective & UNBLOCKABLE, 0);
    assert!(wait.defer_restore(true, bit(SIGKILL)));
    assert!(wait.defer_restore(true, bit(SIGSTOP)));
    assert!(!wait.defer_restore(true, bit(17)));
    for sig in 1..=NSIG {
        let pending = bit(sig);
        assert_eq!(next_deliverable(pending, 0), Some(sig));
        assert_eq!(next_deliverable(pending, pending).is_some(), pending & UNBLOCKABLE != 0);
    }
}
