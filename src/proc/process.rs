use super::context::{self, Context, KERNEL_STACK_SIZE};
use super::pid::Pid;
use super::signal::{
    default_action, signal_wait_status, DefaultAction, SigAction, SigSet, Siginfo, Signal,
    CLD_DUMPED, CLD_EXITED, CLD_KILLED, NSIG,
};
use super::wait::WaitTarget;
use crate::arch::x86_64::syscall::SyscallFrame;
use crate::fs::fd::FdTable;
use crate::mm::address_space::AddressSpace;
use crate::mm::paging;
use crate::mm::vma::{self, VmMap};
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
///
/// Rinux supports the standard signals only, so the state is one pending bit
/// and one captured `siginfo_t` per signal, plus one disposition per signal.
/// `interrupted` records that a blocking syscall was woken by a signal, so the
/// syscall layer can turn that wakeup into `EINTR`; `interrupted_syscall`
/// remembers the call itself so `SA_RESTART` can re-execute it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalState {
    pub pending: SigSet,
    /// `siginfo_t` captured when each signal was queued. Standard signals are
    /// not queued more than once, so one slot per signal is enough; stale
    /// entries are harmless because `pending` decides what is deliverable.
    pub pending_info: [Siginfo; NSIG],
    pub blocked: SigSet,
    pub actions: [SigAction; NSIG],
    /// Handler nesting, incremented on delivery and decremented by
    /// `rt_sigreturn`.
    pub depth: u8,
    #[allow(dead_code)] // written by the blocking layer, informational only
    pub interrupted: bool,
    /// The blocking syscall that returned `EINTR`, if any. Cleared when the
    /// next delivery attempt runs, so a stale record can never restart a
    /// later, unrelated syscall.
    pub interrupted_syscall: Option<InterruptedSyscall>,
}

impl SignalState {
    pub const fn new() -> Self {
        Self {
            pending: SigSet::EMPTY,
            pending_info: [Siginfo::EMPTY; NSIG],
            blocked: SigSet::EMPTY,
            actions: [SigAction::DEFAULT; NSIG],
            depth: 0,
            interrupted: false,
            interrupted_syscall: None,
        }
    }

    /// State inherited at `fork`: dispositions and the blocked mask survive,
    /// while pending signals, handler nesting and interruption do not.
    pub fn forked(parent: &Self) -> Self {
        Self {
            pending: SigSet::EMPTY,
            pending_info: [Siginfo::EMPTY; NSIG],
            blocked: parent.blocked,
            actions: parent.actions,
            depth: 0,
            interrupted: false,
            interrupted_syscall: None,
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
    pub fn needs_delivery(&self, signal: Signal) -> bool {
        if signal.is_uncatchable() {
            return true;
        }
        if self.is_blocked(signal) {
            return false;
        }
        let action = self.actions[signal.index()];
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
    pub state: ProcessState,
    #[allow(dead_code)]
    pub kernel_stack: Vec<u8>,
    pub kernel_stack_top: u64,
    pub context: Context,
    pub address_space: AddressSpace,
    /// User mappings tracked alongside the page tables.
    pub vma: VmMap,
    /// First byte of the `brk` heap; zero for a kernel thread.
    pub heap_start: usize,
    /// Current `brk` value, byte exact as requested by user space.
    pub heap_break: usize,
    pub fds: FdTable,
    pub signals: SignalState,
    pub parent: Option<Pid>,
    pub waiting_for: Option<WaitTarget>,
    pub exit_status: Option<ExitStatus>,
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
        Ok(Self {
            pid,
            state: ProcessState::Ready,
            kernel_stack,
            kernel_stack_top,
            context,
            address_space,
            vma: VmMap::new(),
            heap_start: 0,
            heap_break: 0,
            fds: FdTable::new(),
            signals: SignalState::new(),
            parent: None,
            waiting_for: None,
            exit_status: None,
        })
    }

    pub fn new_fork(
        pid: Pid,
        parent: Pid,
        address_space: AddressSpace,
        vma: VmMap,
        heap_start: usize,
        heap_break: usize,
        fds: FdTable,
        signals: SignalState,
        frame: &SyscallFrame,
    ) -> Result<Self, ProcessError> {
        let (mut kernel_stack, kernel_stack_top) = Self::allocate_stack()?;
        let context = context::prepare_fork_stack(&mut kernel_stack, frame);
        Ok(Self {
            pid,
            state: ProcessState::Ready,
            kernel_stack,
            kernel_stack_top,
            context,
            address_space,
            vma,
            heap_start,
            heap_break,
            fds,
            signals,
            parent: Some(parent),
            waiting_for: None,
            exit_status: None,
        })
    }

    /// Moves the program break, returning the value in force afterwards.
    ///
    /// This follows Linux: `brk(0)`, a request below [`Self::heap_start`], or a
    /// request that would collide with another mapping is not an error, it
    /// simply returns the current break unchanged. Growth maps fresh
    /// zero-filled pages; shrinking unmaps the pages the break no longer
    /// covers before the map is updated.
    pub fn brk(&mut self, requested: usize) -> usize {
        let current = self.heap_break;
        if self.heap_start == 0
            || requested == 0
            || requested < self.heap_start
            || requested == current
        {
            return current;
        }
        let plan = match self
            .vma
            .plan_heap_resize(self.heap_start, current, requested)
        {
            Ok(plan) => plan,
            Err(_) => return current,
        };
        if let Some((start, end)) = plan.grow() {
            if !self.map_heap_pages(start, end) {
                return current;
            }
        } else if let Some((start, end)) = plan.shrink() {
            self.unmap_heap_pages(start, end);
        }
        if self.vma.commit_heap_resize(&plan).is_err() {
            // A plan produced by the map itself cannot normally fail here. If
            // it does, undo the page tables so the break keeps describing
            // exactly what is mapped.
            if let Some((start, end)) = plan.grow() {
                self.unmap_heap_pages(start, end);
            }
            return current;
        }
        self.heap_break = requested;
        requested
    }

    fn map_heap_pages(&mut self, start: usize, end: usize) -> bool {
        let flags = paging::WRITABLE | paging::NO_EXECUTE;
        let mut page = start;
        while page < end {
            if self.address_space.map_zeroed_user(page, flags).is_err() {
                self.unmap_heap_pages(start, page);
                return false;
            }
            page += vma::PAGE_SIZE;
        }
        true
    }

    fn unmap_heap_pages(&mut self, start: usize, end: usize) {
        let mut page = start;
        while page < end {
            let _ = self.address_space.unmap_user(page);
            page += vma::PAGE_SIZE;
        }
    }
}
