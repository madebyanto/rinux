use hosttest::fs::devfs::{DevFs, INODE_CONSOLE, INODE_NULL, INODE_ROOT};
use hosttest::fs::procfs::{ProcEntry, ProcFs, ProcInfo};
use hosttest::fs::tmpfs::TmpFs;
use hosttest::fs::vfs::{DirCursor, FileSystem, FileType, VfsError, O_CREAT, O_EXCL, O_RDWR, O_TRUNC};
use alloc::vec::Vec;

extern crate alloc;

struct FakeProcInfo {
    ticks: u64,
    free: usize,
    total: usize,
    cur_pid: u32,
    procs: Vec<ProcEntry>,
}

impl ProcInfo for FakeProcInfo {
    fn uptime_ticks(&self) -> u64 { self.ticks }
    fn free_frames(&self) -> usize { self.free }
    fn total_frames(&self) -> usize { self.total }
    fn current_pid(&self) -> u32 { self.cur_pid }
    fn list_processes(&self) -> Vec<ProcEntry> { self.procs.clone() }
}

fn fake_info() -> FakeProcInfo {
    let mut name = [0u8; 16];
    name[..4].copy_from_slice(b"init");
    FakeProcInfo {
        ticks: 1234,
        free: 100,
        total: 256,
        cur_pid: 1,
        procs: alloc::vec![ProcEntry { pid: 1, tgid: 1, ppid: 0, pgid: 1, sid: 1, state_char: b'R', name, vm_size_kb: 0, uid: 0, euid: 0, gid: 0, egid: 0 }],
    }
}

#[test]
fn devfs_open_root() {
    let mut fs = DevFs::new(42);
    let ino = fs.open("/").unwrap();
    assert_eq!(ino, INODE_ROOT);
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.kind, FileType::Directory);
}

#[test]
fn devfs_null_reads_zero_bytes() {
    let mut fs = DevFs::new(1);
    let ino = fs.open("/null").unwrap();
    assert_eq!(ino, INODE_NULL);
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.kind, FileType::CharDevice);
    let mut buf = [0xFFu8; 16];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn devfs_zero_fills_buffer() {
    let mut fs = DevFs::new(1);
    let ino = fs.open("/zero").unwrap();
    let mut buf = [0xFFu8; 8];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, 8);
    assert!(buf.iter().all(|&b| b == 0));
}

#[test]
fn devfs_full_write_returns_no_space() {
    let mut fs = DevFs::new(1);
    let ino = fs.open("/full").unwrap();
    let err = fs.write(ino, 0, b"x").unwrap_err();
    assert_eq!(err, VfsError::NoSpace);
}

#[test]
fn devfs_urandom_produces_bytes() {
    let mut fs = DevFs::new(99);
    let ino = fs.open("/urandom").unwrap();
    let mut buf = [0u8; 32];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, 32);
    assert!(buf.iter().any(|&b| b != 0));
}

#[test]
fn devfs_random_same_seed_same_bytes() {
    let mut fs1 = DevFs::new(7);
    let mut fs2 = DevFs::new(7);
    let ino1 = fs1.open("/random").unwrap();
    let ino2 = fs2.open("/random").unwrap();
    let mut buf1 = [0u8; 16];
    let mut buf2 = [0u8; 16];
    fs1.read(ino1, 0, &mut buf1).unwrap();
    fs2.read(ino2, 0, &mut buf2).unwrap();
    assert_eq!(buf1, buf2);
}

#[test]
fn devfs_tty_read_unsupported() {
    let mut fs = DevFs::new(1);
    let ino = fs.open("/tty").unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(fs.read(ino, 0, &mut buf), Err(VfsError::Unsupported));
}

#[test]
fn devfs_console_stat_char_device() {
    let mut fs = DevFs::new(1);
    let stat = fs.stat(INODE_CONSOLE).unwrap();
    assert_eq!(stat.kind, FileType::CharDevice);
}

#[test]
fn devfs_readdir_lists_all_entries() {
    let mut fs = DevFs::new(1);
    let mut cursor = DirCursor::new();
    let mut names = alloc::vec::Vec::new();
    loop {
        match fs.readdir(INODE_ROOT, &mut cursor).unwrap() {
            None => break,
            Some(e) => names.push(e.name),
        }
    }
    assert!(names.contains(&alloc::string::String::from(".")));
    assert!(names.contains(&alloc::string::String::from("..")));
    assert!(names.contains(&alloc::string::String::from("null")));
    assert!(names.contains(&alloc::string::String::from("zero")));
    assert!(names.contains(&alloc::string::String::from("full")));
    assert!(names.contains(&alloc::string::String::from("urandom")));
    assert!(names.contains(&alloc::string::String::from("random")));
    assert!(names.contains(&alloc::string::String::from("tty")));
    assert!(names.contains(&alloc::string::String::from("console")));
}

#[test]
fn devfs_mkdir_returns_readonly() {
    let mut fs = DevFs::new(1);
    assert_eq!(fs.mkdir("/newdir", 0o755, (0, 0)), Err(VfsError::ReadOnly));
}

#[test]
fn tmpfs_create_and_read_file() {
    let mut fs = TmpFs::new();
    let ino = fs.open_with_flags("/hello.txt", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    let n = fs.write(ino, 0, b"hello").unwrap();
    assert_eq!(n, 5);
    let mut buf = [0u8; 8];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, 5);
    assert_eq!(&buf[..5], b"hello");
}

#[test]
fn tmpfs_open_nonexistent_no_creat_fails() {
    let mut fs = TmpFs::new();
    assert_eq!(fs.open("/missing"), Err(VfsError::NotFound));
}

#[test]
fn tmpfs_oexcl_fails_on_existing() {
    let mut fs = TmpFs::new();
    fs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    assert_eq!(fs.open_with_flags("/f", O_CREAT | O_EXCL | O_RDWR, 0o644, (0, 0)), Err(VfsError::AlreadyExists));
}

#[test]
fn tmpfs_otrunc_clears_data() {
    let mut fs = TmpFs::new();
    let ino = fs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.write(ino, 0, b"data").unwrap();
    fs.open_with_flags("/f", O_TRUNC | O_RDWR, 0o644, (0, 0)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.size, 0);
}

#[test]
fn tmpfs_mkdir_and_readdir() {
    let mut fs = TmpFs::new();
    fs.mkdir("/subdir", 0o755, (0, 0)).unwrap();
    let root = fs.open("/").unwrap();
    let mut cursor = DirCursor::new();
    let mut names = alloc::vec::Vec::new();
    loop {
        match fs.readdir(root, &mut cursor).unwrap() {
            None => break,
            Some(e) => names.push(e.name),
        }
    }
    assert!(names.contains(&alloc::string::String::from("subdir")));
}

#[test]
fn tmpfs_rmdir_nonempty_fails() {
    let mut fs = TmpFs::new();
    fs.mkdir("/d", 0o755, (0, 0)).unwrap();
    fs.open_with_flags("/d/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    assert_eq!(fs.rmdir("/d"), Err(VfsError::NotEmpty));
}

#[test]
fn tmpfs_unlink_removes_file() {
    let mut fs = TmpFs::new();
    fs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.unlink("/f", false).unwrap();
    assert_eq!(fs.open("/f"), Err(VfsError::NotFound));
}

#[test]
fn tmpfs_rename_file() {
    let mut fs = TmpFs::new();
    let ino = fs.open_with_flags("/old", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.write(ino, 0, b"content").unwrap();
    fs.rename("/old", "/new", false).unwrap();
    assert_eq!(fs.open("/old"), Err(VfsError::NotFound));
    let new_ino = fs.open("/new").unwrap();
    let mut buf = [0u8; 16];
    let n = fs.read(new_ino, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"content");
}

#[test]
fn tmpfs_write_beyond_max_fails() {
    let mut fs = TmpFs::new();
    let ino = fs.open_with_flags("/big", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    let huge = alloc::vec![0u8; 2 * 1024 * 1024 + 1];
    assert_eq!(fs.write(ino, 0, &huge), Err(VfsError::NoSpace));
}

#[test]
fn tmpfs_still_open_unlink() {
    let mut fs = TmpFs::new();
    let ino = fs.open_with_flags("/f", O_CREAT | O_RDWR, 0o644, (0, 0)).unwrap();
    fs.write(ino, 0, b"alive").unwrap();
    fs.unlink("/f", true).unwrap();
    assert_eq!(fs.open("/f"), Err(VfsError::NotFound));
    let mut buf = [0u8; 8];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"alive");
    fs.release_unlinked(ino).unwrap();
    assert_eq!(fs.stat(ino), Err(VfsError::NotFound));
}

#[test]
fn procfs_uptime_format() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/uptime").unwrap();
    let mut buf = [0u8; 64];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.contains('.'));
    assert!(text.ends_with('\n'));
}

#[test]
fn procfs_meminfo_contains_keys() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/meminfo").unwrap();
    let mut buf = [0u8; 256];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.contains("MemTotal"));
    assert!(text.contains("MemFree"));
    assert!(text.contains("kB"));
}

#[test]
fn procfs_version_non_empty() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/version").unwrap();
    let mut buf = [0u8; 128];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert!(n > 0);
}

#[test]
fn procfs_self_returns_current_pid() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/self").unwrap();
    let mut buf = [0u8; 16];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    let text = core::str::from_utf8(&buf[..n]).unwrap().trim();
    assert_eq!(text, "1");
}

#[test]
fn procfs_pid_status_contains_name() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/1/status").unwrap();
    let mut buf = [0u8; 256];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.contains("Name:"));
    assert!(text.contains("init"));
    assert!(text.contains("Pid:"));
    assert!(text.contains("Uid:\t0\t0"));
    assert!(text.contains("Gid:\t0\t0"));
}

#[test]
fn procfs_pid_cmdline() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/1/cmdline").unwrap();
    let mut buf = [0u8; 32];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert!(n > 0);
    assert!(buf[..n].contains(&b'i'));
}

#[test]
fn procfs_missing_pid_not_found() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    assert_eq!(fs.open("/999"), Err(VfsError::NotFound));
}

#[test]
fn procfs_readdir_root_has_pid_dirs() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let root = fs.open("/").unwrap();
    let mut cursor = DirCursor::new();
    let mut names = alloc::vec::Vec::new();
    loop {
        match fs.readdir(root, &mut cursor).unwrap() {
            None => break,
            Some(e) => names.push(e.name),
        }
    }
    assert!(names.contains(&alloc::string::String::from("uptime")));
    assert!(names.contains(&alloc::string::String::from("meminfo")));
    assert!(names.contains(&alloc::string::String::from("1")));
}

#[test]
fn procfs_write_returns_readonly() {
    let info = fake_info();
    let mut fs = ProcFs::new(alloc::boxed::Box::new(info));
    let ino = fs.open("/uptime").unwrap();
    assert_eq!(fs.write(ino, 0, b"x"), Err(VfsError::ReadOnly));
}
