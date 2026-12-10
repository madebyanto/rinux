use hosttest::cred::{sanitize_chown_mode, Credentials, S_ISGID, S_ISUID};
use hosttest::fs::ext2::Ext2;
use hosttest::fs::ramdisk::RamDisk;
use hosttest::fs::tmpfs::TmpFs;
use hosttest::fs::vfs::{Vfs, VfsError, O_CREAT, O_RDWR};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn tmp_id() -> String {
    format!(
        "rinux-metadata-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn fresh_ext2() -> Ext2<RamDisk> {
    let base = std::env::temp_dir().join(tmp_id());
    fs::create_dir_all(&base).unwrap();
    let image: PathBuf = base.join("image");
    let status = Command::new("mke2fs")
        .args(["-t", "ext2", "-b", "1024", "-I", "128", "-L", "metadata-test", "-F"])
        .arg(&image)
        .arg("4096")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("mke2fs must be installed");
    assert!(status.success(), "mke2fs failed");
    let data = fs::read(&image).unwrap();
    fs::remove_dir_all(&base).ok();
    Ext2::mount_rw_with_clock(RamDisk::new(data), || 1_700_000_000).unwrap()
}

fn non_root(uid: u32, gid: u32) -> Credentials {
    Credentials {
        uid,
        euid: uid,
        gid,
        egid: gid,
        suid: uid,
        sgid: gid,
    }
}

#[test]
fn can_chmod_allows_root_and_owner_only() {
    let root = Credentials::root();
    let owner = non_root(1000, 1000);
    let other = non_root(2000, 2000);
    assert!(root.can_chmod(1000));
    assert!(owner.can_chmod(1000));
    assert!(!other.can_chmod(1000));
}

#[test]
fn sanitize_chmod_mode_keeps_only_the_low_bits() {
    let root = Credentials::root();
    assert_eq!(root.sanitize_chmod_mode(0o170755, 1000), 0o0755);
}

#[test]
fn sanitize_chmod_mode_drops_setgid_for_a_non_matching_group() {
    let owner = non_root(1000, 1000);
    assert_eq!(owner.sanitize_chmod_mode(S_ISGID | 0o755, 2000), 0o755);
    assert_eq!(owner.sanitize_chmod_mode(S_ISGID | 0o755, 1000), S_ISGID | 0o755);
}

#[test]
fn sanitize_chmod_mode_lets_root_keep_setgid_regardless_of_group() {
    let root = Credentials::root();
    assert_eq!(root.sanitize_chmod_mode(S_ISGID | 0o755, 2000), S_ISGID | 0o755);
}

#[test]
fn can_chown_allows_root_to_change_anything() {
    let root = Credentials::root();
    assert!(root.can_chown(1000, 1000, Some(2000), Some(3000)));
}

#[test]
fn can_chown_lets_owner_change_group_to_owned_or_effective_group() {
    let mut owner = non_root(1000, 1000);
    owner.egid = 4000;
    assert!(owner.can_chown(1000, 1000, None, None));
    assert!(owner.can_chown(1000, 1000, Some(1000), Some(1000)));
    assert!(owner.can_chown(1000, 1000, None, Some(4000)));
    assert!(!owner.can_chown(1000, 1000, None, Some(5000)));
}

#[test]
fn can_chown_rejects_owner_changing_uid() {
    let owner = non_root(1000, 1000);
    assert!(!owner.can_chown(1000, 1000, Some(2000), None));
}

#[test]
fn can_chown_rejects_a_non_owner_entirely() {
    let other = non_root(2000, 2000);
    assert!(!other.can_chown(1000, 1000, None, None));
}

#[test]
fn sanitize_chown_mode_drops_setuid_on_ownership_change() {
    assert_eq!(sanitize_chown_mode(S_ISUID | 0o755, true, false), 0o755);
    assert_eq!(sanitize_chown_mode(S_ISUID | 0o755, false, true), 0o755);
}

#[test]
fn sanitize_chown_mode_drops_setgid_only_when_group_exec_is_set() {
    assert_eq!(sanitize_chown_mode(S_ISGID | 0o755, true, false), 0o755);
    assert_eq!(sanitize_chown_mode(S_ISGID | 0o744, true, false), S_ISGID | 0o744);
}

#[test]
fn sanitize_chown_mode_leaves_mode_untouched_without_ownership_change() {
    assert_eq!(sanitize_chown_mode(S_ISUID | S_ISGID | 0o755, false, false), S_ISUID | S_ISGID | 0o755);
}

#[test]
fn tmpfs_chmod_is_rejected_for_a_non_owner_but_allowed_for_the_owner() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    vfs.chown("/f", Some(1000), Some(1000), &root).unwrap();
    let owner = non_root(1000, 1000);
    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.chmod("/f", 0o600, &other),
        Err(VfsError::Access)
    ));
    assert!(vfs.chmod("/f", 0o600, &owner).is_ok());
    assert_eq!(vfs.stat("/f", &root).unwrap().mode, 0o600);
}

#[test]
fn tmpfs_chown_persists_uid_and_gid_and_sanitizes_setuid() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, S_ISUID | 0o755, &root)
        .unwrap();
    vfs.chown("/f", Some(1000), Some(2000), &root).unwrap();
    let stat = vfs.stat("/f", &root).unwrap();
    assert_eq!(stat.uid, 1000);
    assert_eq!(stat.gid, 2000);
    assert_eq!(stat.mode & S_ISUID, 0);
}

#[test]
fn tmpfs_chown_rejects_a_non_owner() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.chown("/f", Some(3000), None, &other),
        Err(VfsError::Access)
    ));
}

#[test]
fn vfs_utimens_requires_ownership_or_write_permission() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.open_with_flags("/locked", O_CREAT | O_RDWR, 0o600, &root)
        .unwrap();
    vfs.open_with_flags("/shared", O_CREAT | O_RDWR, 0o666, &root)
        .unwrap();
    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.utimens("/locked", Some(1), Some(1), &other, true),
        Err(VfsError::Access)
    ));
    assert!(vfs.utimens("/shared", Some(1), Some(1), &other, true).is_ok());
    assert!(vfs.utimens("/locked", None, None, &other, true).is_ok());
}

#[test]
fn ext2_chmod_persists_the_new_mode_and_preserves_file_type() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    vfs.chmod("/f", 0o400, &root).unwrap();
    let stat = vfs.stat("/f", &root).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o400);

    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.chmod("/f", 0o777, &other),
        Err(VfsError::Access)
    ));
}

#[test]
fn ext2_chown_persists_uid_and_gid() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    vfs.chown("/f", Some(1000), Some(2000), &root).unwrap();
    let stat = vfs.stat("/f", &root).unwrap();
    assert_eq!(stat.uid, 1000);
    assert_eq!(stat.gid, 2000);
}

#[test]
fn ext2_fchmod_and_fchown_apply_to_an_already_open_node() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    let file = vfs
        .open_with_flags("/f", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    vfs.chmod_node(file.node, 0o600, &root).unwrap();
    vfs.chown_node(file.node, Some(42), Some(43), &root)
        .unwrap();
    let stat = vfs.stat("/f", &root).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o600);
    assert_eq!(stat.uid, 42);
    assert_eq!(stat.gid, 43);
}

#[test]
fn ext2_lchown_changes_the_symlink_not_its_target() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    vfs.open_with_flags("/target", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();
    vfs.symlink("/target", "/link", &root).unwrap();
    vfs.lchown("/link", Some(7), Some(8), &root).unwrap();
    let link_stat = vfs.lstat("/link", &root).unwrap();
    let target_stat = vfs.stat("/target", &root).unwrap();
    assert_eq!(link_stat.uid, 7);
    assert_eq!(link_stat.gid, 8);
    assert_eq!(target_stat.uid, 0);
    assert_eq!(target_stat.gid, 0);
}

#[test]
fn ext2_utimensat_sets_explicit_atime_and_mtime() {
    let mut fs = fresh_ext2();
    let node = fs.open_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.utimens_inode(node, Some(1_000), Some(2_000)).unwrap();
    assert_eq!(fs.inode_times(node).unwrap(), (1_000, 2_000));
}

#[test]
fn ext2_utimensat_omit_leaves_the_other_timestamp_untouched() {
    let mut fs = fresh_ext2();
    let node = fs.open_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.utimens_inode(node, Some(500), Some(600)).unwrap();
    fs.utimens_inode(node, None, Some(900)).unwrap();
    assert_eq!(fs.inode_times(node).unwrap(), (500, 900));
}

#[test]
fn tmpfs_times_are_tracked_independently_per_inode() {
    use hosttest::fs::vfs::FileSystem;
    let mut fs = TmpFs::new();
    let node = fs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    assert_eq!(fs.times(node), Some((0, 0)));
    fs.utimens(node, Some(10), Some(20)).unwrap();
    assert_eq!(fs.times(node), Some((10, 20)));
}
