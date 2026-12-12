use super::pid::{Pid, INIT_PID};
use super::signal::{SigAction, SigSet, Signal, NSIG};
use crate::fs::fd::FdTable;
use crate::mm::address_space::AddressSpaceError;
use crate::mm::user_memory::SharedMemory;
use crate::sync::SpinLock;
use crate::syscall::abi::{
    CLONE_CHILD_CLEARTID, CLONE_CHILD_SETTID, CLONE_FILES, CLONE_FS, CLONE_PARENT,
    CLONE_PARENT_SETTID, CLONE_SETTLS, CLONE_SIGHAND, CLONE_SYSVSEM, CLONE_THREAD, CLONE_VM,
    CLONE_DETACHED, CSIGNAL,
};
use alloc::sync::Arc;

pub const USER_FS_BASE_LIMIT: u64 = 1 << 47;

pub type SigActions = [SigAction; NSIG];
pub type SharedActions = Arc<SpinLock<SigActions>>;
pub type SharedFiles = Arc<SpinLock<FdTable>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sharing {
    pub vm: bool,
    pub files: bool,
    pub sighand: bool,
}

impl Sharing {
    pub const FORK: Self = Self {
        vm: false,
        files: false,
        sighand: false,
    };

    #[allow(dead_code)]
    pub const THREAD: Self = Self {
        vm: true,
        files: true,
        sighand: true,
    };
}

pub struct Resources {
    pub memory: Arc<SharedMemory>,
    pub files: SharedFiles,
    pub actions: SharedActions,
}

impl Resources {
    pub fn derive(&self, sharing: Sharing) -> Result<Self, AddressSpaceError> {
        let memory = if sharing.vm {
            self.memory.clone()
        } else {
            let copy = self.memory.lock().try_clone()?;
            Arc::new(SharedMemory::new(copy))
        };
        let files = if sharing.files {
            self.files.clone()
        } else {
            copy_files(&self.files)
        };
        let actions = if sharing.sighand {
            self.actions.clone()
        } else {
            let copy = *self.actions.lock();
            new_actions(copy)
        };
        Ok(Self {
            memory,
            files,
            actions,
        })
    }
}

pub fn new_files(table: FdTable) -> SharedFiles {
    Arc::new(SpinLock::new(table))
}

pub fn copy_files(files: &SharedFiles) -> SharedFiles {
    let copy = files.lock().clone();
    new_files(copy)
}

pub fn release_files(files: SharedFiles) -> Option<FdTable> {
    Arc::into_inner(files).map(SpinLock::into_inner)
}

pub fn new_actions(actions: SigActions) -> SharedActions {
    Arc::new(SpinLock::new(actions))
}

pub fn reset_actions_for_exec(actions: &SigActions) -> SigActions {
    let mut reset = *actions;
    for action in reset.iter_mut() {
        if action.is_caught() {
            *action = SigAction::DEFAULT;
        }
    }
    reset
}

pub const fn valid_user_fs_base(address: u64) -> bool {
    address < USER_FS_BASE_LIMIT
}

pub const CLONE_SUPPORTED: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_PARENT
    | CLONE_THREAD
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID
    | CLONE_CHILD_SETTID
    | CLONE_SYSVSEM
    | CLONE_DETACHED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneError {
    Invalid,
    BadTls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloneRequest {
    pub sharing: Sharing,
    pub thread: bool,
    pub share_parent: bool,
    pub exit_signal: Option<Signal>,
    pub new_stack: Option<u64>,
    pub tls: Option<u64>,
    pub parent_settid: bool,
    pub child_settid: bool,
    pub child_cleartid: bool,
}

impl CloneRequest {
    pub const FORK: Self = Self {
        sharing: Sharing::FORK,
        thread: false,
        share_parent: false,
        exit_signal: Some(Signal::CHLD),
        new_stack: None,
        tls: None,
        parent_settid: false,
        child_settid: false,
        child_cleartid: false,
    };
}

pub fn parse_clone(flags: u64, newsp: u64, tls: u64) -> Result<CloneRequest, CloneError> {
    if flags & !(CLONE_SUPPORTED | CSIGNAL) != 0 {
        return Err(CloneError::Invalid);
    }
    let vm = flags & CLONE_VM != 0;
    let sighand = flags & CLONE_SIGHAND != 0;
    let thread = flags & CLONE_THREAD != 0;
    if thread && !sighand {
        return Err(CloneError::Invalid);
    }
    if sighand && !vm {
        return Err(CloneError::Invalid);
    }
    if vm && newsp == 0 {
        return Err(CloneError::Invalid);
    }
    let set_tls = flags & CLONE_SETTLS != 0;
    if set_tls && !valid_user_fs_base(tls) {
        return Err(CloneError::BadTls);
    }
    let exit_signal = if thread {
        None
    } else {
        let raw = (flags & CSIGNAL) as u8;
        if raw == 0 {
            Some(Signal::CHLD)
        } else {
            Some(Signal::from_u8(raw).ok_or(CloneError::Invalid)?)
        }
    };
    Ok(CloneRequest {
        sharing: Sharing {
            vm,
            files: flags & CLONE_FILES != 0,
            sighand,
        },
        thread,
        share_parent: flags & CLONE_PARENT != 0,
        exit_signal,
        new_stack: if newsp == 0 { None } else { Some(newsp) },
        tls: if set_tls { Some(tls) } else { None },
        parent_settid: flags & CLONE_PARENT_SETTID != 0,
        child_settid: flags & CLONE_CHILD_SETTID != 0,
        child_cleartid: flags & CLONE_CHILD_CLEARTID != 0,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentIdentity {
    pub tid: Pid,
    pub tgid: Pid,
    pub parent: Option<Pid>,
    pub pgid: Pid,
    pub sid: Pid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildIdentity {
    pub tid: Pid,
    pub tgid: Pid,
    pub parent: Option<Pid>,
    pub pgid: Pid,
    pub sid: Pid,
    pub exit_signal: Option<Signal>,
}

pub fn child_identity(
    request: &CloneRequest,
    parent: &ParentIdentity,
    tid: Pid,
) -> Result<ChildIdentity, CloneError> {
    if request.share_parent && (parent.tgid == INIT_PID || parent.parent.is_none()) {
        return Err(CloneError::Invalid);
    }
    if request.thread {
        return Ok(ChildIdentity {
            tid,
            tgid: parent.tgid,
            parent: parent.parent,
            pgid: parent.pgid,
            sid: parent.sid,
            exit_signal: None,
        });
    }
    let owner = if request.share_parent {
        parent.parent
    } else {
        Some(parent.tgid)
    };
    Ok(ChildIdentity {
        tid,
        tgid: tid,
        parent: owner,
        pgid: parent.pgid,
        sid: parent.sid,
        exit_signal: request.exit_signal,
    })
}

pub const fn tid_address(raw: u64) -> Option<u64> {
    if raw == 0 {
        None
    } else {
        Some(raw)
    }
}

pub const fn clear_tid_write_needed(memory_references: usize) -> bool {
    memory_references > 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub tid: Pid,
    pub tgid: Pid,
    pub zombie: bool,
    pub blocked: SigSet,
}

impl Member {
    pub const fn alive(&self) -> bool {
        !self.zombie
    }

    pub const fn is_leader(&self) -> bool {
        self.tid == self.tgid
    }
}

pub fn live_threads<I: IntoIterator<Item = Member>>(members: I, tgid: Pid) -> usize {
    members
        .into_iter()
        .filter(|member| member.tgid == tgid && member.alive())
        .count()
}

pub fn live_others<I: IntoIterator<Item = Member>>(members: I, tgid: Pid, tid: Pid) -> usize {
    members
        .into_iter()
        .filter(|member| member.tgid == tgid && member.tid != tid && member.alive())
        .count()
}

pub fn group_alive<I: IntoIterator<Item = Member>>(members: I, tgid: Pid) -> bool {
    live_threads(members, tgid) > 0
}

pub fn leader_reapable<I: IntoIterator<Item = Member>>(members: I, tgid: Pid) -> bool {
    let mut leader_zombie = false;
    for member in members {
        if member.tgid != tgid {
            continue;
        }
        if member.alive() {
            return false;
        }
        if member.is_leader() {
            leader_zombie = true;
        }
    }
    leader_zombie
}

pub const fn is_sibling(member: &Member, tgid: Pid, caller: Pid) -> bool {
    member.tgid == tgid && member.tid != caller && member.alive()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitRole {
    Detach,
    DetachFinal,
    HoldLeader,
    ReportLeader,
}

impl ExitRole {
    pub const fn reaps_itself(self) -> bool {
        matches!(self, Self::Detach | Self::DetachFinal)
    }

    pub const fn reports_group(self) -> bool {
        matches!(self, Self::DetachFinal | Self::ReportLeader)
    }
}

pub const fn exit_role(is_leader: bool, live_others: usize) -> ExitRole {
    match (is_leader, live_others > 0) {
        (false, true) => ExitRole::Detach,
        (false, false) => ExitRole::DetachFinal,
        (true, true) => ExitRole::HoldLeader,
        (true, false) => ExitRole::ReportLeader,
    }
}

pub const fn exec_takes_leader_pid(caller: Pid, tgid: Pid) -> bool {
    caller != tgid
}

pub const fn signal_permitted(sender_tgid: Pid, target_tgid: Pid) -> bool {
    target_tgid != INIT_PID || sender_tgid == INIT_PID
}

pub fn pick_signal_thread<I: IntoIterator<Item = Member>>(
    members: I,
    tgid: Pid,
    signal: Signal,
) -> Option<Pid> {
    let mut leader_open = None;
    let mut any_open = None;
    let mut leader_alive = None;
    let mut any_alive = None;
    let mut leader_any = None;
    for member in members {
        if member.tgid != tgid {
            continue;
        }
        if member.is_leader() {
            leader_any = Some(member.tid);
        }
        if !member.alive() {
            continue;
        }
        let open = signal.is_uncatchable() || !member.blocked.contains(signal);
        if member.is_leader() {
            leader_alive = Some(member.tid);
            if open {
                leader_open = Some(member.tid);
            }
        }
        if any_alive.is_none() {
            any_alive = Some(member.tid);
        }
        if open && any_open.is_none() {
            any_open = Some(member.tid);
        }
    }
    leader_open
        .or(any_open)
        .or(leader_alive)
        .or(any_alive)
        .or(leader_any)
}
