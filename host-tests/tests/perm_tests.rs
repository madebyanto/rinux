use hosttest::cred::{
    Credentials, MAY_EXEC, MAY_READ, MAY_WRITE, S_ISGID, S_ISUID, S_ISVTX,
};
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
        "rinux-perm-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn fresh_ext2() -> Ext2<RamDisk> {
    let base = std::env::temp_dir().join(tmp_id());
    fs::create_dir_all(&base).unwrap();
    let image: PathBuf = base.join("image");
    let status = Command::new("mke2fs")
        .args(["-t", "ext2", "-b", "1024", "-I", "128", "-L", "perm-test", "-F"])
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
fn root_may_always_read_and_write() {
    let cred = Credentials::root();
    assert!(cred.check_access(0o000, 1000, 1000, MAY_READ | MAY_WRITE, false));
}

#[test]
fn root_requires_an_exec_bit_to_execute_a_regular_file() {
    let cred = Credentials::root();
    assert!(!cred.check_access(0o644, 1000, 1000, MAY_EXEC, false));
    assert!(cred.check_access(0o755, 1000, 1000, MAY_EXEC, false));
}

#[test]
fn owner_permission_bits_apply_to_the_owning_uid() {
    let cred = non_root(1000, 2000);
    assert!(cred.check_access(0o700, 1000, 2000, MAY_READ | MAY_WRITE | MAY_EXEC, false));
    assert!(!cred.check_access(0o070, 1000, 2000, MAY_READ, false));
}

#[test]
fn group_permission_bits_apply_when_gid_matches_but_uid_does_not() {
    let cred = non_root(1000, 2000);
    assert!(cred.check_access(0o070, 9999, 2000, MAY_READ | MAY_WRITE, false));
    assert!(!cred.check_access(0o700, 9999, 2000, MAY_READ, false));
}

#[test]
fn other_permission_bits_apply_when_neither_uid_nor_gid_match() {
    let cred = non_root(1000, 2000);
    assert!(cred.check_access(0o007, 9999, 9999, MAY_READ | MAY_WRITE | MAY_EXEC, false));
    assert!(!cred.check_access(0o770, 9999, 9999, MAY_READ, false));
}

#[test]
fn f_ok_is_satisfied_by_a_zero_mask_regardless_of_mode() {
    let cred = non_root(1000, 1000);
    assert!(cred.check_access(0o000, 9999, 9999, 0, false));
}

#[test]
fn use_real_ids_selects_the_real_uid_and_gid() {
    let mut cred = non_root(1000, 1000);
    cred.euid = 9999;
    cred.egid = 9999;
    assert!(cred.check_access(0o700, 1000, 1000, MAY_READ, true));
    assert!(!cred.check_access(0o700, 1000, 1000, MAY_READ, false));
}

#[test]
fn sticky_bit_blocks_deletion_by_non_owners() {
    let cred = non_root(1000, 1000);
    assert!(!cred.can_delete_in_sticky_dir(0o1777, 0, 2000));
    assert!(cred.can_delete_in_sticky_dir(0o1777, 0, 1000));
    assert!(cred.can_delete_in_sticky_dir(0o1777, 1000, 2000));
}

#[test]
fn sticky_bit_absent_allows_deletion_by_anyone() {
    let cred = non_root(1000, 1000);
    assert!(cred.can_delete_in_sticky_dir(0o0777, 0, 2000));
}

#[test]
fn root_may_delete_in_a_sticky_directory_regardless_of_owner() {
    let cred = Credentials::root();
    assert!(cred.can_delete_in_sticky_dir(0o1777, 5000, 6000));
}

#[test]
fn apply_exec_bits_setuid_adopts_owner_uid() {
    let mut cred = non_root(1000, 1000);
    cred.apply_exec_bits(S_ISUID | 0o755, 0, 0);
    assert_eq!(cred.euid, 0);
    assert_eq!(cred.suid, 0);
    assert_eq!(cred.egid, 1000);
}

#[test]
fn apply_exec_bits_setgid_requires_group_exec_bit() {
    let mut cred = non_root(1000, 1000);
    cred.apply_exec_bits(S_ISGID | 0o755, 0, 2000);
    assert_eq!(cred.egid, 2000);
    assert_eq!(cred.sgid, 2000);

    let mut cred2 = non_root(1000, 1000);
    cred2.apply_exec_bits(S_ISGID | 0o745, 0, 2000);
    assert_eq!(cred2.egid, 1000);
    assert_eq!(cred2.sgid, 1000);
}

#[test]
fn apply_exec_bits_without_set_id_bits_leaves_credentials_unchanged() {
    let mut cred = non_root(1000, 1000);
    cred.apply_exec_bits(0o755, 0, 0);
    assert_eq!(cred.euid, 1000);
    assert_eq!(cred.egid, 1000);
}

#[test]
fn tmpfs_mkdir_in_sticky_dir_rejects_unlink_by_a_non_owner() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.mkdir("/tmp2", S_ISVTX | 0o777, &root).unwrap();
    let owner = non_root(1000, 1000);
    let other = non_root(2000, 2000);
    vfs.open_with_flags("/tmp2/f", O_CREAT | O_RDWR, 0o644, &owner)
        .unwrap();
    assert!(matches!(
        vfs.unlink("/tmp2/f", &other),
        Err(VfsError::Permission)
    ));
    assert!(vfs.unlink("/tmp2/f", &owner).is_ok());
}

#[test]
fn tmpfs_traversal_without_exec_bit_is_denied() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.mkdir("/locked", 0o700, &root).unwrap();
    vfs.open_with_flags("/locked/secret", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();

    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.open_with_flags("/locked/secret", O_RDWR, 0, &other),
        Err(VfsError::Access)
    ));
    assert!(matches!(
        vfs.stat("/locked/secret", &other),
        Err(VfsError::Access)
    ));
}

#[test]
fn tmpfs_mkdir_in_parent_without_write_is_denied() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.mkdir("/readonly", 0o555, &root).unwrap();

    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.mkdir("/readonly/sub", 0o755, &other),
        Err(VfsError::Access)
    ));
    assert!(vfs.mkdir("/readonly/sub", 0o755, &root).is_ok());
}

#[test]
fn root_bypasses_directory_traversal_checks() {
    let mut vfs = Vfs::new(Box::new(TmpFs::new()));
    let root = Credentials::root();
    vfs.mkdir("/locked", 0o000, &root).unwrap();
    vfs.open_with_flags("/locked/secret", O_CREAT | O_RDWR, 0o644, &root)
        .unwrap();

    assert!(vfs.stat("/locked/secret", &root).is_ok());
}

#[test]
fn ext2_open_denies_write_without_the_write_bit() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    vfs.open_with_flags("/f", O_CREAT | O_RDWR, 0o444, &root)
        .unwrap();

    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.open_with_flags("/f", O_RDWR, 0, &other),
        Err(VfsError::Access)
    ));
    assert!(vfs.open_with_flags("/f", hosttest::fs::vfs::O_RDONLY, 0, &other).is_ok());
}

#[test]
fn ext2_unlink_in_sticky_dir_rejects_non_owner() {
    let mut vfs = Vfs::new(Box::new(fresh_ext2()));
    let root = Credentials::root();
    vfs.mkdir("/tmp2", S_ISVTX | 0o777, &root).unwrap();
    let owner = non_root(1000, 1000);
    vfs.open_with_flags("/tmp2/f", O_CREAT | O_RDWR, 0o644, &owner)
        .unwrap();

    let other = non_root(2000, 2000);
    assert!(matches!(
        vfs.unlink("/tmp2/f", &other),
        Err(VfsError::Permission)
    ));
    assert!(vfs.unlink("/tmp2/f", &owner).is_ok());
}
