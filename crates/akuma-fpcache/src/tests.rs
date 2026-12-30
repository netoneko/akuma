//! `shrink` over a real PMM arena. One test: the cache and the PMM are process-wide statics.
use super::*;

const ARENA: usize = 32 * 1024 * 1024;

fn pmm() {
    let words: alloc::vec::Vec<u64> = alloc::vec![0; (ARENA + 4096) / 8];
    let base = (alloc::boxed::Box::leak(words.into_boxed_slice()).as_ptr() as usize).next_multiple_of(4096);
    akuma_pmm::register_config(akuma_pmm::PmmConfig {
        cow_ref_ledger: false,
        pmm_uaf_quarantine: false,
        pmm_premature_free_check: false,
    });
    akuma_pmm::register_hooks(akuma_pmm::PmmHooks {
        heap_reclaim: || 0,
        drain_retired: || 0,
        evict_clean_file_pages: |_| 0,
        shrink_page_cache: shrink,
    });
    akuma_pmm::init(base, ARENA, base);
}

fn key(inode: u32) -> FileKey {
    FileKey::try_from_raw(1, inode).expect("a real identity")
}

/// Fill one page, publish it, and drop the mapping's reference unless `mapped`.
fn cache_page(inode: u32, page: usize, mapped: bool) -> usize {
    let pa = akuma_pmm::alloc_page_zeroed().expect("arena");
    insert(key(inode), page * 4096, PhysFrame::new(pa), true);
    if !mapped {
        akuma_pmm::free_page(pa, 0);
    }
    pa
}

#[test]
fn unmapped_file_pages_come_back_and_mapped_ones_stay() {
    pmm();
    assert_eq!(shrink(10), 0, "off until init");
    init(ARENA * 16); // a cap no test page reaches
    assert_eq!(shrink(10), 0, "nothing cached");
    let before = akuma_pmm::free_count();

    // 3000 mapped pages first in key order: more than two scans' worth in front of the 100 free ones.
    let mapped: alloc::vec::Vec<usize> = (0..3000).map(|i| cache_page(5, i, true)).collect();
    for i in 0..100 {
        cache_page(9, i, false);
    }
    assert_eq!(akuma_pmm::free_count(), before - 3100, "cached pages are held");

    assert_eq!(shrink(40), 40, "exactly what was asked for");
    assert_eq!(shrink(500), 60, "all the rest, and no mapped page");
    assert_eq!(shrink(500), 0);
    assert_eq!(akuma_pmm::free_count(), before - 3000);
    assert_eq!(len(), 3000);
    let (hit, _) = lookup_and_ref(key(5), 0, false).expect("mapped pages are still cached");
    assert_eq!(hit.addr, mapped[0]);
    akuma_pmm::free_page(hit.addr, 0);

    // Unmapping makes them reclaimable, wherever the cursor stands.
    for &pa in &mapped {
        akuma_pmm::free_page(pa, 0);
    }
    assert_eq!(shrink(1), 1);
    assert_eq!(shrink(usize::MAX), 2999);
    assert_eq!((len(), akuma_pmm::free_count()), (0, before));

    // The yoga7's case: no page free, all of it in the cache. Both allocators must still answer.
    let mut i = 0;
    while akuma_pmm::free_count() > 0 {
        cache_page(7, i, false);
        i += 1;
    }
    let user = akuma_pmm::alloc_page_zeroed_user().expect("a user fault is served from the cache");
    while akuma_pmm::free_count() > 0 {
        cache_page(8, i, false);
        i += 1;
    }
    let kernel = akuma_pmm::alloc_page().expect("and so is a page table");
    akuma_pmm::free_page(user, 0);
    akuma_pmm::free_page(kernel, 0);
    shrink(usize::MAX);
    assert_eq!((len(), akuma_pmm::free_count()), (0, before));
}
