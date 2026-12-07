//! Real-image regression for the amd64 bootstrap BusyBox link-count failure.
use super::*;
use std::{path::PathBuf, process::Command};

pub(super) struct Image {
    pub(super) path: PathBuf,
    pub(super) debugfs: PathBuf,
    pub(super) e2fsck: PathBuf,
}

impl Image {
    pub(super) fn new() -> Option<Self> {
        fn tool(name: &str) -> Option<PathBuf> {
            [
                "/usr/sbin",
                "/sbin",
                "/usr/bin",
                "/opt/homebrew/opt/e2fsprogs/sbin",
                "/usr/local/opt/e2fsprogs/sbin",
            ]
            .iter()
            .map(|dir| PathBuf::from(dir).join(name))
            .find(|p| p.exists())
        }
        let (Some(mke2fs), Some(debugfs), Some(e2fsck)) =
            (tool("mke2fs"), tool("debugfs"), tool("e2fsck"))
        else {
            std::eprintln!("skipping hard-link image oracle: e2fsprogs not installed");
            return None;
        };
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(alloc::format!(
            "akuma-hard-links-{}-{seq}.img",
            std::process::id()
        ));
        std::fs::File::create(&path)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        assert!(
            Command::new(mke2fs)
                .args(["-q", "-F", "-t", "ext2", "-b", "4096"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        Some(Self {
            path,
            debugfs,
            e2fsck,
        })
    }

    pub(super) fn check(&self) {
        let out = Command::new(&self.e2fsck)
            .arg("-fn")
            .arg(&self.path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}: e2fsck -fn:\n{}{}",
            self.path.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Both replacement forms must retain the other names, with or without an
/// open-file/mmap pin. Closing a pin must never free a still-linked inode.
fn replace_and_allocate(fs: &Ext2Filesystem<&RecordingDevice>, rename: bool, pinned: bool) {
    let original = fs.metadata("/a").unwrap();
    assert_eq!(original.nlink(), 3);
    let pin = pinned.then(|| akuma_primitives::InodePin::new(original.inode as u32));
    if rename {
        fs.write_file("/new", b"replacement").unwrap();
        fs.rename("/new", "/a").unwrap();
        assert_eq!(fs.read_file("/a").unwrap(), b"replacement");
    } else {
        fs.remove_file("/a").unwrap();
    }
    drop(pin);
    assert_eq!(
        fs.deferred_free_len(),
        0,
        "remaining hard links prevent deferred frees too"
    );
    for i in 0..32 {
        let dir = alloc::format!("/dir{i}");
        fs.create_dir(&dir).unwrap();
        assert_ne!(fs.metadata(&dir).unwrap().inode, original.inode);
    }
    for path in ["/b", "/c"] {
        let meta = fs.metadata(path).unwrap();
        assert!(!meta.is_dir);
        assert_eq!(meta.inode, original.inode);
        assert_eq!(meta.nlink(), 2);
        assert_eq!(fs.read_file(path).unwrap(), b"bootstrap busybox");
    }
    fs.sync().unwrap();
}

#[test]
fn hard_links_survive_unlink_and_rename_over_existing_on_real_ext2() {
    let _serial = pin_test_serial();
    for rename in [false, true] {
        for pinned in [false, true] {
            let Some(image) = Image::new() else { return };
            let dev = RecordingDevice::from_bytes(std::fs::read(&image.path).unwrap());
            let fs = Ext2Filesystem::new(&dev, || 1_700_000_000_000_000).unwrap();
            fs.write_file("/a", b"bootstrap busybox").unwrap();
            fs.link("/a", "/b").unwrap();
            fs.link("/a", "/c").unwrap();
            replace_and_allocate(&fs, rename, pinned);
            std::fs::write(&image.path, &*dev.inner.lock()).unwrap();
            image.check();
            let remount = Ext2Filesystem::new(
                MemBlockDevice::from_bytes(&std::fs::read(&image.path).unwrap()),
                || 0,
            )
            .unwrap();
            assert_eq!(remount.read_file("/b").unwrap(), b"bootstrap busybox");
            assert_eq!(remount.metadata("/c").unwrap().nlink(), 2);
        }
    }
}

#[test]
fn image_builder_debugfs_links_survive_busybox_replacement() {
    let _serial = pin_test_serial();
    for rename in [false, true] {
        let Some(image) = Image::new() else { return };
        // Seed through Akuma, then use the exact offline helper mkdisk calls.
        let dev = RecordingDevice::from_bytes(std::fs::read(&image.path).unwrap());
        let fs = Ext2Filesystem::new(&dev, || 1_700_000_000_000_000).unwrap();
        fs.write_file("/a", b"bootstrap busybox").unwrap();
        fs.sync().unwrap();
        std::fs::write(&image.path, &*dev.inner.lock()).unwrap();
        drop(fs);
        let helper =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/debugfs-link.sh");
        for destination in ["/b", "/c"] {
            let out = Command::new("sh")
                .arg(&helper)
                .arg(&image.debugfs)
                .arg(&image.path)
                .args(["/a", destination])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        image.check(); // The bootstrap image must be clean BEFORE guest mutation.
        let dev = RecordingDevice::from_bytes(std::fs::read(&image.path).unwrap());
        let fs = Ext2Filesystem::new(&dev, || 1_700_000_000_000_000).unwrap();
        replace_and_allocate(&fs, rename, false);
        std::fs::write(&image.path, &*dev.inner.lock()).unwrap();
        image.check();
    }
}
