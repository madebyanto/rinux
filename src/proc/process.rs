use super::context::{self, Context, KERNEL_STACK_SIZE};
use super::cred::{Credentials, DEFAULT_UMASK};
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
use crate::mm::uaccess;
use crate::mm::vma::{self, VmMap};
use alloc::vec::Vec;

pub type TaskEntry = extern "C" fn() -> !;

/// Failure of a user mapping request (`mmap`, `munmap`, `mprotect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// Bad length, protection, flags or address.
    Invalid,
    /// No free gap, or the page tables ran out of frames.
    NoMemory,
    /// The range touches the `rt_sigreturn` trampoline, the fixed stack or the
    /// live `brk` heap.
    Protected,
}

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
            actions: [SigAction::DEFAULT; NSIG],
            depth: 0,
            interrupted: false,
            interrupted_syscall: None,
            saved_sigmask: None,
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
    pub vma: VmMap,
    pub heap_start: usize,
    pub heap_break: usize,
    pub fds: FdTable,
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
            pgid: pid,
            sid: pid,
            waiting_for: None,
            exit_status: None,
            wake_at: None,
            name: [0u8; 16],
            cred: Credentials::root(),
            umask: DEFAULT_UMASK,
        })
    }

    pub fn new_fork(
        pid: Pid,
        parent: Pid,
        pgid: Pid,
        sid: Pid,
        address_space: AddressSpace,
        vma: VmMap,
        heap_start: usize,
        heap_break: usize,
        fds: FdTable,
        signals: SignalState,
        frame: &SyscallFrame,
        name: [u8; 16],
        cred: Credentials,
        umask: u16,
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
            pgid,
            sid,
            waiting_for: None,
            exit_status: None,
            wake_at: None,
            name,
            cred,
            umask,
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
            if !self.map_pages(start, end, vma::HEAP_PROT) {
                return current;
            }
        } else if let Some((start, end)) = plan.shrink() {
            self.unmap_pages(start, end);
        }
        if self.vma.commit_heap_resize(&plan).is_err() {
            // A plan produced by the map itself cannot normally fail here. If
            // it does, undo the page tables so the break keeps describing
            // exactly what is mapped.
            if let Some((start, end)) = plan.grow() {
                self.unmap_pages(start, end);
            }
            return current;
        }
        self.heap_break = requested;
        requested
    }

    /// Installs an anonymous user mapping and returns its base address.
    ///
    /// `address` is a hint unless `MAP_FIXED` is set, in which case the range
    /// is unmapped first and must be page aligned. Non-fixed requests search
    /// the arena top-down. Frames are only allocated for `MAP_POPULATE`;
    /// otherwise the first access is resolved by demand paging.
    pub fn mmap(
        &mut self,
        address: usize,
        length: usize,
        prot: u32,
        flags: u32,
    ) -> Result<usize, MapError> {
        if length == 0 || !vma::valid_prot(prot) {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let area_flags = vma::MAP_PRIVATE | vma::MAP_ANONYMOUS;

        if flags & vma::MAP_FIXED != 0 {
            if !uaccess::fixed_mapping_valid(address, length) {
                return Err(MapError::Invalid);
            }
            let end = address.checked_add(length).ok_or(MapError::Invalid)?;
            if self.intersects_heap(address, end) {
                return Err(MapError::Protected);
            }
            self.unmap_pages(address, end);
            self.vma
                .replace_range(address, end, prot, area_flags)
                .map_err(|_| MapError::Invalid)?;
            self.populate(address, end, prot, flags)?;
            return Ok(address);
        }

        let base = self
            .vma
            .place_mapping(address, length, uaccess::MMAP_TOP, uaccess::MMAP_BOTTOM)
            .ok_or(MapError::NoMemory)?;
        let end = base.checked_add(length).ok_or(MapError::NoMemory)?;
        self.vma
            .insert_range(base, end, prot, area_flags)
            .map_err(|_| MapError::NoMemory)?;
        self.populate(base, end, prot, flags)?;
        Ok(base)
    }

    /// Removes `[address, address + length)` from the address space.
    ///
    /// `address` must be page aligned; `length` is rounded up. Pages that were
    /// never faulted in are simply left absent.
    pub fn munmap(&mut self, address: usize, length: usize) -> Result<(), MapError> {
        if length == 0 || address % vma::PAGE_SIZE != 0 {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let end = address.checked_add(length).ok_or(MapError::Invalid)?;
        if end > uaccess::USER_TOP {
            return Err(MapError::Invalid);
        }
        if uaccess::overlaps_trampoline(address, end)
            || uaccess::overlaps_stack(address, end)
            || self.intersects_heap(address, end)
        {
            return Err(MapError::Protected);
        }
        self.unmap_pages(address, end);
        self.vma
            .remove_range(address, end)
            .map_err(|_| MapError::Invalid)?;
        Ok(())
    }

    /// Changes the protection of a fully mapped range.
    ///
    /// Present pages get their write/execute bits rewritten; `PROT_NONE`
    /// mappings are made absent so that reads fault too, exactly like Linux.
    pub fn mprotect(&mut self, address: usize, length: usize, prot: u32) -> Result<(), MapError> {
        if length == 0 || address % vma::PAGE_SIZE != 0 || !vma::valid_prot(prot) {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let end = address.checked_add(length).ok_or(MapError::Invalid)?;
        if end > uaccess::USER_TOP {
            return Err(MapError::Invalid);
        }
        if uaccess::overlaps_trampoline(address, end)
            || uaccess::overlaps_stack(address, end)
            || self.intersects_heap(address, end)
        {
            return Err(MapError::Protected);
        }
        self.vma
            .protect(address, end, prot)
            .map_err(|_| MapError::NoMemory)?;
        if prot == vma::PROT_NONE {
            self.unmap_pages(address, end);
        } else {
            let writable = prot & vma::PROT_WRITE != 0;
            let executable = prot & vma::PROT_EXEC != 0;
            let mut page = address;
            while page < end {
                self.address_space.protect_user(page, writable, executable);
                page += vma::PAGE_SIZE;
            }
        }
        Ok(())
    }

    /// Page-table flags for a VMA whose protection is `prot`.
    pub(crate) fn page_flags(prot: u32) -> u64 {
        let mut flags = paging::USER;
        if prot & vma::PROT_WRITE != 0 {
            flags |= paging::WRITABLE;
        }
        if prot & vma::PROT_EXEC == 0 {
            flags |= paging::NO_EXECUTE;
        }
        flags
    }

    /// Maps zero-filled pages for `[start, end)`.
    ///
    /// On failure the pages mapped so far are removed again, so the caller
    /// never has to roll back a partial range.
    fn map_pages(&mut self, start: usize, end: usize, prot: u32) -> bool {
        let flags = Self::page_flags(prot);
        let mut page = start;
        while page < end {
            if self.address_space.map_zeroed_user(page, flags).is_err() {
                self.unmap_pages(start, page);
                return false;
            }
            page += vma::PAGE_SIZE;
        }
        true
    }

    fn unmap_pages(&mut self, start: usize, end: usize) {
        let mut page = start;
        while page < end {
            let _ = self.address_space.unmap_user(page);
            page += vma::PAGE_SIZE;
        }
    }

    /// Eagerly maps `[start, end)` when `MAP_POPULATE` was requested.
    ///
    /// `PROT_NONE` mappings stay absent: x86 has no read-disable bit, so an
    /// inaccessible page is represented by a missing translation.
    fn populate(
        &mut self,
        start: usize,
        end: usize,
        prot: u32,
        flags: u32,
    ) -> Result<(), MapError> {
        if flags & vma::MAP_POPULATE == 0 || prot == vma::PROT_NONE {
            return Ok(());
        }
        if self.map_pages(start, end, prot) {
            return Ok(());
        }
        self.unmap_pages(start, end);
        let _ = self.vma.remove_range(start, end);
        Err(MapError::NoMemory)
    }

    /// The live heap range `[heap_start, align_up(heap_break))`, if any.
    fn heap_extent(&self) -> Option<(usize, usize)> {
        if self.heap_start == 0 || self.heap_break <= self.heap_start {
            return None;
        }
        let end = vma::page_align_up(self.heap_break)?;
        Some((self.heap_start, end))
    }

    fn intersects_heap(&self, start: usize, end: usize) -> bool {
        match self.heap_extent() {
            Some((heap_start, heap_end)) => start < heap_end && heap_start < end,
            None => false,
        }
    }
}
