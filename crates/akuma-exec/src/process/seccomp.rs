// SPDX-License-Identifier: BSD-2-Clause
//! Per-thread seccomp state, shared immutably with children at fork or clone.

use akuma_primitives::errno::Errno;
use akuma_seccomp::{Data, FILTER_OVERHEAD, MAX_INSNS_PER_PATH, Program, Verdict};
use alloc::sync::Arc;
use spinning_top::Spinlock;

use crate::runtime::with_irqs_disabled;

#[derive(Clone, Default)]
struct State {
    no_new_privs: bool,
    head: Option<Arc<Filter>>,
}

struct Filter {
    program: Program,
    older: Option<Arc<Self>>,
    path_cost: usize,
}

impl Drop for Filter {
    fn drop(&mut self) {
        // A chain can hold thousands of one-instruction filters. Unlink the
        // unique tail iteratively so teardown uses constant stack space.
        let mut older = self.older.take();
        while let Some(link) = older {
            let Some(mut filter) = Arc::into_inner(link) else {
                break;
            };
            older = filter.older.take();
        }
    }
}

#[derive(Default)]
pub struct Seccomp(Spinlock<State>);

/// Serializes every filter install, so a `TSYNC`'s ancestry check and its swap see no install in between.
/// Installs are rare (a sandbox sets up once per process); evaluation never takes it.
static INSTALLS: Spinlock<()> = Spinlock::new(());

/// Why a `TSYNC` install failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tsync {
    /// The thread (its `gettid` id) has a filter the caller's chain does not contain; Linux returns that id.
    Diverged(u64),
    /// Allocation or size failure.
    Errno(Errno),
}

fn ptr_eq(a: Option<&Arc<Filter>>, b: Option<&Arc<Filter>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// Whether `theirs` is no filter at all or one of the filters in `chain` (the chain's head or older).
fn is_ancestor(theirs: Option<&Arc<Filter>>, chain: Option<&Arc<Filter>>) -> bool {
    let Some(theirs) = theirs else { return true };
    let mut next = chain.map(|c| &**c);
    while let Some(f) = next {
        if core::ptr::eq(f, &**theirs) {
            return true;
        }
        next = f.older.as_deref();
    }
    false
}

impl Seccomp {
    /// Snapshot the calling thread's settings. A later install affects only
    /// that thread. The existing immutable chain needs no new allocation.
    #[must_use]
    pub fn inherit(&self) -> Self {
        Self(Spinlock::new(self.0.lock().clone()))
    }

    pub fn set_no_new_privs(&self) {
        self.0.lock().no_new_privs = true;
    }

    #[must_use]
    pub fn no_new_privs(&self) -> bool {
        self.0.lock().no_new_privs
    }

    #[must_use]
    pub fn has_filter(&self) -> bool {
        self.0.lock().head.is_some()
    }

    fn path_cost(head: Option<&Filter>, len: usize) -> usize {
        head.map_or(len, |filter| len + filter.path_cost + FILTER_OVERHEAD)
    }

    #[must_use]
    pub fn has_room(&self, len: usize) -> bool {
        Self::path_cost(self.0.lock().head.as_deref(), len) <= MAX_INSNS_PER_PATH
    }

    /// A new filter above the current chain. Allocated with no seccomp lock held, so the allocator may reclaim.
    fn build(&self, program: Program) -> Result<Arc<Filter>, Errno> {
        let older = self.0.lock().head.clone();
        let path_cost = Self::path_cost(older.as_deref(), program.instruction_count());
        if path_cost > MAX_INSNS_PER_PATH {
            return Err(Errno::ENOMEM);
        }
        Arc::try_new(Filter {
            program,
            older,
            path_cost,
        })
        .map_err(|_| Errno::ENOMEM)
    }

    /// Re-parent the unpublished `filter` onto `head` if a sibling's `TSYNC` replaced the chain since
    /// [`Self::build`] read it. No allocation: the new parent is a clone of a live `Arc`.
    fn rebase(filter: &mut Arc<Filter>, head: Option<&Arc<Filter>>) -> Result<(), Errno> {
        if ptr_eq(filter.older.as_ref(), head) {
            return Ok(());
        }
        let f = Arc::get_mut(filter).ok_or(Errno::EAGAIN)?;
        let path_cost = Self::path_cost(head.map(|h| &**h), f.program.instruction_count());
        if path_cost > MAX_INSNS_PER_PATH {
            return Err(Errno::ENOMEM);
        }
        f.older = head.cloned();
        f.path_cost = path_cost;
        Ok(())
    }

    /// Install `program` on the calling thread only.
    pub fn install(&self, program: Program) -> Result<(), Errno> {
        let mut filter = self.build(program)?;
        with_irqs_disabled(|| {
            let _installs = INSTALLS.lock();
            let mut state = self.0.lock();
            Self::rebase(&mut filter, state.head.as_ref())?;
            state.head = Some(filter);
            Ok(())
        })
    }

    /// `SECCOMP_FILTER_FLAG_TSYNC`: install `program` on the calling thread (`pid`, of group `tgid`) and make it
    /// the whole chain of every other thread of the group.
    ///
    /// Each other thread's chain must already be one of the caller's (none, or an ancestor of the caller's
    /// current filter): a thread that installed a filter of its own would lose it. Such a thread fails the call
    /// with [`Tsync::Diverged`] naming it, and nothing changes, as on Linux. With `no_new_privs` set on the
    /// caller, every thread gets it too.
    ///
    /// The ancestry check and the swap run under [`INSTALLS`] with interrupts off and allocate nothing: a
    /// sibling's old chain is an ancestor of the new one, so dropping its reference never frees a filter.
    ///
    /// # Errors
    /// [`Tsync::Diverged`] with the thread's id; [`Tsync::Errno`] for an allocation or size failure.
    pub fn install_tsync(&self, pid: super::Pid, tgid: super::Pid, program: Program) -> Result<(), Tsync> {
        let mut filter = self.build(program).map_err(Tsync::Errno)?;
        with_irqs_disabled(|| {
            let _installs = INSTALLS.lock();
            let (nnp, caller_head) = {
                let state = self.0.lock();
                (state.no_new_privs, state.head.clone())
            };
            Self::rebase(&mut filter, caller_head.as_ref()).map_err(Tsync::Errno)?;
            let mut diverged = None;
            super::table::for_each_process(|p| {
                if diverged.is_none() && p.tgid == tgid && p.pid != pid {
                    let theirs = p.seccomp.0.lock().head.clone();
                    if !is_ancestor(theirs.as_ref(), caller_head.as_ref()) {
                        // The id `gettid` returns: the thread slot, falling back to the row's pid for a row
                        // whose thread has already gone.
                        diverged = Some(p.thread_id.get_live().map_or(u64::from(p.pid), |t| t as u64));
                    }
                }
            });
            if let Some(tid) = diverged {
                return Err(Tsync::Diverged(tid));
            }
            super::table::for_each_process(|p| {
                if p.tgid == tgid && p.pid != pid {
                    let mut state = p.seccomp.0.lock();
                    state.head = Some(Arc::clone(&filter));
                    state.no_new_privs |= nnp;
                }
            });
            self.0.lock().head = Some(filter);
            Ok(())
        })
    }

    #[must_use]
    pub fn evaluate(&self, data: &Data) -> Verdict {
        let state = self.0.lock();
        let mut verdict = Verdict::ALLOW;
        let mut next = state.head.as_deref();
        while let Some(filter) = next {
            verdict.consider(filter.program.evaluate(data));
            next = filter.older.as_deref();
        }
        verdict
    }
}
