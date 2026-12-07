//! Real-image regression: a directory Linux indexed (`EXT2_INDEX_FL`, an htree) and Akuma then edited.
//!
//! Akuma's ext2 keeps directories linear. An htree root hides its index in the slack of the `..` entry of block 0,
//! and inner index blocks are one empty entry spanning the block, so a linear insert writes a new entry straight
//! over the index. With the flag still set, e2fsck and Linux read that entry as a corrupt tree (the yoga7 root:
//! "unsupported hash version (28)", "tree depth (18) which is too big"). The fix is the one every non-htree writer
//! makes: an edited directory stops claiming to be indexed. Its index blocks read as empty entries, so the
//! directory stays valid as a linear one.
use super::hard_links::Image;
use super::*;
use std::process::Command;

const FILES: usize = 300;

fn name(i: usize) -> alloc::string::String {
    alloc::format!("file-with-a-fairly-long-name-{i:04}")
}

fn index_flag_set(image: &Image, path: &str) -> bool {
    let out = Command::new(&image.debugfs)
        .args(["-R", &alloc::format!("stat {path}")])
        .arg(&image.path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let flags = text
        .split("Flags: 0x")
        .nth(1)
        .and_then(|t| t.split_whitespace().next())
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .expect("debugfs stat prints Flags");
    flags & 0x1000 != 0
}

#[test]
fn editing_a_linux_indexed_directory_keeps_the_image_clean() {
    let _serial = pin_test_serial();
    let Some(image) = Image::new() else { return };

    // Fill a directory past one block through Akuma, then let e2fsck build its htree, as Linux would have.
    let dev = RecordingDevice::from_bytes(std::fs::read(&image.path).unwrap());
    let fs = Ext2Filesystem::new(&dev, || 1_700_000_000_000_000).unwrap();
    fs.create_dir("/d").unwrap();
    for i in 0..FILES {
        fs.write_file(&alloc::format!("/d/{}", name(i)), b"x").unwrap();
    }
    fs.sync().unwrap();
    std::fs::write(&image.path, &*dev.inner.lock()).unwrap();
    drop(fs);
    let out = Command::new(&image.e2fsck).arg("-fyD").arg(&image.path).output().unwrap();
    assert!(out.status.code().is_some_and(|c| c <= 1), "e2fsck -fyD: {out:?}");
    image.check();
    assert!(index_flag_set(&image, "/d"), "e2fsck -D did not index /d; the test proves nothing");

    // Akuma edits it: inserts (which reuse the `..` slack and the index blocks' empty entries) and removals.
    let dev = RecordingDevice::from_bytes(std::fs::read(&image.path).unwrap());
    let fs = Ext2Filesystem::new(&dev, || 1_700_000_000_000_000).unwrap();
    for i in FILES..FILES + 40 {
        fs.write_file(&alloc::format!("/d/{}", name(i)), b"y").unwrap();
    }
    for i in (0..FILES).step_by(7) {
        fs.remove_file(&alloc::format!("/d/{}", name(i))).unwrap();
    }
    fs.sync().unwrap();
    std::fs::write(&image.path, &*dev.inner.lock()).unwrap();
    drop(fs);

    image.check();
    assert!(!index_flag_set(&image, "/d"), "an edited directory must stop claiming an htree");
    let remount =
        Ext2Filesystem::new(MemBlockDevice::from_bytes(&std::fs::read(&image.path).unwrap()), || 0).unwrap();
    for i in 0..FILES + 40 {
        let found = remount.metadata(&alloc::format!("/d/{}", name(i))).is_ok();
        assert_eq!(found, i >= FILES || i % 7 != 0, "{}", name(i));
    }
}
