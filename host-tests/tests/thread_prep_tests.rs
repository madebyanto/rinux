extern crate alloc;

use alloc::sync::Arc;
use hosttest::address_space::AddressSpace;
use hosttest::fs::fd::{FdEntry, FdTable};
use hosttest::fs::procfs::{ProcEntry, ProcFs, ProcInfo};
use hosttest::fs::vfs::{DirCursor, FileSystem};
use hosttest::paging::init_kernel_root;
use hosttest::signal::{SigAction, Signal, NSIG};
use hosttest::thread::{
    new_actions, new_files, release_files, reset_actions_for_exec, valid_user_fs_base, Resources,
    Sharing, USER_FS_BASE_LIMIT,
};
use hosttest::user_memory::{SharedMemory, UserMemory};
use hosttest::vma::{self, VmMap};
use hosttest::{free_frame_count, init_frames, lock_page_table_tests, uaccess};

const PAGE: usize = 4096;
const RW: u32 = vma::PROT_READ | vma::PROT_WRITE;

fn setup() -> std::sync::MutexGuard<'static, ()> {
    let lock = lock_page_table_tests();
    init_frames();
    init_kernel_root();
    lock
}

fn memory() -> UserMemory {
    let space = AddressSpace::new().expect("address space");
    UserMemory::new(space, VmMap::new(), 0, 0)
}

fn resources() -> Resources {
    let mut memory = memory();
    memory
        .mmap(0, PAGE, RW, vma::MAP_POPULATE)
        .expect("populated mapping");
    Resources {
        memory: Arc::new(SharedMemory::new(memory)),
        files: new_files(FdTable::new()),
        actions: new_actions([SigAction::DEFAULT; NSIG]),
    }
}

fn caught() -> SigAction {
    SigAction {
        handler: uaccess::PROGRAM_BASE as u64,
        ..SigAction::DEFAULT
    }
}

#[test]
fn shared_memory_frames_survive_until_the_last_reference() {
    let _lock = setup();
    let warmup = resources();
    drop(warmup);
    let baseline = free_frame_count();

    let leader = resources();
    let thread = leader.derive(Sharing::THREAD).expect("thread");
    assert!(Arc::ptr_eq(&leader.memory, &thread.memory));
    let populated = free_frame_count();
    assert!(populated < baseline);

    drop(leader);
    assert_eq!(free_frame_count(), populated);
    assert!(thread.memory.lock().vma.find(uaccess::MMAP_TOP - PAGE).is_some());

    drop(thread);
    assert_eq!(free_frame_count(), baseline);
}

#[test]
fn thread_sharing_sees_every_memory_change() {
    let _lock = setup();
    let leader = resources();
    let thread = leader.derive(Sharing::THREAD).expect("thread");
    let base = thread
        .memory
        .lock()
        .mmap(0, PAGE, RW, 0)
        .expect("mapping");
    assert!(leader.memory.lock().vma.find(base).is_some());
    assert_eq!(leader.memory.root(), thread.memory.root());
}

#[test]
fn fork_copies_the_memory_map_and_heap_bounds() {
    let _lock = setup();
    let parent = resources();
    parent.memory.lock().heap_start = uaccess::PROGRAM_BASE;
    parent.memory.lock().heap_break = uaccess::PROGRAM_BASE;
    let child = parent.derive(Sharing::FORK).expect("fork");
    assert!(!Arc::ptr_eq(&parent.memory, &child.memory));
    assert_ne!(parent.memory.root(), child.memory.root());
    assert_eq!(child.memory.lock().heap_start, uaccess::PROGRAM_BASE);

    let base = child.memory.lock().mmap(0, PAGE, RW, 0).expect("mapping");
    assert!(parent.memory.lock().vma.find(base).is_none());
    child.memory.lock().heap_break += PAGE;
    assert_eq!(parent.memory.lock().heap_break, uaccess::PROGRAM_BASE);
}

#[test]
fn descriptor_table_is_shared_by_threads_and_copied_by_fork() {
    let _lock = setup();
    let leader = resources();
    let thread = leader.derive(Sharing::THREAD).expect("thread");
    let child = leader.derive(Sharing::FORK).expect("fork");

    let fd = thread
        .files
        .lock()
        .install(FdEntry::Console)
        .expect("install");
    assert!(leader.files.lock().entry(fd).is_ok());
    assert!(child.files.lock().entry(fd).is_err());
}

#[test]
fn descriptor_table_is_released_only_by_its_last_holder() {
    let files = new_files(FdTable::new());
    let other = files.clone();
    assert!(release_files(files).is_none());
    assert!(release_files(other).is_some());
}

#[test]
fn signal_actions_are_shared_by_threads_and_copied_by_fork() {
    let _lock = setup();
    let leader = resources();
    let thread = leader.derive(Sharing::THREAD).expect("thread");
    let child = leader.derive(Sharing::FORK).expect("fork");
    let index = Signal::INT.index();

    thread.actions.lock()[index] = caught();
    assert_eq!(leader.actions.lock()[index], caught());
    assert_eq!(child.actions.lock()[index], SigAction::DEFAULT);
}

#[test]
fn each_sharing_flag_is_independent() {
    let _lock = setup();
    let leader = resources();
    let sharing = Sharing {
        vm: true,
        files: false,
        sighand: false,
    };
    let other = leader.derive(sharing).expect("derive");
    assert!(Arc::ptr_eq(&leader.memory, &other.memory));
    assert!(!Arc::ptr_eq(&leader.files, &other.files));
    assert!(!Arc::ptr_eq(&leader.actions, &other.actions));
}

#[test]
fn exec_reset_keeps_ignored_actions_and_drops_handlers() {
    let ignored = SigAction {
        handler: 1,
        ..SigAction::DEFAULT
    };
    let mut actions = [SigAction::DEFAULT; NSIG];
    actions[Signal::INT.index()] = caught();
    actions[Signal::TERM.index()] = ignored;
    let reset = reset_actions_for_exec(&actions);
    assert_eq!(reset[Signal::INT.index()], SigAction::DEFAULT);
    assert_eq!(reset[Signal::TERM.index()], ignored);
}

#[test]
fn fs_base_must_be_a_canonical_user_address() {
    assert!(valid_user_fs_base(0));
    assert!(valid_user_fs_base(uaccess::PROGRAM_BASE as u64));
    assert!(valid_user_fs_base(0x0000_7FFF_FFFF_FFFF));
    assert!(!valid_user_fs_base(USER_FS_BASE_LIMIT));
    assert!(!valid_user_fs_base(0x0000_8000_0000_0000));
    assert!(!valid_user_fs_base(0xFFFF_8000_0000_0000));
    assert!(!valid_user_fs_base(u64::MAX));
}

struct ThreadedProcInfo;

fn entry(pid: u32, tgid: u32) -> ProcEntry {
    ProcEntry {
        pid,
        tgid,
        ppid: 1,
        pgid: tgid,
        sid: tgid,
        state_char: b'S',
        name: [0; 16],
        vm_size_kb: 0,
        uid: 0,
        euid: 0,
        gid: 0,
        egid: 0,
    }
}

impl ProcInfo for ThreadedProcInfo {
    fn uptime_ticks(&self) -> u64 {
        0
    }
    fn free_frames(&self) -> usize {
        0
    }
    fn total_frames(&self) -> usize {
        0
    }
    fn current_pid(&self) -> u32 {
        7
    }
    fn list_processes(&self) -> Vec<ProcEntry> {
        vec![entry(7, 7), entry(9, 7)]
    }
}

fn read_text(fs: &mut ProcFs, path: &str) -> String {
    let node = fs.open(path).expect("open");
    let mut buffer = [0u8; 512];
    let count = fs.read(node, 0, &mut buffer).expect("read");
    String::from_utf8(buffer[..count].to_vec()).expect("utf8")
}

#[test]
fn proc_status_reports_thread_group_and_thread_ids() {
    let mut fs = ProcFs::new(Box::new(ThreadedProcInfo));
    let status = read_text(&mut fs, "/9/status");
    assert!(status.contains("Tgid:\t7\nPid:\t9\n"));
    assert!(read_text(&mut fs, "/7/status").contains("Tgid:\t7\nPid:\t7\n"));
}

#[test]
fn proc_root_lists_only_thread_group_leaders() {
    let mut fs = ProcFs::new(Box::new(ThreadedProcInfo));
    let root = fs.open("/").expect("root");
    let mut cursor = DirCursor::new();
    let mut names = Vec::new();
    while let Some(entry) = fs.readdir(root, &mut cursor).expect("readdir") {
        names.push(entry.name);
    }
    assert!(names.iter().any(|name| name == "7"));
    assert!(!names.iter().any(|name| name == "9"));
}
