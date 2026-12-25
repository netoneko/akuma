//! Fault decisions and ownership of a bounded window of cache references.
//! Kept independent of trap entry so these paths can run on the host.

use akuma_mmap::{FileBacking, MmapRegion, PhysFrame, Prot};
use akuma_mmu::FaultInstall;
use akuma_primitives::addr::{PAGE_SIZE, VirtAddr};

pub fn anonymous_protection(region: &MmapRegion) -> Option<Prot> {
    let prot = region.recorded_prot()?;
    (region.lazy
        && !region.shared_anon
        && region.shared_write.is_none()
        && region.file.is_none()
        && !prot.is_none())
    .then_some(prot)
}

/// The file and window index of a complete `count`-page window starting at
/// `page` in a private file mapping with an explicit protection, or `None`.
/// The caller still checks that the protection maps read-only to ring 3, and
/// asks the cache for the run: this decides only that the window is wholly
/// inside the region, so read-ahead never crosses into a neighbour.
pub fn file_window(region: &MmapRegion, page: VirtAddr, count: usize) -> Option<(FileBacking, usize, Prot)> {
    let file = region.file?;
    let prot = region.recorded_prot()?;
    if region.shared_anon || region.shared_write.is_some() || prot.is_none() {
        return None;
    }
    let first = page.get().checked_sub(region.start_va)? / PAGE_SIZE;
    (first.checked_add(count)? <= region.pages).then_some((file, first, prot))
}

/// A short final page needs a private zero tail. Never run past the
/// region, into ELF padding, or around the end of the offset space.
pub fn window_offset(file: FileBacking, first: usize, count: usize) -> Option<usize> {
    let last = first.checked_add(count.checked_sub(1)?)?;
    if file.lead != 0 || file.page_source(last).1 != PAGE_SIZE {
        return None;
    }
    let (offset, _) = file.page_source(first);
    offset.checked_add(count.checked_mul(PAGE_SIZE)?)?;
    Some(offset)
}

/// The caller holds the AS lock. Only adopted references stay with the
/// space. Record those in a mask so disposal runs outside the lock.
/// Stop on OOM but keep the fault served if only read-ahead failed.
pub fn install_window<const N: usize>(
    base: VirtAddr,
    frames: &[PhysFrame; N],
    mut install: impl FnMut(VirtAddr, PhysFrame) -> FaultInstall,
) -> (u32, u32, bool) {
    const { assert!(N <= u32::BITS as usize) };
    let mut adopted = 0u32;
    let mut mapped = 0;
    for (i, &frame) in frames.iter().enumerate() {
        match install(base + i * PAGE_SIZE, frame) {
            FaultInstall::Failed => return (adopted, mapped, i != 0),
            FaultInstall::Present => continue,
            FaultInstall::Adopted => adopted |= 1 << i,
            FaultInstall::Alias => {}
        }
        mapped += 1;
    }
    (adopted, mapped, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: FileBacking = FileBacking {
        mount_id: 1,
        inode: 2,
        offset: 4096,
        filesz: 8192,
        lead: 0,
    };

    #[test]
    fn only_explicit_private_lazy_anonymous_regions_qualify() {
        let anon = || MmapRegion::demand_paged(0, 1, Some(Prot::RW_NO_EXEC));
        assert_eq!(anonymous_protection(&anon()), Some(Prot::RW_NO_EXEC));
        for region in [
            anon().shared_anon(),
            anon().file_backed(FILE),
            MmapRegion::inherited_with_prot(0, 1, Prot::RW_NO_EXEC),
            MmapRegion::demand_paged(0, 1, Some(Prot::NONE)),
            MmapRegion::demand_paged(0, 1, None),
        ] {
            assert!(anonymous_protection(&region).is_none());
        }
    }

    #[test]
    fn file_window_stays_inside_a_private_file_region() {
        let file = || MmapRegion::demand_paged(0x10000, 32, Some(Prot::RO)).file_backed(FILE);
        let at = |pages: usize| VirtAddr::new(0x10000 + pages * PAGE_SIZE);
        assert_eq!(file_window(&file(), at(0), 16), Some((FILE, 0, Prot::RO)));
        assert_eq!(file_window(&file(), at(16), 16).map(|w| w.1), Some(16));
        assert_eq!(file_window(&file(), at(17), 16), None);
        assert_eq!(file_window(&file(), VirtAddr::new(0x0f000), 1), None);
        for region in [
            MmapRegion::demand_paged(0x10000, 32, Some(Prot::RO)),
            file().shared_anon(),
            MmapRegion::demand_paged(0x10000, 32, Some(Prot::NONE)).file_backed(FILE),
            MmapRegion::demand_paged(0x10000, 32, None).file_backed(FILE),
        ] {
            assert!(file_window(&region, at(0), 16).is_none());
        }
    }

    #[test]
    fn cache_run_requires_complete_file_pages() {
        assert_eq!(window_offset(FILE, 1, 1), Some(8192));
        assert_eq!(window_offset(FILE, 1, 2), None);
        assert_eq!(
            window_offset(
                FileBacking {
                    filesz: 8191,
                    ..FILE
                },
                0,
                2
            ),
            None
        );
        assert_eq!(window_offset(FileBacking { lead: 1, ..FILE }, 0, 1), None);
        assert_eq!(
            window_offset(
                FileBacking {
                    offset: usize::MAX,
                    ..FILE
                },
                0,
                1
            ),
            None
        );
    }

    #[test]
    fn aliases_present_pages_and_an_unattempted_tail_all_return_their_pins() {
        use FaultInstall::{Adopted, Alias, Failed, Present};
        let frames = [PhysFrame::new(4096); 6];
        let mut outcomes = [Adopted, Alias, Present, Adopted, Failed].into_iter();
        let result = install_window(VirtAddr::new(0), &frames, |_, _| outcomes.next().unwrap());
        assert_eq!(result, (0b1001, 3, true));
        assert_eq!(
            install_window(VirtAddr::new(0), &frames, |_, _| Failed),
            (0, 0, false)
        );
    }
}
