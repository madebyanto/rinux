use super::context::{self, Context, KERNEL_STACK_SIZE};
use super::cred::{Credentials, DEFAULT_UMASK};
use super::pid::Pid;
use super::signal::{
    default_action, signal_wait_status, DefaultAction, SigAction, SigSet, Siginfo, Signal,
    CLD_DUMPED, CLD_EXITED, CLD_KILLED, NSIG,
};
use super::thread::{self, ChildIdentity, Resources, SharedActions, SharedFiles, SigActions};
use super::wait::WaitTarget;
use crate::arch::x86_64::syscall::SyscallFrame;
use crate::fs::fd::FdTable;
use crate::mm::address_space::AddressSpace;
use crate::mm::user_memory::{SharedMemory, UserMemory};
use crate::mm::vma::VmMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub type TaskEntry = extern "C" fn() -> !;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Ready,
    Running,
    #[allow(dead_code)]
    Blocked,
    Zombie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessError {
    OutOfMemory,
}

/// A blocking syscall that a signal interrupted.
///
/// Recorded by the syscall layer as it returns `EINTR` and consumed by the
/// next delivery attempt. If the handler was installed with `SA_RESTART` and
/// the call is restartable, delivery rewinds the saved instruction pointer so
/// `rt_sigreturn` re-executes the call after the handler returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptedSyscall {
    /// Original syscall number (the value of `rax` at entry).
    pub number: u64,
    pub restartable: bool,
}

/// Per-process signal state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalState {
    pub pending: SigSet,
    /// `siginfo_t` captured when each signal was queued. Standard signals are
    /// not queued more than once, so one slot per signal is enough; stale
    /// entries are harmless because `pending` decides what is deliverable.
    pub pending_info: [Siginfo; NSIG],
    pub blocked: SigSet,
    /// Handler nesting, incremented on delivery and decremented by
    /// `rt_sigreturn`.
    pub depth: u8,
    #[allow(dead_code)] // written by the blocking layer, informational only
    pub interrupted: bool,
    /// The blocking syscall that returned `EINTR`, if any. Cleared when the
    /// next delivery attempt runs, so a stale record can never restart a
    /// later, unrelated syscall.
    pub interrupted_syscall: Option<InterruptedSyscall>,
    /// Original signal mask saved by ppoll/pselect6 before installing the
    /// temporary mask.  When `plan_delivery` delivers a handler it moves this
    /// into the frame so `rt_sigreturn` restores the right mask; on the
    /// non-signal path the syscall restores it directly and clears this field.
    pub saved_sigmask: Option<SigSet>,
}

impl SignalState {
    pub const fn new() -> Self {
        Self {
            pending: SigSet::EMPTY,
            pending_info: [Siginfo::EMPTY; NSIG],
            blocked: SigSet::EMPTY,
            depth: 0,
            interrupted: false,
            interrupted_syscall: None,
            saved_sigmask: None,
        }
    }

    pub fn forked(parent: &Self) -> Self {
        Self {
            pending: SigSet::EMPTY,
            pending_info: [Siginfo::EMPTY; NSIG],
            blocked: parent.blocked,
            depth: 0,
            interrupted: false,
            interrupted_syscall: None,
            saved_sigmask: None,
        }
    }

    pub fn is_blocked(&self, signal: Signal) -> bool {
        self.blocked.contains(signal)
    }

    /// Whether a pending `signal` has work to do under the current mask and
    /// disposition.
    ///
    /// `SIGKILL`/`SIGSTOP` always do. Used by `send_signal` to decide whether
    /// an incoming signal must wake a task blocked in a syscall.
    pub fn needs_delivery(&self, signal: Signal, actions: &SigActions) -> bool {
        if signal.is_uncatchable() {
            return true;
        }
        if self.is_blocked(signal) {
            return false;
        }
        let action = actions[signal.index()];
        !(action.is_ignored()
            || (action.is_default()
                && matches!(
                    default_action(signal),
                    DefaultAction::Ignore | DefaultAction::Stop
                )))
    }
}

impl Default for SignalState {
    fn default() -> Self {
        Self::new()
    }
}

/// How a process left the CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(i32),
    /// Produced by the delivery path for an uncaught fatal signal.
    Signaled(Signal),
}

impl ExitStatus {
    /// Encodes the status word `waitpid(2)` writes.
    ///
    /// Signal deaths use the POSIX low byte: `WTERMSIG` is `status & 0x7f` and
    /// `WCOREDUMP` is bit 7.
    pub const fn wait_status(self) -> i32 {
        match self {
            Self::Exited(code) => (code & 0xFF) << 8,
            Self::Signaled(signal) => signal_wait_status(signal),
        }
    }

    /// `SIGCHLD` payload for the parent of `pid`.
    ///
    /// `si_code` distinguishes a normal exit from a signal death and sets
    /// `CLD_DUMPED` when the default action produces a core dump.
    pub const fn child_info(self, pid: Pid) -> Siginfo {
        match self {
            Self::Exited(code) => Siginfo::child(pid, CLD_EXITED, code),
            Self::Signaled(signal) => {
                let code = if matches!(default_action(signal), DefaultAction::TerminateCore) {
                    CLD_DUMPED
                } else {
                    CLD_KILLED
                };
                Siginfo::child(pid, code, signal.number() as i32)
            }
        }
    }
}

pub struct Process {
    pub pid: Pid,
    pub tgid: Pid,
    pub fs_base: u64,
    pub state: ProcessState,
    #[allow(dead_code)]
    pub kernel_stack: Vec<u8>,
    pub kernel_stack_top: u64,
    pub context: Context,
    pub memory: Option<Arc<SharedMemory>>,
    pub files: Option<SharedFiles>,
    pub actions: SharedActions,
    pub signals: SignalState,
    pub parent: Option<Pid>,
    pub pgid: Pid,
    pub sid: Pid,
    pub waiting_for: Option<WaitTarget>,
    pub exit_status: Option<ExitStatus>,
    pub wake_at: Option<u64>,
    pub name: [u8; 16],
    pub cred: Credentials,
    pub umask: u16,
    pub exit_signal: Option<Signal>,
    pub clear_child_tid: Option<u64>,
    pub set_child_tid: Option<u64>,
    pub group_exit: Option<ExitStatus>,
}

pub struct ChildSpec {
    pub identity: ChildIdentity,
    pub fs_base: u64,
    pub signals: SignalState,
    pub name: [u8; 16],
    pub cred: Credentials,
    pub umask: u16,
    pub user_rsp: Option<u64>,
    pub clear_child_tid: Option<u64>,
    pub set_child_tid: Option<u64>,
}

impl Process {
    fn allocate_stack() -> Result<(Vec<u8>, u64), ProcessError> {
        let mut kernel_stack = Vec::new();
        kernel_stack
            .try_reserve_exact(KERNEL_STACK_SIZE)
            .map_err(|_| ProcessError::OutOfMemory)?;
        kernel_stack.resize(KERNEL_STACK_SIZE, 0);
        let top = ((kernel_stack.as_ptr() as usize + kernel_stack.len()) & !0xF) as u64;
        Ok((kernel_stack, top))
    }

    pub fn new(pid: Pid, entry: TaskEntry) -> Result<Self, ProcessError> {
        let address_space = AddressSpace::new().map_err(|_| ProcessError::OutOfMemory)?;
        let (mut kernel_stack, kernel_stack_top) = Self::allocate_stack()?;
        let context = context::prepare_stack(&mut kernel_stack, entry);
        let memory = UserMemory::new(address_space, VmMap::new(), 0, 0);
        Ok(Self {
            pid,
            tgid: pid,
            fs_base: 0,
            state: ProcessState::Ready,
            kernel_stack,
            kernel_stack_top,
            context,
            memory: Some(Arc::new(SharedMemory::new(memory))),
            files: Some(thread::new_files(FdTable::new())),
            actions: thread::new_actions([SigAction::DEFAULT; NSIG]),
            signals: SignalState::new(),
            parent: None,
            pgid: pid,
            sid: pid,
            waiting_for: None,
            exit_status: None,
            wake_at: None,
            name: [0u8; 16],
            cred: Credentials::root(),
            umask: DEFAULT_UMASK,
            exit_signal: Some(Signal::CHLD),
            clear_child_tid: None,
            set_child_tid: None,
            group_exit: None,
        })
    }

    pub fn new_child(
        spec: ChildSpec,
        resources: Resources,
        frame: &SyscallFrame,
    ) -> Result<Self, ProcessError> {
        let (mut kernel_stack, kernel_stack_top) = Self::allocate_stack()?;
        let context = context::prepare_fork_stack(&mut kernel_stack, frame, spec.user_rsp);
        let identity = spec.identity;
        Ok(Self {
            pid: identity.tid,
            tgid: identity.tgid,
            fs_base: spec.fs_base,
            state: ProcessState::Ready,
            kernel_stack,
            kernel_stack_top,
            context,
            memory: Some(resources.memory),
            files: Some(resources.files),
            actions: resources.actions,
            signals: spec.signals,
            parent: identity.parent,
            pgid: identity.pgid,
            sid: identity.sid,
            waiting_for: None,
            exit_status: None,
            wake_at: None,
            name: spec.name,
            cred: spec.cred,
            umask: spec.umask,
            exit_signal: identity.exit_signal,
            clear_child_tid: spec.clear_child_tid,
            set_child_tid: spec.set_child_tid,
            group_exit: None,
        })
    }
}
