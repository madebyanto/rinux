extern crate alloc;

use alloc::sync::Arc;
use hosttest::address_space::AddressSpace;
use hosttest::fs::fd::FdTable;
use hosttest::paging::init_kernel_root;
use hosttest::pid::INIT_PID;
use hosttest::signal::{SigAction, SigSet, Signal, NSIG};
use hosttest::syscall_abi::*;
use hosttest::thread::{
    child_identity, clear_tid_write_needed, exec_takes_leader_pid, exit_role, group_alive,
    is_sibling, leader_reapable, live_others, live_threads, new_actions, new_files, parse_clone,
    pick_signal_thread, signal_permitted, tid_address, ChildIdentity, CloneError, CloneRequest,
    ExitRole, Member, ParentIdentity, Resources, Sharing, USER_FS_BASE_LIMIT,
};
use hosttest::user_memory::{SharedMemory, UserMemory};
use hosttest::vma::VmMap;
use hosttest::{init_frames, lock_page_table_tests};

const STACK: u64 = 0x80_0010_0000;
const TLS: u64 = 0x80_0000_2000;

const THREAD_FLAGS: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID;

fn alive(tid: u32, tgid: u32) -> Member {
    Member {
        tid,
        tgid,
        zombie: false,
        blocked: SigSet::EMPTY,
    }
}

fn dead(tid: u32, tgid: u32) -> Member {
    Member {
        zombie: true,
        ..alive(tid, tgid)
    }
}

fn blocking(tid: u32, tgid: u32, signal: Signal) -> Member {
    Member {
        blocked: SigSet::singleton(signal),
        ..alive(tid, tgid)
    }
}

fn parent(tid: u32, tgid: u32) -> ParentIdentity {
    ParentIdentity {
        tid,
        tgid,
        parent: Some(2),
        pgid: 7,
        sid: 5,
    }
}

#[test]
fn clone_flag_values_follow_linux() {
    assert_eq!(CLONE_VM, 0x100);
    assert_eq!(CLONE_FS, 0x200);
    assert_eq!(CLONE_FILES, 0x400);
    assert_eq!(CLONE_SIGHAND, 0x800);
    assert_eq!(CLONE_PARENT, 0x8000);
    assert_eq!(CLONE_THREAD, 0x1_0000);
    assert_eq!(CLONE_SETTLS, 0x8_0000);
    assert_eq!(CLONE_PARENT_SETTID, 0x10_0000);
    assert_eq!(CLONE_CHILD_CLEARTID, 0x20_0000);
    assert_eq!(CLONE_CHILD_SETTID, 0x100_0000);
    assert_eq!(CSIGNAL, 0xff);
}

#[test]
fn thread_without_sighand_is_invalid() {
    assert_eq!(
        parse_clone(CLONE_THREAD | CLONE_VM, STACK, 0),
        Err(CloneError::Invalid)
    );
    assert_eq!(parse_clone(CLONE_THREAD, STACK, 0), Err(CloneError::Invalid));
}

#[test]
fn sighand_without_vm_is_invalid() {
    assert_eq!(parse_clone(CLONE_SIGHAND, 0, 0), Err(CloneError::Invalid));
    assert_eq!(
        parse_clone(CLONE_SIGHAND | CLONE_THREAD, STACK, 0),
        Err(CloneError::Invalid)
    );
}

#[test]
fn shared_vm_requires_a_child_stack() {
    assert_eq!(parse_clone(CLONE_VM, 0, 0), Err(CloneError::Invalid));
    assert_eq!(
        parse_clone(CLONE_VM | CLONE_SIGHAND | CLONE_THREAD, 0, 0),
        Err(CloneError::Invalid)
    );
    assert!(parse_clone(CLONE_VM, STACK, 0).is_ok());
}

#[test]
fn unknown_and_unsupported_flags_are_rejected() {
    for flag in [
        0x0000_1000u64,
        0x0000_2000,
        0x0000_4000,
        0x0002_0000,
        0x0080_0000,
        0x0200_0000,
        0x4000_0000,
        1 << 32,
        1 << 63,
    ] {
        assert_eq!(
            parse_clone(flag, STACK, 0),
            Err(CloneError::Invalid),
            "flag {flag:#x}"
        );
    }
}

#[test]
fn sysvsem_and_detached_are_accepted_as_noops() {
    assert_eq!(CLONE_SYSVSEM, 0x0004_0000);
    assert_eq!(CLONE_DETACHED, 0x0040_0000);
    let plain = parse_clone(THREAD_FLAGS, STACK, TLS).expect("plain thread");
    let glibc = parse_clone(THREAD_FLAGS | CLONE_SYSVSEM, STACK, TLS).expect("glibc thread");
    let musl = parse_clone(THREAD_FLAGS | CLONE_SYSVSEM | CLONE_DETACHED, STACK, TLS)
        .expect("musl thread");
    assert_eq!(plain, glibc);
    assert_eq!(plain, musl);
    assert_eq!(
        parse_clone(CLONE_DETACHED, 0, 0).expect("detached fork"),
        parse_clone(0, 0, 0).expect("plain fork")
    );
    assert_eq!(
        parse_clone(CLONE_SYSVSEM | CLONE_THREAD, STACK, 0),
        Err(CloneError::Invalid)
    );
}

#[test]
fn pthread_style_flags_describe_a_thread() {
    let request = parse_clone(THREAD_FLAGS, STACK, TLS).expect("thread request");
    assert!(request.thread);
    assert!(!request.share_parent);
    assert_eq!(request.exit_signal, None);
    assert_eq!(request.new_stack, Some(STACK));
    assert_eq!(request.tls, Some(TLS));
    assert!(request.parent_settid);
    assert!(request.child_cleartid);
    assert!(!request.child_settid);
    assert_eq!(
        request.sharing,
        Sharing {
            vm: true,
            files: true,
            sighand: true
        }
    );
}

#[test]
fn tls_is_ignored_without_settls_and_checked_with_it() {
    let request = parse_clone(CLONE_VM, STACK, u64::MAX).expect("tls ignored");
    assert_eq!(request.tls, None);
    assert_eq!(
        parse_clone(CLONE_VM | CLONE_SETTLS, STACK, USER_FS_BASE_LIMIT),
        Err(CloneError::BadTls)
    );
    assert_eq!(
        parse_clone(CLONE_VM | CLONE_SETTLS, STACK, USER_FS_BASE_LIMIT - 1)
            .expect("canonical tls")
            .tls,
        Some(USER_FS_BASE_LIMIT - 1)
    );
}

#[test]
fn exit_signal_comes_from_csignal() {
    assert_eq!(
        parse_clone(17, 0, 0).expect("sigchld").exit_signal,
        Some(Signal::CHLD)
    );
    assert_eq!(
        parse_clone(Signal::USR1.number() as u64, 0, 0)
            .expect("usr1")
            .exit_signal,
        Some(Signal::USR1)
    );
    assert_eq!(
        parse_clone(0, 0, 0).expect("default").exit_signal,
        Some(Signal::CHLD)
    );
    assert_eq!(
        parse_clone(CLONE_VM, STACK, 0).expect("vm fork").exit_signal,
        Some(Signal::CHLD)
    );
    assert_eq!(
        parse_clone(NSIG as u64 + 1, 0, 0),
        Err(CloneError::Invalid)
    );
    assert_eq!(parse_clone(0xff, 0, 0), Err(CloneError::Invalid));
}

#[test]
fn threads_have_no_exit_signal() {
    let request = parse_clone(THREAD_FLAGS | 17, STACK, TLS).expect("thread with csignal");
    assert_eq!(request.exit_signal, None);
}

#[test]
fn plain_sigchld_clone_matches_the_fork_request() {
    assert_eq!(parse_clone(17, 0, 0), Ok(CloneRequest::FORK));
    assert_eq!(parse_clone(0, 0, 0), Ok(CloneRequest::FORK));
}

#[test]
fn new_stack_is_optional_without_shared_vm() {
    let request = parse_clone(17, STACK, 0).expect("fork with stack");
    assert_eq!(request.new_stack, Some(STACK));
    assert_eq!(parse_clone(17, 0, 0).expect("fork").new_stack, None);
}

#[test]
fn child_settid_and_cleartid_are_independent() {
    let settid = parse_clone(17 | CLONE_CHILD_SETTID, 0, 0).expect("settid");
    assert!(settid.child_settid && !settid.child_cleartid);
    let both = parse_clone(17 | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID, 0, 0).expect("both");
    assert!(both.child_settid && both.child_cleartid);
}

#[test]
fn process_clone_gets_its_own_thread_group() {
    let request = parse_clone(17, 0, 0).expect("fork");
    let child = child_identity(&request, &parent(9, 4), 20).expect("child");
    assert_eq!(
        child,
        ChildIdentity {
            tid: 20,
            tgid: 20,
            parent: Some(4),
            pgid: 7,
            sid: 5,
            exit_signal: Some(Signal::CHLD),
        }
    );
}

#[test]
fn thread_clone_joins_the_callers_group() {
    let request = parse_clone(THREAD_FLAGS, STACK, TLS).expect("thread");
    let child = child_identity(&request, &parent(4, 4), 21).expect("thread");
    assert_eq!(
        child,
        ChildIdentity {
            tid: 21,
            tgid: 4,
            parent: Some(2),
            pgid: 7,
            sid: 5,
            exit_signal: None,
        }
    );
}

#[test]
fn thread_created_by_a_secondary_thread_joins_the_same_group() {
    let request = parse_clone(THREAD_FLAGS, STACK, TLS).expect("thread");
    let child = child_identity(&request, &parent(21, 4), 22).expect("thread");
    assert_eq!(child.tgid, 4);
    assert_eq!(child.parent, Some(2));
}

#[test]
fn process_cloned_by_a_secondary_thread_is_a_child_of_the_group() {
    let request = parse_clone(17, 0, 0).expect("fork");
    let child = child_identity(&request, &parent(21, 4), 30).expect("child");
    assert_eq!(child.parent, Some(4));
    assert_eq!(child.tgid, 30);
}

#[test]
fn clone_parent_adopts_the_callers_parent() {
    let request = parse_clone(17 | CLONE_PARENT, 0, 0).expect("sibling");
    let child = child_identity(&request, &parent(9, 9), 40).expect("sibling");
    assert_eq!(child.parent, Some(2));
    assert_eq!(child.tgid, 40);
}

#[test]
fn clone_parent_is_refused_for_init_and_orphans() {
    let request = parse_clone(17 | CLONE_PARENT, 0, 0).expect("sibling");
    let init = ParentIdentity {
        tid: INIT_PID,
        tgid: INIT_PID,
        parent: None,
        pgid: 1,
        sid: 1,
    };
    assert_eq!(
        child_identity(&request, &init, 2),
        Err(CloneError::Invalid)
    );
    let forged = ParentIdentity {
        parent: None,
        ..parent(9, 9)
    };
    assert_eq!(
        child_identity(&request, &forged, 3),
        Err(CloneError::Invalid)
    );
    let init_with_parent = ParentIdentity {
        parent: Some(5),
        ..init
    };
    assert_eq!(
        child_identity(&request, &init_with_parent, 4),
        Err(CloneError::Invalid)
    );
}

#[test]
fn set_tid_address_maps_null_to_none() {
    assert_eq!(tid_address(0), None);
    assert_eq!(tid_address(STACK), Some(STACK));
}

#[test]
fn clear_tid_is_written_only_while_memory_is_shared() {
    assert!(!clear_tid_write_needed(0));
    assert!(!clear_tid_write_needed(1));
    assert!(clear_tid_write_needed(2));
    assert!(clear_tid_write_needed(5));
}

#[test]
fn group_counting_ignores_zombies_and_other_groups() {
    let members = [
        alive(4, 4),
        alive(5, 4),
        dead(6, 4),
        alive(7, 7),
        dead(8, 8),
    ];
    assert_eq!(live_threads(members, 4), 2);
    assert_eq!(live_threads(members, 7), 1);
    assert_eq!(live_threads(members, 8), 0);
    assert_eq!(live_others(members, 4, 4), 1);
    assert_eq!(live_others(members, 4, 5), 1);
    assert_eq!(live_others(members, 4, 6), 2);
    assert!(group_alive(members, 4));
    assert!(!group_alive(members, 8));
    assert!(!group_alive(members, 99));
}

#[test]
fn exit_roles_cover_leader_and_secondary_threads() {
    assert_eq!(exit_role(false, 1), ExitRole::Detach);
    assert_eq!(exit_role(false, 3), ExitRole::Detach);
    assert_eq!(exit_role(false, 0), ExitRole::DetachFinal);
    assert_eq!(exit_role(true, 2), ExitRole::HoldLeader);
    assert_eq!(exit_role(true, 0), ExitRole::ReportLeader);
    assert!(ExitRole::Detach.reaps_itself() && !ExitRole::Detach.reports_group());
    assert!(ExitRole::DetachFinal.reaps_itself() && ExitRole::DetachFinal.reports_group());
    assert!(!ExitRole::HoldLeader.reaps_itself() && !ExitRole::HoldLeader.reports_group());
    assert!(!ExitRole::ReportLeader.reaps_itself() && ExitRole::ReportLeader.reports_group());
}

#[test]
fn secondary_threads_exit_without_a_report_until_the_last_one() {
    let mut members = vec![alive(4, 4), alive(5, 4), alive(6, 4)];
    let mut reports = 0;
    for tid in [6u32, 5, 4] {
        let others = live_others(members.iter().copied(), 4, tid);
        let role = exit_role(tid == 4, others);
        if role.reports_group() {
            reports += 1;
        }
        members.iter_mut().find(|m| m.tid == tid).unwrap().zombie = true;
    }
    assert_eq!(reports, 1);
}

#[test]
fn leader_exiting_first_is_held_until_the_last_thread_reports() {
    let mut members = vec![alive(4, 4), alive(5, 4), alive(6, 4)];
    let mut roles = Vec::new();
    for tid in [4u32, 5, 6] {
        let others = live_others(members.iter().copied(), 4, tid);
        roles.push(exit_role(tid == 4, others));
        members.iter_mut().find(|m| m.tid == tid).unwrap().zombie = true;
        let reapable = leader_reapable(members.iter().copied(), 4);
        assert_eq!(reapable, tid == 6, "after tid {tid}");
    }
    assert_eq!(
        roles,
        vec![ExitRole::HoldLeader, ExitRole::Detach, ExitRole::DetachFinal]
    );
}

#[test]
fn single_threaded_process_reports_on_its_own_exit() {
    let members = [alive(9, 9)];
    assert_eq!(
        exit_role(true, live_others(members, 9, 9)),
        ExitRole::ReportLeader
    );
}

#[test]
fn leader_is_reapable_only_when_it_is_a_zombie_and_alone() {
    assert!(leader_reapable([dead(4, 4)], 4));
    assert!(!leader_reapable([alive(4, 4)], 4));
    assert!(!leader_reapable([dead(4, 4), alive(5, 4)], 4));
    assert!(leader_reapable([dead(4, 4), dead(5, 4)], 4));
    assert!(!leader_reapable([dead(5, 4)], 4));
    assert!(!leader_reapable([dead(9, 9)], 4));
    assert!(leader_reapable([dead(4, 4), alive(9, 9)], 4));
}

#[test]
fn siblings_exclude_the_caller_zombies_and_other_groups() {
    assert!(is_sibling(&alive(5, 4), 4, 6));
    assert!(is_sibling(&alive(4, 4), 4, 6));
    assert!(!is_sibling(&alive(6, 4), 4, 6));
    assert!(!is_sibling(&dead(5, 4), 4, 6));
    assert!(!is_sibling(&alive(5, 9), 4, 6));
}

#[test]
fn exec_from_a_secondary_thread_takes_the_leader_pid() {
    assert!(exec_takes_leader_pid(7, 4));
    assert!(!exec_takes_leader_pid(4, 4));
}

#[test]
fn init_group_only_accepts_signals_from_itself() {
    assert!(signal_permitted(INIT_PID, INIT_PID));
    assert!(!signal_permitted(5, INIT_PID));
    assert!(signal_permitted(5, 6));
    assert!(signal_permitted(INIT_PID, 6));
}

#[test]
fn signal_target_prefers_the_leader_when_it_accepts_the_signal() {
    let members = [alive(5, 4), alive(4, 4), alive(6, 4)];
    assert_eq!(pick_signal_thread(members, 4, Signal::USR1), Some(4));
}

#[test]
fn signal_target_skips_threads_that_block_the_signal() {
    let members = [
        blocking(4, 4, Signal::USR1),
        blocking(5, 4, Signal::USR1),
        alive(6, 4),
    ];
    assert_eq!(pick_signal_thread(members, 4, Signal::USR1), Some(6));
    assert_eq!(pick_signal_thread(members, 4, Signal::USR2), Some(4));
}

#[test]
fn signal_blocked_everywhere_falls_back_to_the_leader() {
    let members = [
        blocking(4, 4, Signal::USR1),
        blocking(5, 4, Signal::USR1),
    ];
    assert_eq!(pick_signal_thread(members, 4, Signal::USR1), Some(4));
}

#[test]
fn signal_target_skips_a_zombie_leader() {
    let members = [dead(4, 4), alive(5, 4), alive(6, 4)];
    assert_eq!(pick_signal_thread(members, 4, Signal::TERM), Some(5));
    let blocked = [dead(4, 4), blocking(5, 4, Signal::TERM), alive(6, 4)];
    assert_eq!(pick_signal_thread(blocked, 4, Signal::TERM), Some(6));
    let all_blocked = [dead(4, 4), blocking(5, 4, Signal::TERM)];
    assert_eq!(pick_signal_thread(all_blocked, 4, Signal::TERM), Some(5));
}

#[test]
fn signal_to_a_dead_group_still_names_the_leader() {
    let members = [dead(4, 4), dead(5, 4)];
    assert_eq!(pick_signal_thread(members, 4, Signal::TERM), Some(4));
    assert_eq!(pick_signal_thread(members, 9, Signal::TERM), None);
}

#[test]
fn uncatchable_signals_ignore_the_blocked_mask() {
    let mut leader = alive(4, 4);
    leader.blocked = SigSet::singleton(Signal::KILL);
    let members = [leader, alive(5, 4)];
    assert_eq!(pick_signal_thread(members, 4, Signal::KILL), Some(4));
}

#[test]
fn signal_target_ignores_other_groups() {
    let members = [alive(7, 7), alive(8, 4), alive(9, 9)];
    assert_eq!(pick_signal_thread(members, 4, Signal::USR1), Some(8));
}

fn setup() -> std::sync::MutexGuard<'static, ()> {
    let lock = lock_page_table_tests();
    init_frames();
    init_kernel_root();
    lock
}

fn parent_resources() -> Resources {
    let space = AddressSpace::new().expect("address space");
    let memory = UserMemory::new(space, VmMap::new(), 0, 0);
    Resources {
        memory: Arc::new(SharedMemory::new(memory)),
        files: new_files(FdTable::new()),
        actions: new_actions([SigAction::DEFAULT; NSIG]),
    }
}

#[test]
fn full_thread_request_shares_every_resource() {
    let _lock = setup();
    let parent = parent_resources();
    let request = parse_clone(THREAD_FLAGS, STACK, TLS).expect("thread");
    let child = parent.derive(request.sharing).expect("derive");
    assert!(Arc::ptr_eq(&parent.memory, &child.memory));
    assert!(Arc::ptr_eq(&parent.files, &child.files));
    assert!(Arc::ptr_eq(&parent.actions, &child.actions));
}

#[test]
fn thread_without_clone_files_gets_a_private_descriptor_table() {
    let _lock = setup();
    let parent = parent_resources();
    let flags = CLONE_VM | CLONE_SIGHAND | CLONE_THREAD;
    let request = parse_clone(flags, STACK, 0).expect("thread");
    let child = parent.derive(request.sharing).expect("derive");
    assert!(Arc::ptr_eq(&parent.memory, &child.memory));
    assert!(Arc::ptr_eq(&parent.actions, &child.actions));
    assert!(!Arc::ptr_eq(&parent.files, &child.files));
}

#[test]
fn shared_vm_without_sighand_copies_dispositions_only() {
    let _lock = setup();
    let parent = parent_resources();
    let request = parse_clone(CLONE_VM | CLONE_FILES | 17, STACK, 0).expect("vm clone");
    let child = parent.derive(request.sharing).expect("derive");
    assert!(Arc::ptr_eq(&parent.memory, &child.memory));
    assert!(Arc::ptr_eq(&parent.files, &child.files));
    assert!(!Arc::ptr_eq(&parent.actions, &child.actions));
}

#[test]
fn fork_like_request_copies_everything() {
    let _lock = setup();
    let parent = parent_resources();
    let child = parent
        .derive(CloneRequest::FORK.sharing)
        .expect("derive");
    assert!(!Arc::ptr_eq(&parent.memory, &child.memory));
    assert!(!Arc::ptr_eq(&parent.files, &child.files));
    assert!(!Arc::ptr_eq(&parent.actions, &child.actions));
}
