use hosttest::cred::{apply_umask, CredError, Credentials, DEFAULT_UMASK, ROOT_UID};
use hosttest::fs::ext2::Ext2;
use hosttest::fs::ramdisk::RamDisk;
use hosttest::fs::tmpfs::TmpFs;
use hosttest::fs::vfs::{FileSystem, O_CREAT, O_RDWR};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn tmp_id() -> String {
    format!(
        "rinux-cred-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn fresh_ext2() -> Ext2<RamDisk> {
    let base = std::env::temp_dir().join(tmp_id());
    fs::create_dir_all(&base).unwrap();
    let image: PathBuf = base.join("image");
    let status = Command::new("mke2fs")
        .args(["-t", "ext2", "-b", "1024", "-I", "128", "-L", "cred-test", "-F"])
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

fn non_root(uid: u32, suid: u32) -> Credentials {
    Credentials {
        uid,
        euid: uid,
        gid: uid,
        egid: uid,
        suid,
        sgid: suid,
    }
}

#[test]
fn root_credentials_are_all_zero() {
    let cred = Credentials::root();
    assert_eq!(cred.uid, ROOT_UID);
    assert_eq!(cred.euid, ROOT_UID);
    assert_eq!(cred.gid, ROOT_UID);
    assert_eq!(cred.egid, ROOT_UID);
    assert_eq!(cred.suid, ROOT_UID);
    assert_eq!(cred.sgid, ROOT_UID);
    assert!(cred.is_privileged());
}

#[test]
fn privileged_setuid_changes_all_three_ids() {
    let mut cred = Credentials::root();
    assert_eq!(cred.setuid(1000), Ok(()));
    assert_eq!(cred.uid, 1000);
    assert_eq!(cred.euid, 1000);
    assert_eq!(cred.suid, 1000);
    assert!(!cred.is_privileged());
}

#[test]
fn unprivileged_setuid_allows_only_real_or_saved() {
    let mut cred = non_root(1000, 2000);
    assert_eq!(cred.setuid(1000), Ok(()));
    assert_eq!(cred.euid, 1000);
    assert_eq!(cred.setuid(2000), Ok(()));
    assert_eq!(cred.euid, 2000);
    assert_eq!(cred.uid, 1000);
    assert_eq!(cred.suid, 2000);
}

#[test]
fn unprivileged_setuid_to_arbitrary_id_is_eperm() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setuid(4000), Err(CredError::PermissionDenied));
}

#[test]
fn privileged_setgid_changes_all_three_ids() {
    let mut cred = Credentials::root();
    assert_eq!(cred.setgid(100), Ok(()));
    assert_eq!(cred.gid, 100);
    assert_eq!(cred.egid, 100);
    assert_eq!(cred.sgid, 100);
}

#[test]
fn unprivileged_setgid_to_arbitrary_id_is_eperm() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setgid(4000), Err(CredError::PermissionDenied));
}

#[test]
fn setreuid_minus_one_leaves_fields_unchanged() {
    let mut cred = Credentials::root();
    cred.setuid(1000).unwrap();
    let before = cred;
    assert_eq!(cred.setreuid(-1, -1), Ok(()));
    assert_eq!(cred, before);
}

#[test]
fn setreuid_updates_saved_uid_when_real_uid_changes() {
    let mut cred = Credentials::root();
    assert_eq!(cred.setreuid(1000, 2000), Ok(()));
    assert_eq!(cred.uid, 1000);
    assert_eq!(cred.euid, 2000);
    assert_eq!(cred.suid, 2000);
}

#[test]
fn setreuid_updates_saved_uid_when_effective_differs_from_real() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setreuid(-1, 1000), Ok(()));
    assert_eq!(cred.suid, 1000);
}

#[test]
fn unprivileged_setreuid_rejects_arbitrary_real_uid() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setreuid(5000, -1), Err(CredError::PermissionDenied));
}

#[test]
fn unprivileged_setreuid_rejects_arbitrary_effective_uid() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setreuid(-1, 5000), Err(CredError::PermissionDenied));
}

#[test]
fn unprivileged_setreuid_allows_swap_with_saved() {
    let mut cred = non_root(1000, 2000);
    assert_eq!(cred.setreuid(-1, 2000), Ok(()));
    assert_eq!(cred.euid, 2000);
    assert_eq!(cred.uid, 1000);
}

#[test]
fn setregid_mirrors_setreuid_semantics() {
    let mut cred = non_root(1000, 1000);
    assert_eq!(cred.setregid(5000, -1), Err(CredError::PermissionDenied));
    assert_eq!(cred.setregid(-1, 1000), Ok(()));
    assert_eq!(cred.sgid, 1000);
}

#[test]
fn privileged_setregid_sets_both_and_saved() {
    let mut cred = Credentials::root();
    assert_eq!(cred.setregid(100, 200), Ok(()));
    assert_eq!(cred.gid, 100);
    assert_eq!(cred.egid, 200);
    assert_eq!(cred.sgid, 200);
}

#[test]
fn apply_umask_clears_masked_permission_bits() {
    assert_eq!(apply_umask(0o666, DEFAULT_UMASK), 0o644);
    assert_eq!(apply_umask(0o777, DEFAULT_UMASK), 0o755);
}

#[test]
fn apply_umask_zero_leaves_mode_untouched() {
    assert_eq!(apply_umask(0o666, 0), 0o666);
}

#[test]
fn apply_umask_does_not_touch_setuid_setgid_sticky_bits() {
    assert_eq!(apply_umask(0o7666, DEFAULT_UMASK), 0o7644);
}

#[test]
fn tmpfs_create_applies_umask_to_stored_mode() {
    let mut fs = TmpFs::new();
    let umask = 0o027;
    let mode = apply_umask(0o666, umask);
    let ino = fs.open_with_flags("/f", O_CREAT | O_RDWR, mode, (0, 0)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o640);
}

#[test]
fn tmpfs_mkdir_applies_umask_to_stored_mode() {
    let mut fs = TmpFs::new();
    let umask = 0o027;
    let mode = apply_umask(0o777, umask);
    let ino = fs.mkdir("/d", mode, (0, 0)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o750);
}

#[test]
fn ext2_create_applies_umask_to_stored_mode() {
    let mut fs = fresh_ext2();
    let umask = 0o027;
    let mode = apply_umask(0o666, umask);
    let ino = fs.open_with_flags("/f", O_CREAT | O_RDWR, mode, (0, 0)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o640);
}

#[test]
fn ext2_mkdir_applies_umask_to_stored_mode() {
    let mut fs = fresh_ext2();
    let umask = 0o027;
    let mode = apply_umask(0o777, umask);
    let ino = fs.mkdir("/d", mode, (0, 0)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.mode & 0o7777, 0o750);
}

#[test]
fn credentials_are_copied_on_fork_inheritance() {
    let mut parent = Credentials::root();
    parent.setuid(1000).unwrap();
    let mut child = parent;
    assert_eq!(child, parent);
    child.setreuid(-1, 1000).unwrap();
    parent.setreuid(-1, 0).unwrap_err();
    assert_eq!(child.euid, 1000);
    assert_eq!(parent.uid, 1000);
    assert_eq!(parent.euid, 1000);
}
