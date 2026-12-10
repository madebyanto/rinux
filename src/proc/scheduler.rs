use super::context::{self, Context};
use super::cred::{self, CredError, Credentials, DEFAULT_UMASK};
use super::dispatch::{self, Slot};
use super::pid::{Pid, PidAllocator, INIT_PID};
use super::process::{
    ExitStatus, InterruptedSyscall, MapError, Process, ProcessState, SignalState, TaskEntry,
};
use super::queue::{ReadyQueue, MAX_PROCESSES};
use super::reap::ReapList;
use super::signal::{
    self, handler_mask, DefaultAction, SigAction, SigSet, Siginfo, Signal, SignalFrame, StackRange,
    MAX_SIGNAL_DEPTH, SIGNAL_FRAME_CONTEXT_OFFSET, SIGNAL_FRAME_INFO_OFFSET,
};
use super::wait::WaitTarget;
use super::wait_queue::{PidQueue, QueueError};
use crate::arch::x86_64::cpu;
use crate::arch::x86_64::frame::UserContext;
use crate::arch::x86_64::gdt;
use crate::arch::x86_64::syscall::SyscallFrame;
use crate::drivers::tty::{TtySignal, TtyState};
use crate::fs::fd::{DupOutcome, FdEntry, FdError, FdFlags, FdTable, FileDescription};
use crate::fs::pipe::PipeDirection;
use crate::mm::address_space::AddressSpace;
use crate::mm::vma::{self, FaultKind, VmAccess, VmMap};
use crate::mm::{paging, uaccess};
use crate::sync::SpinLock;
use alloc::sync::Arc;

pub const TIMESLICE_TICKS: u32 = 10;
pub const TIMESLICE_MS: u64 = 100;

/// `rt_sigprocmask` operations, using the Linux values.
pub const SIG_BLOCK: u64 = 0;
pub const SIG_UNBLOCK: u64 = 1;
pub const SIG_SETMASK: u64 = 2;

/// Fixed number of pipes that can have tasks blocked on them at once.
pub const MAX_PIPES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerError {
    AlreadyInitialized,
    NotInitialized,
    NoCurrentProcess,
    KeyboardQueueFull,
    PipeTableFull,
    InvalidPipe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnError {
    NotInitialized,
    NoFreeSlot,
    PidExhausted,
    OutOfMemory,
    QueueFull,
    InitNotFirst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForkError {
    NoCurrent,
    NoFreeSlot,
    PidExhausted,
    OutOfMemory,
    QueueFull,
}

/// Failures of the signal entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalError {
    NotInitialized,
    NoCurrentProcess,
    NoSuchProcess,
    /// Signals to PID 1 are reserved to PID 1 itself.
    PermissionDenied,
    /// `SIGKILL`/`SIGSTOP` cannot be caught or queried.
    Uncatchable,
    /// Unknown `sa_flags` bits.
    UnsupportedFlags,
    /// A handler or restorer outside the user program window.
    InvalidHandler,
    /// Unknown `rt_sigprocmask` operation.
    InvalidHow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitResult {
    Reaped(Pid, ExitStatus),
    Block,
    NoChild,
}

/// Wait queues for one pipe id.
///
/// Queues live in the scheduler so that registering a waiter and marking the
/// task blocked happen under a single lock. A pipe reserves an id for its whole
/// lifetime and releases it when the last endpoint is dropped.
struct PipeWaiters {
    used: bool,
    readers: PidQueue,
    writers: PidQueue,
}

impl PipeWaiters {
    const fn new() -> Self {
        Self {
            used: false,
            readers: PidQueue::new(),
            writers: PidQueue::new(),
        }
    }
}

struct Scheduler {
    processes: [Option<Process>; MAX_PROCESSES],
    ready: ReadyQueue,
    current: Option<Pid>,
    idle_context: Context,
    idle_stack_top: u64,
    pids: PidAllocator,
    reap: ReapList,
    keyboard_waiters: PidQueue,
    pipe_waiters: [PipeWaiters; MAX_PIPES],
    ticks_remaining: u32,
    timeslice_ticks: u32,
    ticks: u64,
    foreground_pgid: Pid,
}

static SCHEDULER: SpinLock<Option<Scheduler>> = SpinLock::new(None);

pub static TTY: SpinLock<TtyState> = SpinLock::new(TtyState::new());

impl Scheduler {
    fn new(timeslice_ticks: u32) -> Self {
        Self {
            processes: core::array::from_fn(|_| None),
            ready: ReadyQueue::new(),
            current: None,
            idle_context: Context::default(),
            idle_stack_top: gdt::boot_stack_top(),
            pids: PidAllocator::new(),
            reap: ReapList::new(),
            keyboard_waiters: PidQueue::new(),
            pipe_waiters: core::array::from_fn(|_| PipeWaiters::new()),
            ticks_remaining: timeslice_ticks,
            timeslice_ticks,
            ticks: 0,
            foreground_pgid: INIT_PID,
        }
    }

    fn process_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.processes
            .iter_mut()
            .flatten()
            .find(|process| process.pid == pid)
    }

    fn allocate_pipe_id(&mut self) -> Option<usize> {
        for (id, slot) in self.pipe_waiters.iter_mut().enumerate() {
            if !slot.used {
                *slot = PipeWaiters::new();
                slot.used = true;
                return Some(id);
            }
        }
        None
    }

    fn release_pipe_id(&mut self, id: usize) {
        if let Some(slot) = self.pipe_waiters.get_mut(id) {
            *slot = PipeWaiters::new();
        }
    }

    fn register_pipe_waiter(&mut self, id: usize, direction: PipeDirection, pid: Pid) -> bool {
        let Some(slot) = self.pipe_waiters.get_mut(id) else {
            return false;
        };
        let queue = match direction {
            PipeDirection::Read => &mut slot.readers,
            PipeDirection::Write => &mut slot.writers,
        };
        queue.push(pid).is_ok()
    }

    fn has_zombie_child(&self, parent: Pid, target: WaitTarget) -> bool {
        self.processes.iter().flatten().any(|process| {
            process.parent == Some(parent)
                && target.matches(process.pid)
                && process.state == ProcessState::Zombie
        })
    }

    /// The next pending signal that should interrupt a blocking syscall.
    ///
    /// Blocked signals are skipped, and so are ignored ones: `SIG_IGN` and
    /// default-ignored signals such as `SIGCHLD` must not break a read or a
    /// `waitpid`. `next_interrupting` is non-mutating, so the pending set is
    /// left for the delivery path to prune.
    fn interrupting_signal(&self, pid: Pid) -> Option<Signal> {
        let process = self.process(pid)?;
        signal::next_interrupting(
            process.signals.pending,
            process.signals.blocked,
            &process.signals.actions,
        )
    }

    fn process(&self, pid: Pid) -> Option<&Process> {
        self.processes
            .iter()
            .flatten()
            .find(|process| process.pid == pid)
    }

    /// Rinux has no credentials yet, so every process shares one identity.
    /// PID 1 is the exception: it must survive to reap orphans, so only init
    /// may signal itself.
    fn can_signal(&self, sender: Pid, target: Pid) -> Result<(), SignalError> {
        if self.process(target).is_none() {
            return Err(SignalError::NoSuchProcess);
        }
        if target == INIT_PID && sender != INIT_PID {
            return Err(SignalError::PermissionDenied);
        }
        Ok(())
    }

    fn queue_signal(
        &mut self,
        target: Pid,
        signal: Signal,
        info: Siginfo,
    ) -> Result<(), SignalError> {
        let process = self
            .process_mut(target)
            .ok_or(SignalError::NoSuchProcess)?;
        process.signals.pending.insert(signal);
        process.signals.pending_info[signal.index()] = info;
        let wake =
            process.state == ProcessState::Blocked && process.signals.needs_delivery(signal);
        if wake {
            self.wake_for_signal(target);
        }
        Ok(())
    }

    /// Moves a blocked task back to the ready queue after a signal arrived.
    ///
    /// The task may be registered in any wait queue (keyboard, either pipe
    /// side). Every registration is removed so a later wakeup cannot resurrect
    /// a stale entry, and `waiting_for` is cleared for the same reason.
    fn wake_for_signal(&mut self, pid: Pid) {
        let blocked = self
            .process_mut(pid)
            .map(|process| process.state == ProcessState::Blocked)
            .unwrap_or(false);
        if !blocked {
            return;
        }
        let _ = self.ready.remove(pid);
        let _ = self.keyboard_waiters.remove(pid);
        for waiters in self.pipe_waiters.iter_mut() {
            let _ = waiters.readers.remove(pid);
            let _ = waiters.writers.remove(pid);
        }
        if let Some(process) = self.process_mut(pid) {
            process.state = ProcessState::Ready;
            process.waiting_for = None;
            process.wake_at = None;
            process.signals.interrupted = true;
        }
        let _ = self.ready.push(pid);
    }
}

pub fn init() -> Result<(), SchedulerError> {
    let result = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        if guard.is_some() {
            return Err(SchedulerError::AlreadyInitialized);
        }
        *guard = Some(Scheduler::new(TIMESLICE_TICKS));
        Ok(())
    });
    if result.is_ok() {
        crate::fs::pipe::set_hooks(pipe_wake_hook, pipe_release_hook);
    }
    result
}

fn pipe_wake_hook(id: usize, direction: PipeDirection) {
    wake_pipe(id, direction);
}

fn pipe_release_hook(id: usize) {
    release_pipe(id);
}

/// Reserves a pipe id for `fs::pipe::create`.
pub fn allocate_pipe() -> Result<usize, SchedulerError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SchedulerError::NotInitialized)?;
        scheduler
            .allocate_pipe_id()
            .ok_or(SchedulerError::PipeTableFull)
    })
}

/// Releases a pipe id once its last endpoint has been dropped.
pub fn release_pipe(id: usize) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        if let Some(scheduler) = guard.as_mut() {
            scheduler.release_pipe_id(id);
        }
    });
}

/// Blocks the current task until `ready` observes that the pipe made progress.
///
/// The predicate runs under the scheduler lock while interrupts are disabled,
/// so a wakeup racing with registration is impossible: the writer either runs
/// after registration (and finds the waiter) or before it (and the predicate
/// already observes the new data). The pipe lock is only taken inside
/// `ready`, giving the lock order scheduler -> pipe.
pub fn block_on_pipe<F>(
    id: usize,
    direction: PipeDirection,
    ready: F,
) -> Result<(), SchedulerError>
where
    F: FnOnce() -> bool,
{
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let wait = {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            cpu::restore_rflags(flags);
            return Err(SchedulerError::NotInitialized);
        };
        let Some(pid) = scheduler.current else {
            cpu::restore_rflags(flags);
            return Err(SchedulerError::NoCurrentProcess);
        };
        if ready() {
            false
        } else if scheduler.interrupting_signal(pid).is_some() {
            // A signal is already pending: return without sleeping so the
            // caller retries the I/O and then reports `EINTR`. This also
            // closes the race between the caller's check and registration.
            false
        } else {
            if !scheduler.register_pipe_waiter(id, direction, pid) {
                cpu::restore_rflags(flags);
                return Err(SchedulerError::InvalidPipe);
            }
            if let Some(process) = scheduler.process_mut(pid) {
                process.state = ProcessState::Blocked;
            }
            true
        }
    };
    if wait {
        schedule();
    }
    cpu::restore_rflags(flags);
    Ok(())
}

/// Readies every task blocked on one side of a pipe.
pub fn wake_pipe(id: usize, direction: PipeDirection) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let Some(slot) = scheduler.pipe_waiters.get_mut(id) else {
            return;
        };
        let queue = match direction {
            PipeDirection::Read => &mut slot.readers,
            PipeDirection::Write => &mut slot.writers,
        };
        let mut woken = [None; MAX_PROCESSES];
        let mut count = 0;
        while let Some(pid) = queue.pop() {
            if count < MAX_PROCESSES {
                woken[count] = Some(pid);
                count += 1;
            }
        }
        for pid in woken.iter().take(count).flatten() {
            if let Some(process) = scheduler.process_mut(*pid) {
                if process.state == ProcessState::Blocked {
                    process.state = ProcessState::Ready;
                    let _ = scheduler.ready.push(*pid);
                }
            }
        }
    });
}

pub fn spawn(entry: TaskEntry) -> Result<Pid, SpawnError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SpawnError::NotInitialized)?;
        let slot = scheduler
            .processes
            .iter()
            .position(|process| process.is_none())
            .ok_or(SpawnError::NoFreeSlot)?;
        let pid = scheduler
            .pids
            .allocate()
            .map_err(|_| SpawnError::PidExhausted)?;
        let process = Process::new(pid, entry).map_err(|_| SpawnError::OutOfMemory)?;
        scheduler.processes[slot] = Some(process);
        if scheduler.ready.push(pid).is_err() {
            scheduler.processes[slot] = None;
            return Err(SpawnError::QueueFull);
        }
        Ok(pid)
    })
}

/// Spawns the first kernel thread and guarantees it owns PID 1.
pub fn spawn_init(entry: TaskEntry) -> Result<Pid, SpawnError> {
    let pid = spawn(entry)?;
    if pid != INIT_PID {
        return Err(SpawnError::InitNotFirst);
    }
    Ok(pid)
}

pub fn fork_current(frame: &SyscallFrame) -> Result<Pid, ForkError> {
    // Mirror the parent's open inodes for the child before it can be scheduled.
    // The VFS lock must not be taken while holding the scheduler lock.
    let inherited = current_file_nodes()?;
    for node in &inherited {
        let _ = crate::fs::retain_node(*node);
    }
    let mut discarded: Option<Process> = None;
    let result = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(ForkError::NoCurrent)?;
        let parent_pid = scheduler.current.ok_or(ForkError::NoCurrent)?;
        let (
            address_space,
            vma,
            heap_start,
            heap_break,
            fds,
            signals,
            pgid,
            sid,
            parent_name,
            cred,
            umask,
        ) = {
            let parent = scheduler
                .process_mut(parent_pid)
                .ok_or(ForkError::NoCurrent)?;
            let address_space = parent
                .address_space
                .clone_user()
                .map_err(|_| ForkError::OutOfMemory)?;
            (
                address_space,
                parent.vma.clone(),
                parent.heap_start,
                parent.heap_break,
                parent.fds.clone(),
                SignalState::forked(&parent.signals),
                parent.pgid,
                parent.sid,
                parent.name,
                parent.cred,
                parent.umask,
            )
        };
        let slot = scheduler
            .processes
            .iter()
            .position(|process| process.is_none())
            .ok_or(ForkError::NoFreeSlot)?;
        let pid = match scheduler.pids.allocate() {
            Ok(pid) => pid,
            Err(_) => {
                return Err(ForkError::PidExhausted);
            }
        };
        let process = Process::new_fork(
            pid,
            parent_pid,
            pgid,
            sid,
            address_space,
            vma,
            heap_start,
            heap_break,
            fds,
            signals,
            frame,
            parent_name,
            cred,
            umask,
        )
        .map_err(|_| ForkError::OutOfMemory)?;
        scheduler.processes[slot] = Some(process);
        if scheduler.ready.push(pid).is_err() {
            // The child inherited pipe endpoints; detach and drop it outside
            // the scheduler lock.
            discarded = scheduler.processes[slot].take();
            return Err(ForkError::QueueFull);
        }
        Ok(pid)
    });
    drop(discarded);
    if result.is_err() {
        // The child never came to life; drop the references taken for it.
        for node in inherited {
            let _ = crate::fs::close_node(node);
        }
    }
    result
}

/// Attempts to resolve a COW write fault for the running process.
///
/// Called from the page-fault entry path; the scheduler lock also protects the
/// current address space from being torn down while the leaf is rewritten.
pub fn resolve_cow_fault(virt_addr: usize) -> bool {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return false;
        };
        let Some(pid) = scheduler.current else {
            return false;
        };
        match scheduler.process_mut(pid) {
            Some(process) if process.address_space.root() == paging::active_root() => {
                process.address_space.handle_cow_fault(virt_addr).is_ok()
            }
            _ => false,
        }
    })
}

/// Attempts to resolve a not-present user fault by demand paging.
///
/// The address must fall inside a VMA that grants `access`; a fresh zeroed
/// frame is then mapped with that VMA's protection. Returns `false` for
/// unmapped addresses and for protection violations, leaving them to the
/// signal path.
pub fn resolve_demand_fault(virt_addr: usize, access: VmAccess) -> bool {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return false;
        };
        let Some(pid) = scheduler.current else {
            return false;
        };
        let Some(process) = scheduler.process_mut(pid) else {
            return false;
        };
        if process.address_space.root() != paging::active_root() {
            return false;
        }
        if process.vma.fault_kind(virt_addr, access) != FaultKind::Demand {
            return false;
        }
        let Some(area) = process.vma.find(virt_addr) else {
            return false;
        };
        let page = vma::page_align_down(virt_addr);
        process
            .address_space
            .map_zeroed_user(page, Process::page_flags(area.prot))
            .is_ok()
    })
}

/// Classifies an unresolved user page fault against the current VMA map.
///
/// `None` means there is no current process (the caller then keeps the CPU's
/// own present bit). Used to distinguish `SEGV_MAPERR` from `SEGV_ACCERR`.
pub fn classify_page_fault(address: usize, access: VmAccess) -> Option<FaultKind> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        let pid = scheduler.current?;
        let process = scheduler
            .processes
            .iter()
            .flatten()
            .find(|process| process.pid == pid)?;
        Some(process.vma.fault_kind(address, access))
    })
}

/// Queues `signal` for `target`, waking it when the signal needs service.
pub fn send_signal(target: Pid, signal: Signal) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let sender = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        scheduler.can_signal(sender, target)?;
        scheduler.queue_signal(target, signal, Siginfo::user(signal))
    })
}

/// Queues a kernel-generated signal for the running process.
///
/// Hardware exceptions use this from the IDT path, where the "sender" is the
/// kernel itself and the current task may not be able to signal itself through
/// the usual permission checks. The signal is dequeued by
/// [`deliver_pending_signals`] on the way back to ring 3.
pub fn raise_current_signal(signal: Signal, info: Siginfo) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        scheduler.queue_signal(pid, signal, info)
    })
}

/// The next pending signal that would interrupt a blocking syscall, if any.
///
/// Excludes blocked signals, `SIG_IGN` and default-ignored signals, so a
/// default-ignored `SIGCHLD` does not spuriously break a blocking `read`.
pub fn pending_interrupting() -> Option<Signal> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut()?;
        let pid = scheduler.current?;
        scheduler.interrupting_signal(pid)
    })
}

/// Records the syscall a blocking loop is about to abandon with `EINTR`.
///
/// `restartable` marks calls that `SA_RESTART` may transparently re-execute
/// (reads, writes and `waitpid`). The record is consumed by the next delivery
/// attempt, where it rewinds the saved context if the handler asked to restart.
pub fn note_interrupted_syscall(number: u64, restartable: bool) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let Some(pid) = scheduler.current else {
            return;
        };
        if let Some(process) = scheduler.process_mut(pid) {
            process.signals.interrupted = true;
            process.signals.interrupted_syscall = Some(InterruptedSyscall {
                number,
                restartable,
            });
        }
    });
}

/// Broadcast form of [`send_signal`], used by `kill(-1, sig)`.
///
/// PID 1 and the caller are skipped; a `None` signal performs the existence
/// check without queueing anything.
pub fn send_signal_all(signal: Option<Signal>) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let sender = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        let mut targets = [None; MAX_PROCESSES];
        let mut count = 0;
        for process in scheduler.processes.iter().flatten() {
            if process.pid == sender || process.pid == INIT_PID {
                continue;
            }
            if count == MAX_PROCESSES {
                break;
            }
            targets[count] = Some(process.pid);
            count += 1;
        }
        if let Some(signal) = signal {
            for target in targets.iter().take(count).flatten() {
                if scheduler.can_signal(sender, *target).is_ok() {
                    let _ = scheduler.queue_signal(*target, signal, Siginfo::user(signal));
                }
            }
        }
        Ok(())
    })
}

pub fn send_signal_to_pgid(pgid: Pid, signal: Signal) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let mut targets = [None; MAX_PROCESSES];
        let mut count = 0;
        for process in scheduler.processes.iter().flatten() {
            if process.pgid == pgid && process.pid != INIT_PID && count < MAX_PROCESSES {
                targets[count] = Some(process.pid);
                count += 1;
            }
        }
        for target in targets.iter().take(count).flatten() {
            let _ = scheduler.queue_signal(*target, signal, Siginfo::user(signal));
        }
    });
}

pub fn get_foreground_pgid() -> Pid {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        guard
            .as_ref()
            .map(|s| s.foreground_pgid)
            .unwrap_or(INIT_PID)
    })
}

pub fn set_foreground_pgid(pgid: Pid) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        if let Some(scheduler) = guard.as_mut() {
            scheduler.foreground_pgid = pgid;
        }
    });
}

pub fn current_pgid() -> Option<Pid> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        let pid = scheduler.current?;
        scheduler.process(pid).map(|p| p.pgid)
    })
}

pub fn current_sid() -> Option<Pid> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        let pid = scheduler.current?;
        scheduler.process(pid).map(|p| p.sid)
    })
}

pub fn set_current_pgid(pgid: Pid) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        process.pgid = pgid;
        Ok(())
    })
}

pub fn set_current_sid() -> Result<Pid, SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        process.pgid = pid;
        process.sid = pid;
        Ok(pid)
    })
}

pub fn get_pgid(target: Pid) -> Option<Pid> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        scheduler.process(target).map(|p| p.pgid)
    })
}

pub fn get_sid(target: Pid) -> Option<Pid> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        scheduler.process(target).map(|p| p.sid)
    })
}

pub fn set_pgid(target: Pid, pgid: Pid) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let process = scheduler
            .process_mut(target)
            .ok_or(SignalError::NoSuchProcess)?;
        process.pgid = pgid;
        Ok(())
    })
}

pub fn current_cred() -> Option<Credentials> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        let pid = scheduler.current?;
        scheduler.process(pid).map(|p| p.cred)
    })
}

fn with_current_cred<F, R>(f: F) -> Result<R, SignalError>
where
    F: FnOnce(&mut Credentials) -> Result<R, CredError>,
{
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        f(&mut process.cred).map_err(|CredError::PermissionDenied| SignalError::PermissionDenied)
    })
}

pub fn current_setuid(new_uid: u32) -> Result<(), SignalError> {
    with_current_cred(|cred| cred.setuid(new_uid))
}

pub fn current_setgid(new_gid: u32) -> Result<(), SignalError> {
    with_current_cred(|cred| cred.setgid(new_gid))
}

pub fn current_setreuid(ruid: i64, euid: i64) -> Result<(), SignalError> {
    with_current_cred(|cred| cred.setreuid(ruid, euid))
}

pub fn current_setregid(rgid: i64, egid: i64) -> Result<(), SignalError> {
    with_current_cred(|cred| cred.setregid(rgid, egid))
}

pub fn current_umask(new_mask: Option<u16>) -> u16 {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return DEFAULT_UMASK;
        };
        let Some(pid) = scheduler.current else {
            return DEFAULT_UMASK;
        };
        let Some(process) = scheduler.process_mut(pid) else {
            return DEFAULT_UMASK;
        };
        let old = process.umask;
        if let Some(mask) = new_mask {
            process.umask = mask & 0o777;
        }
        old
    })
}

pub fn current_apply_umask(mode: u16) -> u16 {
    let umask = current_umask(None);
    cred::apply_umask(mode, umask)
}

pub fn current_apply_exec_bits(mode: u16, uid: u32, gid: u32) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else { return };
        let Some(pid) = scheduler.current else { return };
        let Some(process) = scheduler.process_mut(pid) else { return };
        process.cred.apply_exec_bits(mode, uid, gid);
    })
}

pub fn handle_tty_signal(signal: TtySignal) {
    let sig = match signal {
        TtySignal::Int => Signal::INT,
        TtySignal::Quit => Signal::QUIT,
        TtySignal::Tstp => Signal::TSTP,
    };
    let pgid = get_foreground_pgid();
    send_signal_to_pgid(pgid, sig);
    wake_keyboard_waiter();
}

/// Existence and permission check for `kill(pid, 0)`.
pub fn check_signal_target(target: Pid) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(SignalError::NotInitialized)?;
        let sender = scheduler.current.ok_or(SignalError::NoCurrentProcess)?;
        scheduler.can_signal(sender, target)
    })
}

/// Installs `action` for `signal` and returns the previous disposition.
pub fn install_signal_action(
    signal: Signal,
    action: SigAction,
) -> Result<SigAction, SignalError> {
    if signal.is_uncatchable() {
        return Err(SignalError::Uncatchable);
    }
    if !action.flags_supported() {
        return Err(SignalError::UnsupportedFlags);
    }
    if action.is_caught() && !current_user_executable(action.handler as usize, 1) {
        return Err(SignalError::InvalidHandler);
    }
    if action.uses_restorer() && !current_user_executable(action.restorer as usize, 1) {
        return Err(SignalError::InvalidHandler);
    }
    let action = SigAction {
        mask: action.mask.without_uncatchable(),
        ..action
    };
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        let previous = process.signals.actions[signal.index()];
        process.signals.actions[signal.index()] = action;
        Ok(previous)
    })
}

/// Reads the current disposition of `signal`.
pub fn signal_action(signal: Signal) -> Result<SigAction, SignalError> {
    if signal.is_uncatchable() {
        return Err(SignalError::Uncatchable);
    }
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        Ok(process.signals.actions[signal.index()])
    })
}

/// Returns the calling process's current blocked-signal mask.
pub fn blocked_signals() -> Result<SigSet, SignalError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        Ok(process.signals.blocked)
    })
}

/// Applies `rt_sigprocmask`'s `how`/`set` to the calling process and returns
/// the previous mask. `SIGKILL` and `SIGSTOP` are silently removed.
pub fn set_blocked_signals(how: u64, set: SigSet) -> Result<SigSet, SignalError> {
    let set = set.without_uncatchable();
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        let previous = process.signals.blocked;
        let updated = match how {
            SIG_BLOCK => previous.union(set),
            SIG_UNBLOCK => previous.difference(set),
            SIG_SETMASK => set,
            _ => return Err(SignalError::InvalidHow),
        };
        process.signals.blocked = updated.without_uncatchable();
        Ok(previous)
    })
}

/// Exec resets: caught dispositions become `SIG_DFL`, ignored ones stay
/// ignored, pending signals are discarded and handler nesting restarts.
pub fn reset_signals_for_exec() -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        let signals = &mut process.signals;
        for action in signals.actions.iter_mut() {
            if action.is_caught() {
                *action = SigAction::DEFAULT;
            }
        }
        signals.pending = SigSet::EMPTY;
        signals.pending_info.fill(Siginfo::EMPTY);
        signals.depth = 0;
        signals.interrupted = false;
        signals.interrupted_syscall = None;
        Ok(())
    })
}

/// A signal selected for delivery, with the state needed to commit it.
///
/// The plan is computed under the scheduler lock but carried outside it: the
/// frame store below can take a copy-on-write fault, whose handler re-enters
/// the scheduler.
struct HandlerPlan {
    pid: Pid,
    signal: Signal,
    action: SigAction,
    blocked: SigSet,
    info: Siginfo,
    /// The syscall the task abandoned with `EINTR`, if any.
    interrupted: Option<InterruptedSyscall>,
}

enum DeliveryPlan {
    /// A real handler; the task resumes in ring 3 at `action.handler`.
    Handler(HandlerPlan),
    /// No handler (or nesting exhausted): apply the signal's default action.
    Fatal(Signal),
}

/// Chooses the next signal to deliver to the running task.
fn plan_delivery() -> Option<DeliveryPlan> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut()?;
        let pid = scheduler.current?;
        let process = scheduler.process_mut(pid)?;
        let signals = &mut process.signals;
        // `interrupted_syscall` describes only the current syscall return, so
        // clear it on every attempt: a stale record must never make a later
        // delivery restart an unrelated syscall (for example on the iretq
        // path, where no syscall was interrupted at all).
        let interrupted = signals.interrupted_syscall.take();
        signals.interrupted = false;
        let signal = signal::next_deliverable(
            &mut signals.pending,
            signals.blocked,
            &signals.actions,
        )?;
        let action = signals.actions[signal.index()];
        if !action.is_caught() || signals.depth >= MAX_SIGNAL_DEPTH {
            return Some(DeliveryPlan::Fatal(signal));
        }
        let frame_mask = signals.saved_sigmask.take().unwrap_or(signals.blocked);
        Some(DeliveryPlan::Handler(HandlerPlan {
            pid,
            signal,
            action,
            blocked: frame_mask,
            info: signals.pending_info[signal.index()],
            interrupted,
        }))
    })
}

/// Delivers at most one pending signal as the task leaves kernel space.
///
/// Called from both the `sysretq` and `iretq` exits with the interrupted ring-3
/// context. A handler starts before the task resumes the interrupted
/// instruction; a fatal default action ends the task instead of returning.
pub fn deliver_pending_signals(context: &mut UserContext) {
    match plan_delivery() {
        None => {}
        Some(DeliveryPlan::Fatal(signal)) => apply_default_action(signal),
        Some(DeliveryPlan::Handler(plan)) => deliver_handler(context, plan),
    }
}

/// Applies a signal's default disposition.
///
/// Rinux has no job control yet, so `Stop` behaves like `Ignore`; both discard
/// the signal. Terminating actions leave a `Signaled` zombie for `waitpid`.
fn apply_default_action(signal: Signal) {
    match signal::default_action(signal) {
        DefaultAction::Ignore | DefaultAction::Stop => discard_pending(signal),
        DefaultAction::Terminate | DefaultAction::TerminateCore => {
            exit_current_status(ExitStatus::Signaled(signal))
        }
    }
}

/// Drops a pending signal that needs no handler frame.
fn discard_pending(signal: Signal) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let Some(pid) = scheduler.current else {
            return;
        };
        if let Some(process) = scheduler.process_mut(pid) {
            process.signals.pending.remove(signal);
        }
    });
}

fn deliver_handler(context: &mut UserContext, plan: HandlerPlan) {
    let stack = StackRange {
        base: uaccess::STACK_BASE as u64,
        top: uaccess::STACK_TOP as u64,
    };
    // The frame goes below the interrupted stack pointer, clear of the SysV
    // red zone, with the handler entered as `rsp % 16 == 8`.
    let frame_address = match signal::place_frame(context.rsp, stack) {
        Some(address) => address,
        None => {
            // No room for a handler frame: the signal's default action applies.
            apply_default_action(plan.signal);
            return;
        }
    };
    let restorer = if plan.action.uses_restorer() {
        plan.action.restorer
    } else {
        uaccess::TRAMPOLINE_BASE as u64
    };
    if let Some(interrupted) = plan.interrupted {
        if interrupted.restartable && plan.action.restarts() {
            // `syscall` is a two-byte instruction and `user_rip` already points
            // past it. Step back and restore the original number in `rax` so
            // the context saved in the frame re-executes the call after
            // `rt_sigreturn`, instead of continuing with the `-EINTR` value.
            context.rip = context.rip.saturating_sub(2);
            context.rax = interrupted.number;
        }
    }
    let frame = SignalFrame::new(
        restorer,
        context.to_sig_context(),
        plan.blocked,
        plan.signal,
        plan.info,
    );
    // Store the frame without the scheduler lock; see [`HandlerPlan`].
    unsafe { frame.write_to(frame_address) };
    context.rip = plan.action.handler;
    context.rsp = frame_address;
    context.rdi = plan.signal.number() as u64;
    context.rsi = frame_address + SIGNAL_FRAME_INFO_OFFSET as u64;
    context.rdx = frame_address + SIGNAL_FRAME_CONTEXT_OFFSET as u64;
    context.rax = 0;
    context.rflags = signal::sanitize_rflags(context.rflags);
    commit_delivery(&plan);
}

/// Marks the delivery complete: dequeue the signal, block it while its handler
/// runs, and count the nesting level.
fn commit_delivery(plan: &HandlerPlan) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        if scheduler.current != Some(plan.pid) {
            return;
        }
        let Some(process) = scheduler.process_mut(plan.pid) else {
            return;
        };
        let signals = &mut process.signals;
        signals.pending.remove(plan.signal);
        signals.depth = signals.depth.saturating_add(1);
        signals.blocked = handler_mask(plan.blocked, plan.action, plan.signal);
        if plan.action.resets_on_entry() {
            signals.actions[plan.signal.index()] = SigAction::DEFAULT;
        }
    });
}

/// Completes `rt_sigreturn`: restores the saved blocked mask and leaves the
/// handler.
pub fn finish_sigreturn(saved_mask: SigSet) -> Result<(), SignalError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SignalError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SignalError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SignalError::NoCurrentProcess)?;
        let signals = &mut process.signals;
        signals.blocked = saved_mask.without_uncatchable();
        signals.depth = signals.depth.saturating_sub(1);
        Ok(())
    })
}

pub fn task_count() -> usize {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        match guard.as_ref() {
            Some(scheduler) => scheduler
                .processes
                .iter()
                .flatten()
                .filter(|process| process.state != ProcessState::Zombie)
                .count(),
            None => 0,
        }
    })
}

pub fn ready_count() -> usize {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        match guard.as_ref() {
            Some(scheduler) => scheduler.ready.len(),
            None => 0,
        }
    })
}

pub fn current_pid() -> Option<Pid> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        guard.as_ref().and_then(|scheduler| scheduler.current)
    })
}

/// Moves the running process's program break.
///
/// Returns the break in force after the call: the requested value on success,
/// or the unchanged old break when the request is rejected. Errors only mean
/// that there is no current process to ask.
pub fn current_brk(requested: usize) -> Result<usize, SchedulerError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SchedulerError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SchedulerError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SchedulerError::NoCurrentProcess)?;
        Ok(process.brk(requested))
    })
}

/// Installs an anonymous mapping on the running process.
pub fn current_mmap(
    address: usize,
    length: usize,
    prot: u32,
    flags: u32,
) -> Result<usize, MapError> {
    current_process_mut(|process| process.mmap(address, length, prot, flags))
}

/// Removes a mapping from the running process.
pub fn current_munmap(address: usize, length: usize) -> Result<(), MapError> {
    current_process_mut(|process| process.munmap(address, length))
}

/// Changes the protection of a mapping on the running process.
pub fn current_mprotect(address: usize, length: usize, prot: u32) -> Result<(), MapError> {
    current_process_mut(|process| process.mprotect(address, length, prot))
}

fn current_process_mut<T>(
    operation: impl FnOnce(&mut Process) -> Result<T, MapError>,
) -> Result<T, MapError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(MapError::Invalid)?;
        let pid = scheduler.current.ok_or(MapError::Invalid)?;
        let process = scheduler.process_mut(pid).ok_or(MapError::Invalid)?;
        operation(process)
    })
}

/// Whether the running process's VMA map allows `[address, address + length)`
/// to be accessed through a syscall buffer.
///
/// Falls back to the fixed user layout when no process is current (kernel
/// threads and host tests), so the legacy helpers keep behaving as before.
pub fn current_user_allows(address: usize, length: usize, access: VmAccess) -> bool {
    let mapped = cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref()?;
        let pid = scheduler.current?;
        let process = scheduler
            .processes
            .iter()
            .flatten()
            .find(|process| process.pid == pid)?;
        Some(match access {
            VmAccess::Read => uaccess::readable(&process.vma, address, length),
            VmAccess::Write => uaccess::writable(&process.vma, address, length),
            VmAccess::Execute => uaccess::executable(&process.vma, address, length),
        })
    });
    match mapped {
        Some(allowed) => allowed,
        None => match access {
            VmAccess::Read => uaccess::range_valid(address, length),
            VmAccess::Write => uaccess::range_valid(address, length),
            VmAccess::Execute => {
                uaccess::program_valid(address, length)
                    || uaccess::trampoline_valid(address, length)
            }
        },
    }
}

/// [`current_user_allows`] specialised for readable buffers.
pub fn current_user_readable(address: usize, length: usize) -> bool {
    current_user_allows(address, length, VmAccess::Read)
}

/// [`current_user_allows`] specialised for writable buffers.
pub fn current_user_writable(address: usize, length: usize) -> bool {
    current_user_allows(address, length, VmAccess::Write)
}

/// [`current_user_allows`] specialised for executable addresses.
pub fn current_user_executable(address: usize, length: usize) -> bool {
    current_user_allows(address, length, VmAccess::Execute)
}

/// Installs fd 0/1/2 for the running process.
pub fn current_install_fd(entry: FdEntry) -> Result<u32, FdError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.install(entry)
    })
}

pub fn init_current_stdio() -> Result<(), SchedulerError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SchedulerError::NotInitialized)?;
        let pid = scheduler
            .current
            .ok_or(SchedulerError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SchedulerError::NoCurrentProcess)?;
        process.fds.init_stdio();
        Ok(())
    })
}

pub fn current_fd_entry(fd: u32) -> Result<FdEntry, FdError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler
            .processes
            .iter()
            .flatten()
            .find(|process| process.pid == pid)
            .ok_or(FdError::NoProcess)?;
        process.fds.entry(fd)
    })
}

pub fn current_open_fd(node: u32, flags: u32) -> Result<u32, FdError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.open_file(node, flags)
    })
}

/// Closes `fd` and returns the inode when it was a file descriptor, so the
/// caller can release the VFS open count (and any deferred unlink).
pub fn current_close_fd(fd: u32) -> Result<Option<u32>, FdError> {
    let removed = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.close(fd)
    })?;
    let node = match &removed {
        FdEntry::File(file) => Some(file.node),
        _ => None,
    };
    // Dropping a pipe endpoint may wake blocked peers, which takes the
    // scheduler lock again. Never run that destructor under the lock.
    drop(removed);
    Ok(node)
}

/// Inodes of every open file descriptor of the running process. `fork`
/// duplicates these counts for the child.
fn current_file_nodes() -> Result<alloc::vec::Vec<u32>, ForkError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(ForkError::NoCurrent)?;
        let pid = scheduler.current.ok_or(ForkError::NoCurrent)?;
        let process = scheduler.process(pid).ok_or(ForkError::NoCurrent)?;
        Ok(process.fds.file_nodes())
    })
}

/// Installs both ends of a new pipe and returns their descriptors.
///
/// Nothing can be installed under the scheduler lock: if the second descriptor
/// is unavailable the first one is detached and dropped after unlocking, since
/// a pipe endpoint destructor calls back into the scheduler to wake peers.
pub fn current_install_pipe(
    read: &Arc<crate::fs::pipe::PipeEnd>,
    write: &Arc<crate::fs::pipe::PipeEnd>,
) -> Result<(u32, u32), FdError> {
    let mut rollback: Option<FdEntry> = None;
    let result = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        if process.fds.free_count() < 2 {
            return Err(FdError::NoFreeFd);
        }
        let read_fd = process
            .fds
            .install(FdEntry::Pipe(read.clone()))
            .map_err(|_| FdError::NoFreeFd)?;
        let write_fd = match process.fds.install(FdEntry::Pipe(write.clone())) {
            Ok(fd) => fd,
            Err(_) => {
                rollback = process.fds.take(read_fd).ok();
                return Err(FdError::NoFreeFd);
            }
        };
        Ok((read_fd, write_fd))
    });
    drop(rollback);
    result
}

/// Duplicates `oldfd` at the lowest free descriptor >= `min`.
///
/// The new descriptor references the same open file description, so the inode
/// open count is raised after the scheduler lock is released; `retain_node`
/// takes the VFS lock.
pub fn current_dup_lowest(oldfd: u32, min: u32, flags: FdFlags) -> Result<DupOutcome, FdError> {
    let outcome = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.duplicate_lowest(oldfd, min, flags)
    })?;
    retain_dup_node(&outcome);
    Ok(outcome)
}

/// Duplicates `oldfd` to exactly `newfd`, replacing an open `newfd`.
pub fn current_dup_to(oldfd: u32, newfd: u32, flags: FdFlags) -> Result<DupOutcome, FdError> {
    let outcome = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.duplicate_to(oldfd, newfd, flags)
    })?;
    retain_dup_node(&outcome);
    Ok(outcome)
}

fn retain_dup_node(outcome: &DupOutcome) {
    if let Some(node) = outcome.node {
        let _ = crate::fs::retain_node(node);
    }
}

pub fn current_fd_flags(fd: u32) -> Result<FdFlags, FdError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process(pid).ok_or(FdError::NoProcess)?;
        process.fds.fd_flags(fd)
    })
}

pub fn current_set_fd_flags(fd: u32, flags: FdFlags) -> Result<(), FdError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        process.fds.set_fd_flags(fd, flags)
    })
}

/// The shared open file description behind `fd`, if it is a file.
pub fn current_file_description(fd: u32) -> Result<Arc<FileDescription>, FdError> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let scheduler = guard.as_ref().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process(pid).ok_or(FdError::NoProcess)?;
        process.fds.file_description(fd)
    })
}

/// Detaches every `FD_CLOEXEC` descriptor for `execve`.
///
/// The entries are returned after the scheduler lock is released so that pipe
/// endpoint destructors can re-enter the scheduler while they wake peers.
pub fn take_cloexec_fds() -> Result<alloc::vec::Vec<FdEntry>, FdError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(FdError::NoProcess)?;
        let pid = scheduler.current.ok_or(FdError::NoProcess)?;
        let process = scheduler.process_mut(pid).ok_or(FdError::NoProcess)?;
        Ok(process.fds.take_cloexec())
    })
}

/// Installs a freshly loaded executable's memory image on the running process.
///
/// `execve` replaces the address space *and* forgets the old `brk` heap, so
/// the VMA map and heap bounds have to travel with the new page tables. The
/// old address space is returned for the caller to drop outside the lock.
pub fn replace_image(
    new: AddressSpace,
    vma: VmMap,
    heap_start: usize,
    heap_break: usize,
) -> Result<AddressSpace, SchedulerError> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().ok_or(SchedulerError::NotInitialized)?;
        let pid = scheduler.current.ok_or(SchedulerError::NoCurrentProcess)?;
        let process = scheduler
            .process_mut(pid)
            .ok_or(SchedulerError::NoCurrentProcess)?;
        process.vma = vma;
        process.heap_start = heap_start;
        process.heap_break = heap_break;
        Ok(core::mem::replace(&mut process.address_space, new))
    })
}

pub fn try_wait(target: WaitTarget) -> WaitResult {
    let (result, reaped) = cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = match guard.as_mut() {
            Some(scheduler) => scheduler,
            None => return (WaitResult::NoChild, None),
        };
        let parent = match scheduler.current {
            Some(parent) => parent,
            None => return (WaitResult::NoChild, None),
        };
        let mut matched = false;
        let mut reap = None;
        for (index, process) in scheduler.processes.iter().enumerate() {
            let Some(process) = process else {
                continue;
            };
            if process.parent != Some(parent) || !target.matches(process.pid) {
                continue;
            }
            matched = true;
            if process.state == ProcessState::Zombie {
                reap = Some(index);
                break;
            }
        }
        if let Some(index) = reap {
            let process = scheduler.processes[index].take();
            let pid = process.as_ref().map(|process| process.pid).unwrap_or(0);
            let status = process
                .as_ref()
                .and_then(|process| process.exit_status)
                .unwrap_or(ExitStatus::Exited(0));
            (WaitResult::Reaped(pid, status), process)
        } else if matched {
            (WaitResult::Block, None)
        } else {
            (WaitResult::NoChild, None)
        }
    });
    // The zombie may own pipe descriptors; drop it outside the scheduler lock.
    drop(reaped);
    result
}

pub fn block_on_child(target: WaitTarget) -> Result<(), SchedulerError> {
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let (result, wait) = {
        let mut guard = SCHEDULER.lock();
        match guard.as_mut() {
            Some(scheduler) => match scheduler.current {
                Some(pid) => {
                    // A child may have exited after `try_wait` decided to block,
                    // and a signal may have arrived before registration. Recheck
                    // both while registering so a wakeup cannot be lost; the
                    // caller reaps first and only then reports `EINTR`.
                    if scheduler.has_zombie_child(pid, target)
                        || scheduler.interrupting_signal(pid).is_some()
                    {
                        (Ok(()), false)
                    } else {
                        match scheduler.process_mut(pid) {
                            Some(process) => {
                                process.state = ProcessState::Blocked;
                                process.waiting_for = Some(target);
                                (Ok(()), true)
                            }
                            None => (Err(SchedulerError::NoCurrentProcess), false),
                        }
                    }
                }
                None => (Err(SchedulerError::NoCurrentProcess), false),
            },
            None => (Err(SchedulerError::NotInitialized), false),
        }
    };
    if wait {
        schedule();
    }
    cpu::restore_rflags(flags);
    result
}

pub fn yield_now() {
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    schedule();
    cpu::restore_rflags(flags);
}

pub fn on_timer_tick() {
    let preempt = {
        let mut guard = SCHEDULER.lock();
        match guard.as_mut() {
            Some(scheduler) => {
                scheduler.ticks = scheduler.ticks.saturating_add(1);
                let now = scheduler.ticks;
                let mut to_wake = [None::<Pid>; MAX_PROCESSES];
                let mut wake_count = 0;
                for process in scheduler.processes.iter().flatten() {
                    if process.state == ProcessState::Blocked {
                        if let Some(deadline) = process.wake_at {
                            if now >= deadline && wake_count < MAX_PROCESSES {
                                to_wake[wake_count] = Some(process.pid);
                                wake_count += 1;
                            }
                        }
                    }
                }
                for pid in to_wake.iter().take(wake_count).flatten() {
                    if let Some(process) = scheduler.process_mut(*pid) {
                        if process.state == ProcessState::Blocked {
                            process.state = ProcessState::Ready;
                            process.wake_at = None;
                            let _ = scheduler.ready.push(*pid);
                        }
                    }
                }
                scheduler.ticks_remaining = scheduler.ticks_remaining.saturating_sub(1);
                if scheduler.ticks_remaining == 0 {
                    scheduler.ticks_remaining = scheduler.timeslice_ticks;
                    true
                } else {
                    false
                }
            }
            None => false,
        }
    };
    if preempt {
        schedule();
    }
}

pub fn current_ticks() -> u64 {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        guard.as_ref().map(|s| s.ticks).unwrap_or(0)
    })
}

pub fn block_on_keyboard<F>(ready: F) -> Result<(), SchedulerError>
where
    F: FnOnce() -> bool,
{
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let (result, wait) = {
        let mut guard = SCHEDULER.lock();
        match guard.as_mut() {
            Some(scheduler) => match scheduler.current {
                Some(pid) => {
                    if ready() {
                        (Ok(()), false)
                    } else if scheduler.interrupting_signal(pid).is_some() {
                        (Ok(()), false)
                    } else {
                        match scheduler.keyboard_waiters.push(pid) {
                            Ok(()) => match scheduler.process_mut(pid) {
                                Some(process) => {
                                    process.state = ProcessState::Blocked;
                                    (Ok(()), true)
                                }
                                None => {
                                    let _ = scheduler.keyboard_waiters.remove(pid);
                                    (Err(SchedulerError::NoCurrentProcess), false)
                                }
                            },
                            Err(QueueError::Full) => {
                                (Err(SchedulerError::KeyboardQueueFull), false)
                            }
                            Err(_) => (Err(SchedulerError::NoCurrentProcess), false),
                        }
                    }
                }
                None => (Err(SchedulerError::NoCurrentProcess), false),
            },
            None => (Err(SchedulerError::NotInitialized), false),
        }
    };
    if wait {
        schedule();
    }
    cpu::restore_rflags(flags);
    result
}

pub fn wake_keyboard_waiter() {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let mut woken = [None; MAX_PROCESSES];
        let mut count = 0;
        while let Some(pid) = scheduler.keyboard_waiters.pop() {
            if count < MAX_PROCESSES {
                woken[count] = Some(pid);
                count += 1;
            }
        }
        for pid in woken.iter().take(count).flatten() {
            if let Some(process) = scheduler.process_mut(*pid) {
                if process.state == ProcessState::Blocked {
                    process.state = ProcessState::Ready;
                    let _ = scheduler.ready.push(*pid);
                }
            }
        }
    });
}

pub fn block_on_poll<F>(
    deadline_ticks: Option<u64>,
    want_keyboard: bool,
    pipes: &[(usize, PipeDirection)],
    ready: F,
) -> Result<(), SchedulerError>
where
    F: FnOnce() -> bool,
{
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let (wait, pid) = {
        let mut guard = SCHEDULER.lock();
        let scheduler = match guard.as_mut() {
            Some(s) => s,
            None => {
                cpu::restore_rflags(flags);
                return Err(SchedulerError::NotInitialized);
            }
        };
        let pid = match scheduler.current {
            Some(p) => p,
            None => {
                cpu::restore_rflags(flags);
                return Err(SchedulerError::NoCurrentProcess);
            }
        };
        let deadline_passed = deadline_ticks.map(|d| scheduler.ticks >= d).unwrap_or(false);
        if ready() || deadline_passed || scheduler.interrupting_signal(pid).is_some() {
            (false, pid)
        } else {
            if want_keyboard {
                let _ = scheduler.keyboard_waiters.push(pid);
            }
            for &(id, dir) in pipes {
                let _ = scheduler.register_pipe_waiter(id, dir, pid);
            }
            if let Some(process) = scheduler.process_mut(pid) {
                process.wake_at = deadline_ticks;
                process.state = ProcessState::Blocked;
            }
            (true, pid)
        }
    };
    if wait {
        schedule();
    }
    {
        let mut guard = SCHEDULER.lock();
        if let Some(scheduler) = guard.as_mut() {
            scheduler.keyboard_waiters.remove(pid);
            for &(id, dir) in pipes {
                if let Some(slot) = scheduler.pipe_waiters.get_mut(id) {
                    match dir {
                        PipeDirection::Read => { slot.readers.remove(pid); }
                        PipeDirection::Write => { slot.writers.remove(pid); }
                    }
                }
            }
            if let Some(process) = scheduler.process_mut(pid) {
                process.wake_at = None;
            }
        }
    }
    cpu::restore_rflags(flags);
    Ok(())
}

pub fn set_saved_sigmask(mask: SigSet) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        if let Some(scheduler) = guard.as_mut() {
            if let Some(pid) = scheduler.current {
                if let Some(process) = scheduler.process_mut(pid) {
                    process.signals.saved_sigmask = Some(mask);
                }
            }
        }
    });
}

pub fn take_saved_sigmask() -> Option<SigSet> {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut()?;
        let pid = scheduler.current?;
        let process = scheduler.process_mut(pid)?;
        process.signals.saved_sigmask.take()
    })
}

pub struct ProcessSnapshot {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    pub state_char: u8,
    pub name: [u8; 16],
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
}

pub fn list_proc_snapshots() -> alloc::vec::Vec<ProcessSnapshot> {
    cpu::without_interrupts(|| {
        let guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_ref() else {
            return alloc::vec::Vec::new();
        };
        scheduler
            .processes
            .iter()
            .flatten()
            .filter(|p| p.state != ProcessState::Zombie)
            .map(|p| ProcessSnapshot {
                pid: p.pid,
                ppid: p.parent.unwrap_or(0),
                pgid: p.pgid,
                sid: p.sid,
                state_char: match p.state {
                    ProcessState::Ready => b'S',
                    ProcessState::Running => b'R',
                    ProcessState::Blocked => b'D',
                    ProcessState::Zombie => b'Z',
                },
                name: p.name,
                uid: p.cred.uid,
                euid: p.cred.euid,
                gid: p.cred.gid,
                egid: p.cred.egid,
            })
            .collect()
    })
}

pub fn set_current_name(name: &[u8; 16]) {
    cpu::without_interrupts(|| {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let Some(pid) = scheduler.current else {
            return;
        };
        if let Some(process) = scheduler.process_mut(pid) {
            process.name = *name;
        }
    });
}

pub fn exit_current(code: i32) -> ! {
    exit_current_status(ExitStatus::Exited(code))
}

/// Terminates the running task because of an uncaught signal.
pub fn exit_current_signaled(signal: Signal) -> ! {
    exit_current_status(ExitStatus::Signaled(signal))
}

/// Shared teardown for a normal exit and a fatal signal.
fn exit_current_status(status: ExitStatus) -> ! {
    cpu::disable_interrupts();
    // Descriptors are closed as part of exiting, not when the zombie is
    // reaped: a blocked reader must observe end-of-file as soon as the last
    // writer is gone, even if the parent has not called `waitpid` yet.
    // Detach the table here and drop it below, outside the scheduler lock,
    // because a pipe endpoint destructor wakes peers through that same lock.
    let mut orphaned_fds: Option<FdTable> = None;
    {
        let mut guard = SCHEDULER.lock();
        if let Some(scheduler) = guard.as_mut() {
            if let Some(pid) = scheduler.current {
                if pid == INIT_PID {
                    panic!("Attempted to kill init!");
                }
                let _ = scheduler.ready.remove(pid);
                let _ = scheduler.keyboard_waiters.remove(pid);
                for waiters in scheduler.pipe_waiters.iter_mut() {
                    let _ = waiters.readers.remove(pid);
                    let _ = waiters.writers.remove(pid);
                }
                let parent = match scheduler.process_mut(pid) {
                    Some(process) => {
                        process.state = ProcessState::Zombie;
                        process.exit_status = Some(status);
                        orphaned_fds = Some(core::mem::replace(
                            &mut process.fds,
                            FdTable::empty(),
                        ));
                        // A zombie only needs its kernel stack, PID and exit
                        // status until the parent reaps it. Returning the user
                        // frames now keeps a long-lived unreaped child from
                        // pinning its whole address space; shared COW pages
                        // keep the references held by other processes.
                        process.address_space.release_user_mappings();
                        process.vma = VmMap::new();
                        process.parent
                    }
                    None => None,
                };
                let mut parent_alive = false;
                if let Some(parent_pid) = parent {
                    if let Some(parent) = scheduler.process_mut(parent_pid) {
                        if parent.state != ProcessState::Zombie {
                            parent_alive = true;
                            if parent.state == ProcessState::Blocked
                                && parent
                                    .waiting_for
                                    .map(|target| target.matches(pid))
                                    .unwrap_or(false)
                            {
                                parent.state = ProcessState::Ready;
                                parent.waiting_for = None;
                                let _ = scheduler.ready.push(parent_pid);
                            }
                        }
                    }
                    if parent_alive {
                        // Notify the original, live parent only. The orphaned
                        // children reparented below get no synthetic SIGCHLD,
                        // so init is never woken for a child it did not fork.
                        let info = status.child_info(pid);
                        let _ = scheduler.queue_signal(parent_pid, Signal::CHLD, info);
                    }
                }
                // Every orphan is reparented to PID 1, including zombies that
                // init will later collect with waitpid.
                for process in scheduler.processes.iter_mut().flatten() {
                    if process.parent == Some(pid) {
                        process.parent = Some(INIT_PID);
                    }
                }
                if !parent_alive {
                    let _ = scheduler.reap.push(pid);
                }
            }
        }
    }
    // Pipe endpoints (and any other owned descriptors) are released here,
    // where waking blocked peers cannot re-enter a held scheduler lock.
    let released_nodes = orphaned_fds
        .as_ref()
        .map(|fds| fds.file_nodes())
        .unwrap_or_default();
    drop(orphaned_fds);
    // Closing the descriptors may finish a deferred unlink. The VFS lock is
    // taken only after the scheduler lock has been released.
    for node in released_nodes {
        let _ = crate::fs::close_node(node);
    }
    match status {
        ExitStatus::Exited(code) => crate::kprintln!("process exited with code {}", code),
        ExitStatus::Signaled(signal) => {
            crate::kprintln!("process terminated by {}", signal.name())
        }
    }
    schedule();
    cpu::halt_forever()
}

/// Detaches reaped processes and drops them without holding the scheduler lock.
///
/// Dropping a process frees its address space and closes its descriptor table;
/// a pipe endpoint destructor may in turn call back into the scheduler to wake
/// peers, so it must never run under `SCHEDULER`.
fn reap_processes() {
    loop {
        let pid = cpu::without_interrupts(|| {
            let mut guard = SCHEDULER.lock();
            guard
                .as_mut()
                .and_then(|scheduler| scheduler.reap.take_reapable(scheduler.current))
        });
        let Some(pid) = pid else {
            break;
        };
        let process = cpu::without_interrupts(|| {
            let mut guard = SCHEDULER.lock();
            let scheduler = guard.as_mut()?;
            let slot = scheduler
                .processes
                .iter()
                .position(|process| process.as_ref().map_or(false, |process| process.pid == pid))?;
            scheduler.processes[slot].take()
        });
        drop(process);
    }
}

struct ProcessTasks<'a>(&'a mut [Option<Process>; MAX_PROCESSES]);

impl ProcessTasks<'_> {
    fn find_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.0
            .iter_mut()
            .flatten()
            .find(|process| process.pid == pid)
    }
}

impl dispatch::Tasks for ProcessTasks<'_> {
    fn exists(&self, pid: Pid) -> bool {
        self.0.iter().flatten().any(|process| process.pid == pid)
    }

    fn is_running(&self, pid: Pid) -> bool {
        self.0
            .iter()
            .flatten()
            .any(|process| process.pid == pid && process.state == ProcessState::Running)
    }

    fn set_ready(&mut self, pid: Pid) {
        if let Some(process) = self.find_mut(pid) {
            process.state = ProcessState::Ready;
        }
    }

    fn set_running(&mut self, pid: Pid) {
        if let Some(process) = self.find_mut(pid) {
            process.state = ProcessState::Running;
        }
    }
}

fn schedule() {
    reap_processes();
    let (old_context, new_context, next_top, next_root) = {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };

        let switch = dispatch::switch(
            &mut scheduler.current,
            &mut scheduler.ready,
            &mut ProcessTasks(&mut scheduler.processes),
        );

        let old_context = match switch.from {
            Slot::Task(pid) => match scheduler.process_mut(pid) {
                Some(process) => core::ptr::addr_of_mut!(process.context),
                None => core::ptr::addr_of_mut!(scheduler.idle_context),
            },
            Slot::Idle => core::ptr::addr_of_mut!(scheduler.idle_context),
        };

        let (new_context, next_top, next_root) = match switch.to {
            Slot::Task(pid) => match scheduler.process_mut(pid) {
                Some(process) => (
                    core::ptr::addr_of_mut!(process.context),
                    process.kernel_stack_top,
                    process.address_space.root(),
                ),
                None => (
                    core::ptr::addr_of_mut!(scheduler.idle_context),
                    scheduler.idle_stack_top,
                    paging::kernel_root(),
                ),
            },
            Slot::Idle => (
                core::ptr::addr_of_mut!(scheduler.idle_context),
                scheduler.idle_stack_top,
                paging::kernel_root(),
            ),
        };

        (old_context, new_context, next_top, next_root)
    };

    gdt::set_rsp0(next_top);

    if old_context == new_context {
        return;
    }

    if next_root != paging::active_root() {
        cpu::write_cr3(next_root);
    }

    unsafe { context::switch(old_context, new_context) };
}
