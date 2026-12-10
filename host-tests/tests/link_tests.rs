use hosttest::cred::Credentials;
use hosttest::fs::ext2::{Ext2, Ext2Error};
use hosttest::fs::ramdisk::RamDisk;
use hosttest::fs::vfs::{DirCursor, FileType, O_CREAT, O_NOFOLLOW, O_RDONLY, O_RDWR, Vfs, VfsError};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn tmp_id() -> String {
    format!(
        "rinux-link-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn build_image() -> Vec<u8> {
    let base = std::env::temp_dir().join(tmp_id());
    let root = base.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("hello.txt"), b"hello from ext2\n").unwrap();
    fs::write(root.join("readme.txt"), b"readme content\n").unwrap();
    let image: PathBuf = base.join("image");
    let status = Command::new("mke2fs")
        .args(["-t", "ext2", "-b", "1024", "-I", "128", "-L", "link-test", "-F", "-d"])
        .arg(&root)
        .arg(&image)
        .arg("4096")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("mke2fs must be installed");
    assert!(status.success(), "mke2fs failed");
    let data = fs::read(&image).unwrap();
    fs::remove_dir_all(&base).ok();
    data
}

fn fresh_rw() -> Ext2<RamDisk> {
    Ext2::mount_rw_with_clock(RamDisk::new(build_image()), || 1_700_000_000).unwrap()
}

fn e2fsck(data: &[u8]) {
    let path = std::env::temp_dir().join(format!("rinux-fsck-link-{}", tmp_id()));
    fs::write(&path, data).unwrap();
    let output = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&path)
        .output()
        .expect("e2fsck must be installed");
    fs::remove_file(&path).ok();
    assert!(
        output.status.success() || output.status.code() == Some(1),
        "e2fsck failed with {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn hard_link_creates_second_path_to_same_inode() {
    let mut fs = fresh_rw();
    let old_node = fs.lookup("/hello.txt").unwrap();
    fs.create_link("/hello.txt", "/hello2.txt").unwrap();
    let new_node = fs.lookup("/hello2.txt").unwrap();
    assert_eq!(old_node, new_node);
}

#[test]
fn hard_link_increments_links_count() {
    let mut fs = fresh_rw();
    let node = fs.lookup("/hello.txt").unwrap();
    assert_eq!(fs.links_count(node).unwrap(), 1);
    fs.create_link("/hello.txt", "/hello2.txt").unwrap();
    assert_eq!(fs.links_count(node).unwrap(), 2);
}

#[test]
fn hard_link_shares_data() {
    let mut fs = fresh_rw();
    fs.create_link("/hello.txt", "/hello2.txt").unwrap();
    let node1 = fs.lookup("/hello.txt").unwrap();
    let node2 = fs.lookup("/hello2.txt").unwrap();
    let size = fs.stat_inode(node1).unwrap().size as usize;
    let mut buf1 = vec![0u8; size];
    let mut buf2 = vec![0u8; size];
    fs.read_file(node1, 0, &mut buf1).unwrap();
    fs.read_file(node2, 0, &mut buf2).unwrap();
    assert_eq!(buf1, buf2);
}

#[test]
fn unlink_one_hard_link_leaves_other_intact() {
    let mut fs = fresh_rw();
    fs.create_link("/hello.txt", "/hello2.txt").unwrap();
    let node = fs.lookup("/hello.txt").unwrap();
    fs.unlink("/hello.txt", false).unwrap();
    assert_eq!(fs.lookup("/hello.txt"), Err(Ext2Error::NotFound));
    let surviving_node = fs.lookup("/hello2.txt").unwrap();
    assert_eq!(surviving_node, node);
    assert_eq!(fs.links_count(surviving_node).unwrap(), 1);
}

#[test]
fn hard_link_on_directory_fails_with_permission() {
    let mut fs = fresh_rw();
    let result = fs.create_link("/", "/rootlink");
    assert_eq!(result, Err(Ext2Error::Permission));
}

#[test]
fn hard_link_duplicate_path_fails_with_already_exists() {
    let mut fs = fresh_rw();
    let result = fs.create_link("/hello.txt", "/readme.txt");
    assert_eq!(result, Err(Ext2Error::AlreadyExists));
}

#[test]
fn hard_link_passes_e2fsck() {
    let mut fs = fresh_rw();
    fs.create_link("/hello.txt", "/hello2.txt").unwrap();
    let disk = fs.into_device();
    e2fsck(disk.data());
}

#[test]
fn fast_symlink_created_and_read() {
    let mut fs = fresh_rw();
    fs.create_symlink("/link1", "hello.txt", (0, 0)).unwrap();
    let node = fs.lookup("/link1").unwrap();
    assert_eq!(fs.stat_inode(node).unwrap().kind, FileType::Symlink);
    let mut buf = [0u8; 64];
    let n = fs.read_symlink(node, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello.txt");
}

#[test]
fn slow_symlink_created_and_read() {
    let long_target = "a".repeat(64);
    let mut fs = fresh_rw();
    fs.create_symlink("/longlink", &long_target, (0, 0)).unwrap();
    let node = fs.lookup("/longlink").unwrap();
    assert_eq!(fs.stat_inode(node).unwrap().kind, FileType::Symlink);
    let mut buf = [0u8; 128];
    let n = fs.read_symlink(node, &mut buf).unwrap();
    assert_eq!(&buf[..n], long_target.as_bytes());
}

#[test]
fn symlink_has_correct_size() {
    let target = "hello.txt";
    let mut fs = fresh_rw();
    fs.create_symlink("/link1", target, (0, 0)).unwrap();
    let node = fs.lookup("/link1").unwrap();
    let inode = fs.stat_inode(node).unwrap();
    assert_eq!(inode.size as usize, target.len());
}

#[test]
fn symlink_unlink_does_not_affect_target() {
    let mut fs = fresh_rw();
    fs.create_symlink("/link1", "/hello.txt", (0, 0)).unwrap();
    fs.unlink("/link1", false).unwrap();
    assert_eq!(fs.lookup("/link1"), Err(Ext2Error::NotFound));
    fs.lookup("/hello.txt").unwrap();
}

#[test]
fn fast_symlink_passes_e2fsck() {
    let mut fs = fresh_rw();
    fs.create_symlink("/link1", "hello.txt", (0, 0)).unwrap();
    let disk = fs.into_device();
    e2fsck(disk.data());
}

#[test]
fn slow_symlink_passes_e2fsck() {
    let long_target = "b".repeat(64);
    let mut fs = fresh_rw();
    fs.create_symlink("/longlink", &long_target, (0, 0)).unwrap();
    let disk = fs.into_device();
    e2fsck(disk.data());
}

#[test]
fn readdir_reports_symlink_kind() {
    let mut fs = fresh_rw();
    fs.create_symlink("/mylink", "hello.txt", (0, 0)).unwrap();
    let root = fs.lookup("/").unwrap();
    let mut cursor = DirCursor::new();
    let mut found = false;
    loop {
        match fs.read_dir(root, &mut cursor).unwrap() {
            None => break,
            Some(entry) if entry.name == "mylink" => {
                assert_eq!(entry.kind, FileType::Symlink);
                found = true;
            }
            Some(_) => {}
        }
    }
    assert!(found, "mylink not found in readdir");
}

#[test]
fn vfs_lstat_returns_symlink_kind() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("hello.txt", "/link1", &Credentials::root()).unwrap();
    let stat = vfs.lstat("/link1", &Credentials::root()).unwrap();
    assert_eq!(stat.kind, FileType::Symlink);
}

#[test]
fn vfs_stat_follows_symlink() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("hello.txt", "/link1", &Credentials::root()).unwrap();
    let stat = vfs.stat("/link1", &Credentials::root()).unwrap();
    assert_eq!(stat.kind, FileType::Regular);
}

#[test]
fn vfs_open_follows_symlink() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("hello.txt", "/link1", &Credentials::root()).unwrap();
    let file = vfs.open("/link1", &Credentials::root()).unwrap();
    let mut buf = vec![0u8; 32];
    let n = vfs.read_at(file.node, 0, &mut buf).unwrap();
    assert!(n > 0);
    vfs.close(file.node).unwrap();
}

#[test]
fn vfs_open_nofollow_returns_eloop_on_symlink() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("hello.txt", "/link1", &Credentials::root()).unwrap();
    let result = vfs.open_with_flags("/link1", O_RDONLY | O_NOFOLLOW, 0, &Credentials::root());
    assert_eq!(result, Err(VfsError::Loop));
}

#[test]
fn vfs_open_nofollow_succeeds_on_non_symlink() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    let result = vfs.open_with_flags("/hello.txt", O_RDONLY | O_NOFOLLOW, 0, &Credentials::root());
    assert!(result.is_ok());
    vfs.close(result.unwrap().node).unwrap();
}

#[test]
fn vfs_symlink_cycle_returns_eloop() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("/link_b", "/link_a", &Credentials::root()).unwrap();
    vfs.symlink("/link_a", "/link_b", &Credentials::root()).unwrap();
    let result = vfs.stat("/link_a", &Credentials::root());
    assert_eq!(result, Err(VfsError::Loop));
}

#[test]
fn vfs_readlink_returns_target() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("hello.txt", "/link1", &Credentials::root()).unwrap();
    let target = vfs.readlink_path("/link1", &Credentials::root()).unwrap();
    assert_eq!(target, b"hello.txt");
}

#[test]
fn vfs_readlink_on_non_symlink_fails() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    let result = vfs.readlink_path("/hello.txt", &Credentials::root());
    assert_eq!(result, Err(VfsError::InvalidArgument));
}

#[test]
fn vfs_link_cross_device_fails() {
    use hosttest::fs::tmpfs::TmpFs;
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.mkdir("/tmp", 0o755, &Credentials::root()).ok();
    vfs.add_mount("/tmp", Box::new(TmpFs::new())).unwrap();
    let result = vfs.link("/hello.txt", "/tmp/hello2.txt", &Credentials::root());
    assert_eq!(result, Err(VfsError::CrossDevice));
}

#[test]
fn vfs_absolute_symlink_followed() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.symlink("/hello.txt", "/abslink", &Credentials::root()).unwrap();
    let stat = vfs.stat("/abslink", &Credentials::root()).unwrap();
    assert_eq!(stat.kind, FileType::Regular);
}

#[test]
fn vfs_relative_symlink_through_subdir_followed() {
    let image = build_image();
    let mut vfs = Vfs::new(Box::new(
        Ext2::mount_rw_with_clock(RamDisk::new(image), || 1_700_000_000).unwrap(),
    ));
    vfs.mkdir("/sub", 0o755, &Credentials::root()).unwrap();
    let file = vfs.open_with_flags("/sub/file.txt", O_CREAT | O_RDWR, 0o644, &Credentials::root()).unwrap();
    vfs.close(file.node).unwrap();
    vfs.symlink("../sub/file.txt", "/link_to_subfile", &Credentials::root()).unwrap();
    let stat = vfs.stat("/link_to_subfile", &Credentials::root()).unwrap();
    assert_eq!(stat.kind, FileType::Regular);
}
