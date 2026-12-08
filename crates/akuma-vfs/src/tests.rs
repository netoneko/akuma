#[cfg(test)]
mod path_tests {
    extern crate alloc;
    use alloc::vec::Vec;
    use crate::path::*;

    #[test]
    fn canonicalize_basic() {
        assert_eq!(canonicalize_path("/foo/bar"), "/foo/bar");
        assert_eq!(canonicalize_path("/foo/./bar"), "/foo/bar");
        assert_eq!(canonicalize_path("/foo/../bar"), "/bar");
        assert_eq!(canonicalize_path("/"), "/");
        assert_eq!(canonicalize_path(""), "/");
    }

    #[test]
    fn canonicalize_double_dots_at_root() {
        assert_eq!(canonicalize_path("/.."), "/");
        assert_eq!(canonicalize_path("/../foo"), "/foo");
    }

    #[test]
    fn resolve_path_absolute() {
        assert_eq!(resolve_path("/home", "/etc/passwd"), "/etc/passwd");
    }

    #[test]
    fn resolve_path_relative() {
        assert_eq!(resolve_path("/home/user", "docs/file.txt"), "/home/user/docs/file.txt");
        assert_eq!(resolve_path("/", "foo"), "/foo");
    }

    /// `resolve_path("/", p)` is what the kernel's `vfs::resolve_without_cwd`
    /// uses when there is no current process to take a CWD from. It replaced a
    /// local `normalize_path_owned` that trimmed trailing slashes and prepended a
    /// leading one but did **not** resolve `.` / `..` — so `..` was resolved when
    /// a process existed and left in the path when one did not, with both arms
    /// feeding the same `MountSet::resolve_arc`.
    ///
    /// The first group is where the two agreed; the second is the correction.
    #[test]
    fn resolve_path_at_root_is_the_no_cwd_normaliser() {
        // Unchanged from the old local helper.
        assert_eq!(resolve_path("/", ""), "/");
        assert_eq!(resolve_path("/", "/"), "/");
        assert_eq!(resolve_path("/", "/foo/"), "/foo");
        assert_eq!(resolve_path("/", "foo"), "/foo");
        assert_eq!(resolve_path("/", "/foo/bar"), "/foo/bar");

        // The correction: `..` and `.` are now resolved here too, so a path does
        // not mean two different things depending on whether a process is current.
        assert_eq!(resolve_path("/", "foo/../bar"), "/bar");
        assert_eq!(resolve_path("/", "./foo"), "/foo");
        assert_eq!(resolve_path("/", "foo/./bar/"), "/foo/bar");
        // Escaping above root clamps rather than producing a relative path.
        assert_eq!(resolve_path("/", "../../etc"), "/etc");
    }

    #[test]
    fn split_path_basic() {
        assert_eq!(split_path("/foo/bar/baz"), ("foo/bar", "baz"));
        assert_eq!(split_path("/single"), ("", "single"));
    }

    #[test]
    fn path_components_basic() {
        let c = |p| path_components(p).collect::<Vec<_>>();
        assert_eq!(c("/foo/bar/baz"), ["foo", "bar", "baz"]);
        assert_eq!(c("/"), Vec::<&str>::new());
        assert_eq!(c("//foo///bar//"), ["foo", "bar"]);
    }

    /// `..` must cross the base/relative boundary, and must clamp at the root
    /// rather than escaping it — the two properties `resolve_path`'s
    /// single-allocation rewrite had to preserve.
    #[test]
    fn resolve_path_dotdot_crosses_base_and_clamps_at_root() {
        assert_eq!(resolve_path("/a", "../b"), "/b");
        assert_eq!(resolve_path("/a/b/c", "../../d"), "/a/d");
        assert_eq!(resolve_path("/", ".."), "/");
        assert_eq!(resolve_path("/a", "../../../.."), "/");
        assert_eq!(canonicalize_path("/.."), "/");
        assert_eq!(canonicalize_path("../.."), "/");
        assert_eq!(canonicalize_path("/a/./b/../c"), "/a/c");
        // A relative base behaves as it always did: no leading slash invented.
        assert_eq!(resolve_path("/x", "y/../z"), "/x/z");
    }
}

#[cfg(test)]
 mod mount_tests {
     extern crate alloc;
     use alloc::sync::Arc;
#[allow(unused_imports)]
     use crate::{MountTable, MemoryFilesystem, MountSnapshot, Filesystem, FsError, MS_RDONLY};

    #[test]
    fn mount_and_resolve() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        let (fs, rel) = mt.resolve("/foo/bar").unwrap();
        assert_eq!(fs.name(), "memfs");
        assert_eq!(rel, "/foo/bar");
    }

    #[test]
    fn mount_nested() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/tmp", Arc::new(MemoryFilesystem::new())).unwrap();
        let (fs, rel) = mt.resolve("/tmp/file").unwrap();
        assert_eq!(fs.name(), "memfs");
        assert_eq!(rel, "/file");
    }

    #[test]
    fn mount_duplicate_fails() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        let r = mt.mount("/", Arc::new(MemoryFilesystem::new()));
        assert!(r.is_err());
    }

    #[test]
    fn unmount() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/tmp", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.unmount("/tmp").unwrap();
        let (_, rel) = mt.resolve("/tmp/file").unwrap();
        assert_eq!(rel, "/tmp/file"); // falls through to root
    }

    #[test]
    fn child_mount_points() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/proc", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/tmp", Arc::new(MemoryFilesystem::new())).unwrap();
        let children = mt.child_mount_points("/");
        assert_eq!(children.len(), 2);
    }

    #[test]
    fn list_mounts() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/tmp", Arc::new(MemoryFilesystem::new())).unwrap();
        let mounts = mt.list_mounts();
        assert_eq!(mounts.len(), 2);
    }

    #[test]
    fn mount_with_records_source_and_rdonly_flag() {
        let mut mt = MountTable::new();
        mt.mount_with("/data", Some("/dev/vdb"), MS_RDONLY | 0x4000 /* ignored bits dropped */,
                      Arc::new(MemoryFilesystem::new())).unwrap();
        let mut rows = [MountSnapshot::EMPTY; 4];
        let n = mt.copy_mounts_into(&mut rows);
        assert_eq!(n, 1);
        assert_eq!(rows[0].path, "/data");
        assert_eq!(rows[0].source, Some("/dev/vdb"));
        assert_eq!(rows[0].fs_type, "memfs");
        assert_eq!(rows[0].flags, MS_RDONLY);
    }

    #[test]
    fn mount_ids_are_unique_and_never_reused() {
        // The property the file page cache depends on: an inode number is only
        // meaningful next to the mount that issued it, so two mounts must never
        // share an id — and an unmounted id must never come back, or a stale
        // cached page would match the filesystem that replaced it.
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/a", Arc::new(MemoryFilesystem::new())).unwrap();
        let root = mt.resolve_arc_full("/x").unwrap().id;
        let a = mt.resolve_arc_full("/a/x").unwrap().id;
        assert_ne!(root, a, "two mounts must not share an id");
        assert_ne!(root, 0, "0 means 'no identity' and is never issued");

        mt.unmount("/a").unwrap();
        mt.mount("/a", Arc::new(MemoryFilesystem::new())).unwrap();
        let a2 = mt.resolve_arc_full("/a/x").unwrap().id;
        assert_ne!(a2, a, "an unmounted id must never be reissued");
        assert_ne!(a2, root);
    }

    #[test]
    fn fs_by_id_finds_the_mount_and_forgets_it_on_unmount() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/data", Arc::new(MemoryFilesystem::new())).unwrap();
        let data = mt.resolve_arc_full("/data/f").unwrap();

        let found = mt.fs_by_id(data.id).expect("live mount resolves by id");
        assert!(Arc::ptr_eq(&found, &data.fs), "must be the same filesystem");

        mt.unmount("/data").unwrap();
        assert!(
            mt.fs_by_id(data.id).is_none(),
            "an unmounted id must stop resolving rather than land on another mount",
        );
    }

    #[test]
    fn re_rooting_mints_a_new_id() {
        // `replace_pristine_root` swaps the filesystem under `/`. Anything keyed
        // on the old id belongs to the jail being replaced, so the overlay must
        // not inherit it.
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        let before = mt.resolve_arc_full("/x").unwrap().id;
        mt.replace_pristine_root("memfs", Arc::new(MemoryFilesystem::new()))
            .unwrap();
        let after = mt.resolve_arc_full("/x").unwrap().id;
        assert_ne!(before, after, "a re-rooted mount must not keep its identity");
        assert!(mt.fs_by_id(before).is_none(), "the old id must stop resolving");
    }

    #[test]
    fn resolve_arc_full_agrees_with_the_narrower_resolvers() {
        // The two older resolvers delegate here; if they ever diverge, the
        // mount-matching rules have been forked.
        let mut mt = MountTable::new();
        mt.mount_with("/", Some("/dev/vda"), 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount_with("/ro", None, MS_RDONLY, Arc::new(MemoryFilesystem::new())).unwrap();
        for path in ["/etc/passwd", "/ro", "/ro/file", "/"] {
            let full = mt.resolve_arc_full(path).unwrap();
            let (fs, rel, flags) = mt.resolve_arc_with_flags(path).unwrap();
            assert!(Arc::ptr_eq(&fs, &full.fs), "{path}: fs differs");
            assert_eq!(rel, full.rel, "{path}: rel differs");
            assert_eq!(flags, full.flags, "{path}: flags differ");
        }
    }

    #[test]
    fn resolve_arc_with_flags_reports_resolved_mount() {
        let mut mt = MountTable::new();
        mt.mount_with("/", Some("/dev/vda"), 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount_with("/ro", None, MS_RDONLY, Arc::new(MemoryFilesystem::new())).unwrap();
        let (_, _, flags_root) = mt.resolve_arc_with_flags("/etc/passwd").unwrap();
        let (_, _, flags_ro) = mt.resolve_arc_with_flags("/ro/file").unwrap();
        assert_eq!(flags_root, 0);
        assert_eq!(flags_ro, MS_RDONLY);
    }

    #[test]
    fn remount_flips_rdonly() {
        let mut mt = MountTable::new();
        mt.mount_with("/", Some("/dev/vda"), 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.remount("/", MS_RDONLY).unwrap();
        assert_eq!(mt.resolve_arc_with_flags("/x").unwrap().2, MS_RDONLY);
        mt.remount("/", 0).unwrap();
        assert_eq!(mt.resolve_arc_with_flags("/x").unwrap().2, 0);
        assert!(matches!(mt.remount("/nope", 0), Err(FsError::NotFound)));
    }

    #[test]
    fn set_readonly_one_mount_or_the_tree_below_it() {
        let mut mt = MountTable::new();
        mt.mount_with("/", None, 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount_with("/a", None, 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount_with("/a/b", None, 0, Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount_with("/ab", None, 0, Arc::new(MemoryFilesystem::new())).unwrap();
        let ro = |mt: &MountTable, p: &str| mt.resolve_arc_with_flags(p).unwrap().2 & MS_RDONLY != 0;
        // Not recursive: /a only.
        assert_eq!(mt.set_readonly("/a", Some(true), false), Ok(1));
        assert!(ro(&mt, "/a/x") && !ro(&mt, "/a/b/x") && !ro(&mt, "/ab/x"));
        // Recursive: /a and /a/b, but not /ab, which only shares the prefix text.
        assert_eq!(mt.set_readonly("/a", Some(true), true), Ok(2));
        assert!(ro(&mt, "/a/b/x") && !ro(&mt, "/ab/x"));
        assert_eq!(mt.set_readonly("/", Some(false), true), Ok(4));
        assert!(!ro(&mt, "/a/b/x") && !ro(&mt, "/x"));
        // None: a mount point is required, nothing changes.
        assert_eq!(mt.set_readonly("/a", None, true), Ok(0));
        assert!(matches!(mt.set_readonly("/a/x", Some(true), false), Err(FsError::NotFound)));
    }

    #[test]
    fn copy_mounts_into_truncates_to_buffer() {
        let mut mt = MountTable::new();
        mt.mount("/", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/a", Arc::new(MemoryFilesystem::new())).unwrap();
        mt.mount("/b", Arc::new(MemoryFilesystem::new())).unwrap();
        let mut rows = [MountSnapshot::EMPTY; 2];
        let n = mt.copy_mounts_into(&mut rows);
        assert_eq!(n, 2);
        // Longest-first ordering means "/" is beyond the truncation point.
        assert!(rows.iter().all(|r| r.path != "/"));
    }
}

#[cfg(test)]
mod memfs_tests {
    use crate::{MemoryFilesystem, Filesystem, FsError};

    #[test]
    fn write_and_read_file() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/docs").unwrap();
        fs.write_file("/docs/hello.txt", b"hello world").unwrap();
        let data = fs.read_file("/docs/hello.txt").unwrap();
        assert_eq!(data, b"hello world");
    }

    #[test]
    fn read_nonexistent() {
        let fs = MemoryFilesystem::new();
        assert!(fs.read_file("/nope").is_err());
    }

    #[test]
    fn create_and_list_dir() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/sub").unwrap();
        fs.write_file("/sub/a.txt", b"a").unwrap();
        fs.write_file("/sub/b.txt", b"b").unwrap();
        let entries = fs.read_dir("/sub").unwrap();
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn remove_file() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"data").unwrap();
        assert!(fs.exists("/d/f"));
        fs.remove_file("/d/f").unwrap();
        assert!(!fs.exists("/d/f"));
    }

    #[test]
    fn remove_nonempty_dir_fails() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"x").unwrap();
        assert!(fs.remove_dir("/d").is_err());
    }

    #[test]
    fn read_at() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"hello world").unwrap();
        let mut buf = [0u8; 5];
        let n = fs.read_at("/d/f", 6, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf, b"world");
    }

    #[test]
    fn write_at() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"hello world").unwrap();
        fs.write_at("/d/f", 6, b"WORLD").unwrap();
        let data = fs.read_file("/d/f").unwrap();
        assert_eq!(data, b"hello WORLD");
    }


    #[test]
    fn metadata() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"abc").unwrap();

        let m = fs.metadata("/d/f").unwrap();
        assert!(!m.is_dir);
        assert_eq!(m.size, 3);

        let m = fs.metadata("/d").unwrap();
        assert!(m.is_dir);
    }

    #[test]
    fn max_size_enforcement() {
        let fs = MemoryFilesystem::with_max_size(10);
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/small", b"hi").unwrap();
        let r = fs.write_file("/d/big", b"this is too long!");
        assert!(r.is_err());
    }

    #[test]
    fn rename_file() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/old", b"data").unwrap();
        fs.rename("/d/old", "/d/new").unwrap();
        assert!(!fs.exists("/d/old"));
        assert_eq!(fs.read_file("/d/new").unwrap(), b"data");
    }

    #[test]
    fn rename_to_existing_fails() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/src", b"source").unwrap();
        fs.write_file("/d/dst", b"destination").unwrap();
        let r = fs.rename("/d/src", "/d/dst");
        assert!(matches!(r, Err(FsError::AlreadyExists)));
        assert_eq!(fs.read_file("/d/src").unwrap(), b"source");
        assert_eq!(fs.read_file("/d/dst").unwrap(), b"destination");
    }

    #[test]
    fn rename_nonexistent_fails() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        let r = fs.rename("/d/nope", "/d/dst");
        assert!(matches!(r, Err(FsError::NotFound)));
    }

    #[test]
    fn rename_across_directories() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/a").unwrap();
        fs.create_dir("/b").unwrap();
        fs.write_file("/a/file", b"moved").unwrap();
        fs.rename("/a/file", "/b/file").unwrap();
        assert!(!fs.exists("/a/file"));
        assert_eq!(fs.read_file("/b/file").unwrap(), b"moved");
    }

    #[test]
    fn rename_preserves_content_on_failure() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/src", b"important").unwrap();
        let _ = fs.rename("/d/src", "/nonexistent_dir/dst");
        assert!(fs.exists("/d/src"));
        assert_eq!(fs.read_file("/d/src").unwrap(), b"important");
    }

    #[test]
    fn stats() {
        let fs = MemoryFilesystem::with_max_size(4096 * 100);
        let s = fs.stats().unwrap();
        assert_eq!(s.block_size, 4096);
        assert_eq!(s.total_blocks, 100);
    }

    /// Simulates O_APPEND: write initial data, then append using write_at at file size.
    /// This is exactly what Go's `pack r` does with _pkg_.a archives.
    #[test]
    fn write_at_file_size_simulates_o_append() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/tmp").unwrap();

        let header = b"!<arch>\n";
        let member1 = b"__.PKGDEF original compile data";
        let mut initial = Vec::new();
        initial.extend_from_slice(header);
        initial.extend_from_slice(member1);
        fs.write_file("/tmp/pkg.a", &initial).unwrap();

        let size_before = fs.metadata("/tmp/pkg.a").unwrap().size as usize;
        assert_eq!(size_before, header.len() + member1.len());

        let new_member = b"cpu.o appended by pack r";
        fs.write_at("/tmp/pkg.a", size_before, new_member).unwrap();

        let result = fs.read_file("/tmp/pkg.a").unwrap();
        assert_eq!(&result[..8], b"!<arch>\n", "archive header must be preserved");
        assert_eq!(result.len(), initial.len() + new_member.len());
        assert_eq!(&result[initial.len()..], new_member);
    }

    /// Writing at offset 0 on an existing file must overwrite, not append.
    #[test]
    fn write_at_zero_overwrites() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/tmp").unwrap();
        fs.write_file("/tmp/f", b"AAAAAAAAAA").unwrap();
        fs.write_at("/tmp/f", 0, b"BB").unwrap();
        let data = fs.read_file("/tmp/f").unwrap();
        assert_eq!(&data, b"BBAAAAAAAA");
    }

    /// Files are inodes now: rename keeps the number, the by-inode operations reach the file, and an unlinked file that an fd
    /// or mapping pins (`InodePin`) lives on until the last pin drops. This is what lets a memfd live here instead of on ext2.
    /// One test, because the pin table is process-wide and nothing else in this crate pins.
    #[test]
    fn inodes_outlive_their_name_while_pinned() {
        let fs = MemoryFilesystem::new();
        assert_ne!(fs.identity(), 0);
        assert_ne!(fs.identity(), MemoryFilesystem::new().identity(), "every instance has its own identity");

        fs.write_file("/a", b"abc").unwrap();
        let ino = fs.resolve_inode("/a").unwrap();
        assert_eq!(fs.metadata("/a").unwrap().inode, u64::from(ino));
        fs.rename("/a", "/b").unwrap();
        assert_eq!(fs.resolve_inode("/b").unwrap(), ino, "rename keeps the inode");

        // ftruncate grows with zeros, by path and by inode.
        fs.truncate("/b", 8).unwrap();
        fs.truncate_by_inode(ino, 4096).unwrap();
        let mut buf = [0xAAu8; 8];
        assert_eq!(fs.read_at_by_inode(ino, 0, &mut buf).unwrap(), 8);
        assert_eq!(&buf, b"abc\0\0\0\0\0");
        assert_eq!(fs.write_at_by_inode(ino, 4000, b"zz").unwrap(), 2);
        assert_eq!(fs.metadata_by_inode(ino).unwrap().size, 4096);

        // Unlinked while pinned: the name goes, the bytes stay reachable.
        let pin = akuma_primitives::InodePin::new(ino);
        fs.remove_file("/b").unwrap();
        assert!(!fs.exists("/b"));
        assert_eq!(fs.orphan_count(), 1);
        let mut two = [0u8; 2];
        fs.read_at_by_inode(ino, 4000, &mut two).unwrap();
        assert_eq!(&two, b"zz");
        assert_eq!(fs.metadata_by_inode(ino).unwrap().links, Some(0));

        // The last pin drops: the next operation frees it.
        drop(pin);
        assert_eq!(fs.orphan_count(), 0);
        assert_eq!(fs.read_at_by_inode(ino, 0, &mut two), Err(FsError::NotFound));

        // Unlinked with no pin: freed at once.
        fs.write_file("/c", b"x").unwrap();
        let c = fs.resolve_inode("/c").unwrap();
        fs.remove_file("/c").unwrap();
        assert_eq!(fs.orphan_count(), 0);
        assert_eq!(fs.metadata_by_inode(c).map(|m| m.size), Err(FsError::NotFound));

        // A directory has no inode to give: its fds keep working by path.
        fs.create_dir("/d").unwrap();
        assert_eq!(fs.resolve_inode("/d"), Err(FsError::NotSupported));
    }

    #[test]
    fn max_size_refuses_growth_but_allows_shrink() {
        let fs = MemoryFilesystem::with_max_size(8192);
        fs.write_file("/f", b"").unwrap();
        fs.truncate("/f", 8192).unwrap();
        assert_eq!(fs.truncate("/f", 8193), Err(FsError::NoSpace));
        assert_eq!(fs.write_at("/f", 8192, b"x"), Err(FsError::NoSpace));
        fs.truncate("/f", 10).unwrap();
        assert_eq!(fs.stats().unwrap().free_blocks, (8192 - 10) / 4096);
    }
}

/// Tests for the merge of `MountTable` and `akuma_isolation::MountNamespace` into
/// one `MountSet<const MAX>` (`TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §4).
///
/// The two types differed only in capacity (8 vs 16) and in whether they called
/// the trailing-slash helper or inlined it — so the things worth pinning are the
/// per-instantiation capacity (the one thing a generic can silently get wrong)
/// and the normalisation the inlined copies used to do by hand.
#[cfg(test)]
mod mount_set_tests {
    extern crate alloc;
    use alloc::format;
    use alloc::sync::Arc;
    use crate::{Filesystem, FsError, MemoryFilesystem, MountSet};

    fn memfs() -> Arc<dyn Filesystem> {
        Arc::new(MemoryFilesystem::new())
    }

    /// `MAX` is per-instantiation, not shared. The kernel's table holds 8 and a
    /// container namespace holds 16; a generic that leaked one bound into the
    /// other would be invisible until a box hit the 9th mount.
    #[test]
    fn capacity_is_per_instantiation() {
        let mut small: MountSet<8> = MountSet::new();
        for i in 0..8 {
            small.mount(&format!("/m{i}"), memfs()).unwrap();
        }
        assert_eq!(small.len(), 8);
        assert_eq!(small.mount("/m8", memfs()).unwrap_err(), FsError::NoSpace);

        let mut big: MountSet<16> = MountSet::new();
        for i in 0..16 {
            big.mount(&format!("/m{i}"), memfs()).unwrap();
        }
        assert_eq!(big.len(), 16);
        assert_eq!(big.mount("/m16", memfs()).unwrap_err(), FsError::NoSpace);
    }

    #[test]
    fn new_set_is_empty() {
        let set: MountSet<8> = MountSet::new();
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        assert!(set.resolve("/anything").is_none());
    }

    /// Trailing slashes must not change which mount is chosen, nor the relative
    /// path handed to it. The namespace copy open-coded this three times.
    #[test]
    fn trailing_slashes_are_normalised_away() {
        let mut set: MountSet<8> = MountSet::new();
        set.mount("/", memfs()).unwrap();
        set.mount("/data", memfs()).unwrap();

        // Exactly the mount point, with and without the slash.
        assert_eq!(set.resolve("/data").unwrap().1, "/");
        assert_eq!(set.resolve("/data/").unwrap().1, "/");
        // Below it.
        assert_eq!(set.resolve("/data/x/").unwrap().1, "/x");
        // The empty path collapses to root rather than matching nothing.
        assert_eq!(set.resolve("").unwrap().1, "/");
        assert_eq!(set.resolve("/").unwrap().1, "/");
    }

    /// Longest mount path wins regardless of insertion order — `mount` keeps the
    /// vec sorted by descending path length, and `resolve` relies on that.
    #[test]
    fn deepest_mount_wins_regardless_of_order() {
        let mut set: MountSet<8> = MountSet::new();
        set.mount("/a/b", memfs()).unwrap();
        set.mount("/", memfs()).unwrap();
        set.mount("/a", memfs()).unwrap();

        assert_eq!(set.resolve("/a/b/c").unwrap().1, "/c");
        assert_eq!(set.resolve("/a/z").unwrap().1, "/z");
        // `/ab` must NOT match the `/a` mount — a prefix match has to land on a
        // path separator.
        assert_eq!(set.resolve("/ab").unwrap().1, "/ab");
    }

    /// `resolve` and `resolve_arc` must agree; the latter exists only so the
    /// caller can drop its lock before doing I/O.
    #[test]
    fn resolve_and_resolve_arc_agree() {
        let mut set: MountSet<8> = MountSet::new();
        set.mount("/", memfs()).unwrap();
        set.mount("/proc", memfs()).unwrap();

        for p in ["/", "/proc", "/proc/", "/proc/1/status", "/etc/passwd", ""] {
            let borrowed = set.resolve(p).map(|(_, rel)| alloc::string::String::from(rel));
            let owned = set.resolve_arc(p).map(|(_, rel)| rel);
            assert_eq!(borrowed, owned, "disagreement on {p:?}");
        }
    }

    #[test]
    fn mount_rejects_duplicates_and_unmount_reports_missing() {
        let mut set: MountSet<8> = MountSet::new();
        set.mount("/x", memfs()).unwrap();
        assert_eq!(set.mount("/x", memfs()).unwrap_err(), FsError::AlreadyExists);
        assert_eq!(set.unmount("/nope").unwrap_err(), FsError::NotFound);
        set.unmount("/x").unwrap();
        assert!(set.is_empty());
    }

    #[test]
    fn child_mount_points_lists_direct_children_only() {
        let mut set: MountSet<16> = MountSet::new();
        set.mount("/", memfs()).unwrap();
        set.mount("/a", memfs()).unwrap();
        set.mount("/a/b", memfs()).unwrap();
        set.mount("/a/b/c", memfs()).unwrap();

        let mut root: alloc::vec::Vec<_> =
            set.child_mount_points("/").into_iter().map(|e| e.name).collect();
        root.sort();
        assert_eq!(root, ["a"], "only depth-1 children of /");

        let a: alloc::vec::Vec<_> =
            set.child_mount_points("/a").into_iter().map(|e| e.name).collect();
        assert_eq!(a, ["b"]);

        // Trailing slash must not change the answer.
        let a_slash: alloc::vec::Vec<_> =
            set.child_mount_points("/a/").into_iter().map(|e| e.name).collect();
        assert_eq!(a_slash, ["b"]);
    }

    #[test]
    fn get_fs_matches_the_mount_point_exactly() {
        let mut set: MountSet<8> = MountSet::new();
        set.mount("/", memfs()).unwrap();
        set.mount("/data", memfs()).unwrap();

        assert!(set.get_fs("/data").is_some());
        assert!(set.get_fs("/data/").is_some(), "normalised before matching");
        assert!(set.get_fs("/data/sub").is_none(), "not a mount point");
    }

    /// The one-shot root swap, on the shared type. There is deliberately no
    /// unguarded `replace_root`; this is the only write to an existing mount's
    /// `fs` in the tree, and the `expected` check is what makes it safe.
    #[test]
    fn pristine_root_swaps_once_and_never_again() {
        struct Named(&'static str);
        impl Filesystem for Named {
            fn name(&self) -> &str { self.0 }
            fn read_dir(&self, _: &str) -> Result<alloc::vec::Vec<crate::DirEntry>, FsError> { Err(FsError::NotFound) }
            fn read_file(&self, _: &str) -> Result<alloc::vec::Vec<u8>, FsError> { Err(FsError::NotFound) }
            fn write_file(&self, _: &str, _: &[u8]) -> Result<(), FsError> { Err(FsError::NotFound) }
            fn create_dir(&self, _: &str) -> Result<(), FsError> { Err(FsError::NotFound) }
            fn remove_file(&self, _: &str) -> Result<(), FsError> { Err(FsError::NotFound) }
            fn remove_dir(&self, _: &str) -> Result<(), FsError> { Err(FsError::NotFound) }
            fn exists(&self, _: &str) -> bool { false }
            fn metadata(&self, _: &str) -> Result<crate::Metadata, FsError> { Err(FsError::NotFound) }
            fn stats(&self) -> Result<crate::FsStats, FsError> { Err(FsError::NotFound) }
        }

        let mut set: MountSet<16> = MountSet::new();
        set.mount("/", Arc::new(Named("subdirfs"))).unwrap();

        set.replace_pristine_root("subdirfs", Arc::new(Named("overlay"))).unwrap();
        assert_eq!(set.resolve("/x").unwrap().0.name(), "overlay");
        assert_eq!(set.list_mounts().len(), 1, "a swap, not a stack");

        // No longer pristine: nothing can redirect it again.
        assert_eq!(
            set.replace_pristine_root("subdirfs", Arc::new(Named("attacker"))).unwrap_err(),
            FsError::PermissionDenied
        );
        assert_eq!(set.resolve("/x").unwrap().0.name(), "overlay");

        // And a set with no root cannot have one installed this way.
        let mut rootless: MountSet<16> = MountSet::new();
        assert_eq!(
            rootless.replace_pristine_root("subdirfs", Arc::new(Named("x"))).unwrap_err(),
            FsError::PermissionDenied
        );
    }
}

#[cfg(test)]
mod memfs_ownership_tests {
    use crate::{Filesystem, MemoryFilesystem};

    #[test]
    fn root_is_a_sticky_world_writable_tmpfs_root() {
        let fs = MemoryFilesystem::new();
        let m = fs.metadata("/").unwrap();
        assert_eq!(m.mode, 0o4_1777);
        assert_eq!((m.uid, m.gid), (0, 0));
    }

    #[test]
    fn chmod_and_chown_are_recorded() {
        let fs = MemoryFilesystem::new();
        fs.create_dir("/d").unwrap();
        fs.write_file("/d/f", b"x").unwrap();
        fs.chmod("/d/f", 0o4750).unwrap();
        fs.chown("/d/f", Some(1000), Some(50)).unwrap();
        let m = fs.metadata("/d/f").unwrap();
        assert_eq!(m.mode, 0o10_4750);
        assert_eq!((m.uid, m.gid), (1000, 50));
        fs.chown("/d", None, Some(7)).unwrap();
        let d = fs.metadata("/d").unwrap();
        assert_eq!((d.mode, d.uid, d.gid), (0o4_0755, 0, 7));
    }

    #[test]
    fn rewriting_a_file_keeps_its_mode_and_owner() {
        let fs = MemoryFilesystem::new();
        fs.write_file("/f", b"one").unwrap();
        fs.chmod("/f", 0o600).unwrap();
        fs.chown("/f", Some(9), Some(9)).unwrap();
        fs.write_file("/f", b"two").unwrap();
        let m = fs.metadata("/f").unwrap();
        assert_eq!((m.mode & 0o7777, m.uid, m.gid), (0o600, 9, 9));
    }
}

#[cfg(test)]
mod symlink_chain_tests {
    use crate::path::resolve_symlink_chain;
    use alloc::collections::BTreeMap;
    use alloc::string::String;

    /// A walker over a fixed link table: `read_link(prefix)` answers from
    /// `links`, everything else is a plain entry (or missing).
    fn walk(path: &str, links: &[(&str, &str)]) -> String {
        let table: BTreeMap<String, String> = links
            .iter()
            .map(|(p, t)| (String::from(*p), String::from(*t)))
            .collect();
        resolve_symlink_chain(path, 16, |prefix| table.get(prefix).cloned())
    }

    #[test]
    fn plain_path_is_untouched() {
        assert_eq!(walk("/usr/bin/emerge", &[]), "/usr/bin/emerge");
        assert_eq!(walk("/", &[]), "/");
        assert_eq!(walk("", &[]), "/");
        assert_eq!(walk("/a/./b/../c", &[]), "/a/c");
    }

    #[test]
    fn final_component_link_still_follows() {
        // The only case the old resolver handled; must not regress.
        assert_eq!(walk("/a/link", &[("/a/link", "b")]), "/a/b");
        assert_eq!(walk("/a/link", &[("/a/link", "/b")]), "/b");
    }

    #[test]
    fn the_lost_suffix() {
        // The metal's actual failure: `/bin/sh` through `bin -> usr/bin`
        // resolved to `/usr/bin` and dropped the `sh`.
        assert_eq!(walk("/bin/sh", &[("/bin", "usr/bin")]), "/usr/bin/sh");
        // Several components after the link, all preserved in order.
        assert_eq!(
            walk("/bin/a/b/c", &[("/bin", "usr/bin")]),
            "/usr/bin/a/b/c"
        );
    }

    #[test]
    fn relative_target_resolves_against_the_links_directory() {
        // emerge's own shape: /usr/bin/emerge -> ../lib/python-exec/python-exec2
        assert_eq!(
            walk(
                "/usr/bin/emerge",
                &[("/usr/bin/emerge", "../lib/python-exec/python-exec2")]
            ),
            "/usr/lib/python-exec/python-exec2"
        );
        // With a suffix after the link: walked against the *target's* dir.
        assert_eq!(
            walk(
                "/usr/bin/emerge/extra",
                &[("/usr/bin/emerge", "../lib/x")]
            ),
            "/usr/lib/x/extra"
        );
    }

    #[test]
    fn absolute_target_restarts_at_root() {
        assert_eq!(
            walk("/a/link/sub/file", &[("/a/link", "/opt/real")]),
            "/opt/real/sub/file"
        );
        // A suffix after an absolute link must not keep the old prefix.
        assert_eq!(
            walk("/a/link/f", &[("/a/link", "/b")]),
            "/b/f",
            "the old resolver returned /b here and silently ate /f"
        );
    }

    #[test]
    fn gentoo_sbin_merge() {
        // Both links come straight from the stage3 tar (CONTENTS-verified).
        let links = [("/sbin", "usr/bin"), ("/usr/sbin", "bin")];
        assert_eq!(walk("/sbin/openrc", &links), "/usr/bin/openrc");
        assert_eq!(walk("/usr/sbin/vigr", &links), "/usr/bin/vigr");
    }

    #[test]
    fn chained_links() {
        // Each hop lands on the next link's own absolute path: /a -> b makes
        // the walk probe /b, which links to /c, and so on.
        let links = [("/a", "b"), ("/b", "c"), ("/c", "d")];
        assert_eq!(walk("/a/x/y", &links), "/d/x/y");
    }

    #[test]
    fn link_to_link_to_dir_with_suffix() {
        let links = [("/bin", "usr/bin"), ("/usr/bin/sh", "bash")];
        assert_eq!(walk("/bin/sh", &links), "/usr/bin/bash");
    }

    #[test]
    fn loop_is_bounded() {
        let links = [("/a/loop", "loop"), ("/b/loop", "/loop")];
        // Returns the deepest prefix reached instead of hanging or panicking;
        // the caller's open fails on it either way.
        let out = walk("/a/loop/child", &links);
        assert!(out == "/a/loop" || out.starts_with("/a/loop"), "{out}");
        let out = walk("/b/loop/child", &links);
        assert!(out.starts_with('/'), "{out}");
    }

    #[test]
    fn max_hops_is_honored() {
        let table: BTreeMap<String, String> = [("/a/x", "y"), ("/a/y", "z")]
            .iter()
            .map(|(p, t)| (String::from(*p), String::from(*t)))
            .collect();
        // Two hops needed; one allowed. Stops at the first expansion's result.
        let out = resolve_symlink_chain("/a/x/suffix", 1, |p| table.get(p).cloned());
        assert_eq!(out, "/a/y");
    }

    #[test]
    fn missing_components_pass_through_for_the_caller_to_fail() {
        // The walker cannot know a component is missing — `read_link` answers
        // None both for "plain entry" and "not there" — so the untouched
        // normalized path comes back and the caller's open errors, exactly
        // like the old resolver.
        assert_eq!(walk("/no/such/path", &[]), "/no/such/path");
    }

    #[test]
    fn textual_dotdot_pinned() {
        // `..` normalizes BEFORE the walk, so it cuts the link's name without
        // consulting its target. Divergent from Linux on purpose-pinned
        // (documented on the walker); nothing reaches it on either kernel.
        assert_eq!(walk("/a/link/../z", &[("/a/link", "elsewhere")]), "/a/z");
    }
}
