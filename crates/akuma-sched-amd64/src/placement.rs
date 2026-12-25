//! Boot-time AMD topology and the idle CPU preference. All masks use Akuma
//! indices. Only the boot-time join uses hardware IDs.
#![forbid(unsafe_code)]

/// One logical CPU's local observations.
#[derive(Clone, Copy)]
pub struct Cpu {
    apic: u32,
    core: u8,
    highest: Option<u8>,
    class: Option<u8>,
}

impl Cpu {
    /// AMD PPR, Fn8000_001E: EAX ExtendedApicId, EBX[7:0] CoreId, EBX[15:8]
    /// ThreadsPerCore minus one. Only SMT2 gives us the one-bit thread ID used here.
    /// Fn8000_0026 subleaf 0: EAX[30] Heterogeneous, EBX[31:28] CoreType.
    #[must_use]
    pub fn amd(
        apic: u32,
        ebx_1e: u32,
        highest: Option<u8>,
        leaf_26: Option<(u32, u32)>,
    ) -> Option<Self> {
        if (ebx_1e >> 8) & 0xff != 1 {
            return None;
        }
        let class = match leaf_26 {
            Some((eax, ebx)) if eax & (1 << 30) != 0 => match ebx >> 28 {
                0 => Some(2), // Zen
                1 => Some(1), // Zen compact
                _ => None,
            },
            _ => None,
        };
        Some(Self {
            apic,
            core: (ebx_1e & 0xff) as u8,
            highest: highest.filter(|&h| h != 0),
            class,
        })
    }
}

impl Cpu {
    /// The extended APIC id (Fn8000_001E EAX).
    #[must_use]
    pub fn apic(&self) -> u32 {
        self.apic
    }

    /// The physical core's id (Fn8000_001E EBX[7:0]); SMT siblings share it.
    #[must_use]
    pub fn core_id(&self) -> u8 {
        self.core
    }

    /// CPPC HighestPerf, when the register held a usable value.
    #[must_use]
    pub fn highest(&self) -> Option<u8> {
        self.highest
    }

    /// Fn8000_0026 CoreType on a heterogeneous part: `Some(false)` for a
    /// performance core, `Some(true)` for an efficiency (compact) core.
    #[must_use]
    pub fn efficiency(&self) -> Option<bool> {
        self.class.map(|c| c == 1)
    }
}

/// Two bytes per CPU. A missing (offline) sibling maps to the CPU itself.
#[derive(Clone, Copy)]
pub struct Topology<const N: usize> {
    rank: [u8; N],
    sibling: [u8; N],
    online: usize,
}

impl<const N: usize> Topology<N> {
    /// Use one scale across the machine. A reset CPPC register on even one
    /// CPU rules out CPPC. Equal values can still hide distinct core types.
    #[must_use]
    pub fn new(cpus: &[Option<Cpu>]) -> Option<Self> {
        let online = cpus.len();
        if !(2..=N.min(64)).contains(&online) {
            return None;
        }
        let mut topology = Self {
            rank: [0; N],
            sibling: [0; N],
            online,
        };
        for (i, &cpu) in cpus.iter().enumerate() {
            let id = cpu?.apic;
            topology.sibling[i] = i as u8;
            for (j, &other) in cpus[..i].iter().enumerate() {
                match id ^ other?.apic {
                    0 => return None,
                    1 => {
                        topology.sibling[i] = j as u8;
                        topology.sibling[j] = i as u8;
                    }
                    _ => {}
                }
            }
        }
        for use_cppc in [true, false] {
            for (rank, &cpu) in topology.rank.iter_mut().zip(cpus) {
                let cpu = cpu?;
                *rank = if use_cppc { cpu.highest } else { cpu.class }.unwrap_or(0);
            }
            let ranks = &topology.rank[..online];
            if !ranks.contains(&0)
                && ranks.iter().any(|&r| r != ranks[0])
                && ranks
                    .iter()
                    .enumerate()
                    .all(|(i, &r)| r == ranks[topology.sibling(i)])
            {
                return Some(topology);
            }
        }
        None
    }

    #[must_use]
    pub fn online(&self) -> usize {
        self.online
    }

    #[must_use]
    pub fn sibling(&self, cpu: usize) -> usize {
        usize::from(self.sibling[cpu])
    }

    #[must_use]
    pub fn rank(&self, cpu: usize) -> u8 {
        self.rank[cpu]
    }

    /// An idle or blocking picker can offer its own CPU. A picker whose
    /// caller could continue should use a free CPU before displacing it.
    /// With no eligible idle peer, proceed with the ordinary local claim.
    pub fn preferred_peer(
        &self,
        idle: u64,
        me: usize,
        displacing: bool,
        allowed: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        if me >= self.online {
            return None;
        }
        let bit = 1u64 << me;
        let free = if displacing { idle & !bit } else { idle | bit };
        self.best(free, Some(me), allowed).filter(|&i| i != me)
    }

    /// Prefer an empty physical core, then more performance, then the
    /// current picker on ties. Occupancy includes ineligible siblings.
    pub fn best(
        &self,
        idle: u64,
        local: Option<usize>,
        allowed: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut candidates = idle & akuma_affinity::online_mask(self.online);
        let mut best = None;
        let mut score = (false, 0, false);
        while candidates != 0 {
            let i = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            if allowed(i) {
                let empty = idle & (1 << self.sibling(i)) != 0;
                let next = (empty, self.rank(i), Some(i) == local);
                if next > score {
                    score = next;
                    best = Some(i);
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(id: u32, highest: u8) -> Option<Cpu> {
        Cpu::amd(id, 1 << 8, Some(highest), None)
    }

    #[test]
    fn shuffled_sparse_ids_fill_six_cores_then_their_siblings() {
        let ids = [18, 7, 25, 19, 4, 13, 12, 5, 6, 24, 20, 21];
        let cpus = ids.map(|id| cpu(id, if id < 8 { 196 } else { 144 }));
        let t = Topology::<16>::new(&cpus).unwrap();
        let mut idle = akuma_affinity::online_mask(ids.len());
        for i in 0..12 {
            let next = t.best(idle, None, |_| true).unwrap();
            assert_eq!(ids[t.sibling(next)], ids[next] ^ 1);
            assert_eq!(idle & (1 << t.sibling(next)) != 0, i < 6);
            assert_eq!(ids[next] < 8, i % 6 < 2);
            idle &= !(1 << next);
        }
        assert_eq!(t.best(idle, None, |_| true), None);
    }

    #[test]
    fn restrictions_and_local_ties() {
        let t = Topology::<4>::new(&[cpu(8, 180), cpu(9, 180), cpu(5, 140), cpu(4, 140)]).unwrap();
        let allowed =
            |pin, mask, reserved| move |i| akuma_affinity::can_run(pin, mask, reserved, i as u32);
        assert_eq!(t.best(15, Some(1), |_| true), Some(1));
        assert_eq!(t.best(15, Some(2), |_| true), Some(0));
        assert_eq!(t.best(14, Some(1), |_| true), Some(2));
        assert_eq!(t.best(14, None, allowed(None, 0, 12)), Some(1));
        assert_eq!(t.best(14, None, allowed(None, 8, 12)), Some(3));
        assert_eq!(t.best(14, None, allowed(Some(1), 0, 2)), Some(1));
        assert_eq!(t.best(14, None, allowed(Some(0), 0, 0)), None);
        assert_eq!(t.best(14, None, allowed(Some(1), 4, 0)), None);
    }

    #[test]
    fn a_racing_picker_leaves_work_for_the_better_idle_peer() {
        let t = Topology::<4>::new(&[cpu(2, 140), cpu(9, 180), cpu(3, 140), cpu(8, 180)]).unwrap();
        // The faster CPU is still idle even after its halt flag was claimed.
        assert_eq!(t.preferred_peer(15, 0, false, |_| true), Some(1));
        assert_eq!(t.preferred_peer(15, 1, false, |_| true), None);
        // Once it takes work, a compact core beats sharing with it.
        assert_eq!(t.preferred_peer(13, 3, false, |_| true), Some(0));
        assert_eq!(t.preferred_peer(13, 0, false, |_| true), None);
        // A busy picker can keep running, unless it alone can take the work.
        assert_eq!(t.preferred_peer(5, 1, true, |_| true), Some(0));
        assert_eq!(t.preferred_peer(5, 1, true, |i| i == 1), None);
        assert_eq!(t.preferred_peer(0, 1, true, |_| true), None);
    }

    #[test]
    fn every_eligible_idle_set_has_a_picker_that_will_claim() {
        let t = Topology::<4>::new(&[cpu(2, 140), cpu(9, 180), cpu(3, 140), cpu(8, 180)]).unwrap();
        for idle in 0u64..16 {
            for mask in 0u64..16 {
                let allowed = |i| mask & (1u64 << i) != 0;
                let target = t.best(idle, None, allowed);
                assert_eq!(target.is_some(), idle & mask != 0);
                if let Some(i) = target {
                    assert_eq!(t.preferred_peer(idle, i, false, allowed), None);
                }
            }
        }
    }

    #[test]
    fn facts_read_back() {
        let zen = Cpu::amd(13, 256 | 6, Some(166), Some((1 << 30, 0))).unwrap();
        assert_eq!((zen.apic(), zen.core_id(), zen.highest(), zen.efficiency()), (13, 6, Some(166), Some(false)));
        let compact = Cpu::amd(4, 256 | 2, Some(0), Some((1 << 30, 1 << 28))).unwrap();
        assert_eq!((compact.core_id(), compact.highest(), compact.efficiency()), (2, None, Some(true)));
        let uniform = Cpu::amd(4, 256, Some(120), Some((0, 0))).unwrap();
        assert_eq!(uniform.efficiency(), None);
    }

    #[test]
    fn reject_missing_inconsistent_or_uniform_facts() {
        let build = Topology::<2>::new;
        assert!(Cpu::amd(0, 0, Some(150), None).is_none());
        assert!(Cpu::amd(0, 3 << 8, Some(150), None).is_none());
        assert!(build(&[cpu(0, 180), None]).is_none());
        assert!(build(&[cpu(0, 180), cpu(0, 160)]).is_none());
        assert!(build(&[cpu(0, 180), cpu(1, 160)]).is_none());
        assert!(build(&[cpu(0, 180), cpu(2, 0)]).is_none());
        assert!(build(&[cpu(0, 180), cpu(2, 180)]).is_none());
    }

    #[test]
    fn use_a_single_scale_even_if_cppc_is_still_reset() {
        let zen = Cpu::amd(5, 256, Some(0), Some((1 << 30, 0)));
        let compact = Cpu::amd(9, 256, Some(160), Some((1 << 30, 1 << 28)));
        let t = Topology::<2>::new(&[compact, zen]).unwrap();
        assert_eq!(t.best(3, None, |_| true), Some(1));
        assert_eq!(t.sibling(1), 1);
        for leaf in [(0, 0), (1 << 30, 2 << 28)] {
            assert!(Topology::<2>::new(&[compact, Cpu::amd(5, 256, None, Some(leaf))]).is_none());
        }
    }
}
