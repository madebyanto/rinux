#![allow(dead_code)]

use super::pid::Pid;
use super::queue::MAX_PROCESSES;
use crate::fs::poll::ms_to_ticks;
use crate::syscall::abi::{
    FUTEX_BITSET_MATCH_ANY, FUTEX_CLOCK_REALTIME, FUTEX_CMD_MASK, FUTEX_PRIVATE_FLAG,
    FUTEX_WAIT_BITSET, FUTEX_WAKE_BITSET,
};

pub const TICK_HZ: u64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FutexError {
    Misaligned,
    BadBitset,
    Full,
    AlreadyWaiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutexKey {
    space: usize,
    address: u64,
}

impl FutexKey {
    pub fn new(space: usize, address: u64) -> Result<Self, FutexError> {
        if address & 3 != 0 {
            return Err(FutexError::Misaligned);
        }
        Ok(Self { space, address })
    }

    pub const fn space(&self) -> usize {
        self.space
    }

    pub const fn address(&self) -> u64 {
        self.address
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutexOp {
    pub cmd: u32,
    pub private: bool,
    pub realtime: bool,
}

pub const fn parse_op(op: u32) -> Option<FutexOp> {
    if op & !(FUTEX_CMD_MASK | FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME) != 0 {
        return None;
    }
    let cmd = op & FUTEX_CMD_MASK;
    let realtime = op & FUTEX_CLOCK_REALTIME != 0;
    if realtime && cmd != FUTEX_WAIT_BITSET {
        return None;
    }
    Some(FutexOp {
        cmd,
        private: op & FUTEX_PRIVATE_FLAG != 0,
        realtime,
    })
}

pub const fn uses_bitset(cmd: u32) -> bool {
    cmd == FUTEX_WAIT_BITSET || cmd == FUTEX_WAKE_BITSET
}

pub fn bitset_for(cmd: u32, val3: u32) -> Result<u32, FutexError> {
    if !uses_bitset(cmd) {
        return Ok(FUTEX_BITSET_MATCH_ANY);
    }
    if val3 == 0 {
        return Err(FutexError::BadBitset);
    }
    Ok(val3)
}

pub const fn count_arg(raw: u64) -> usize {
    let count = raw as u32 as i32;
    if count < 0 {
        0
    } else {
        count as usize
    }
}

pub fn wait_deadline(absolute: bool, now_ticks: u64, timeout_ms: u64) -> u64 {
    let ticks = ms_to_ticks(timeout_ms, TICK_HZ);
    if absolute {
        ticks
    } else {
        now_ticks.saturating_add(ticks)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    Woken,
    Interrupted,
    TimedOut,
    Sleep,
}

pub const fn wait_outcome(
    still_queued: bool,
    signal_pending: bool,
    deadline_passed: bool,
) -> WaitOutcome {
    if !still_queued {
        WaitOutcome::Woken
    } else if signal_pending {
        WaitOutcome::Interrupted
    } else if deadline_passed {
        WaitOutcome::TimedOut
    } else {
        WaitOutcome::Sleep
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waiter {
    key: FutexKey,
    pid: Pid,
    bitset: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidList {
    pids: [Pid; MAX_PROCESSES],
    len: usize,
}

impl PidList {
    pub const fn new() -> Self {
        Self {
            pids: [0; MAX_PROCESSES],
            len: 0,
        }
    }

    fn push(&mut self, pid: Pid) {
        if self.len < MAX_PROCESSES {
            self.pids[self.len] = pid;
            self.len += 1;
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[Pid] {
        &self.pids[..self.len]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requeued {
    pub woken: PidList,
    pub moved: usize,
}

impl Requeued {
    pub fn total(&self) -> usize {
        self.woken.len() + self.moved
    }
}

pub struct FutexTable {
    waiters: [Option<Waiter>; MAX_PROCESSES],
    len: usize,
}

impl FutexTable {
    pub const fn new() -> Self {
        Self {
            waiters: [None; MAX_PROCESSES],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn contains(&self, pid: Pid) -> bool {
        self.position(pid).is_some()
    }

    pub fn waiting_on(&self, key: FutexKey) -> usize {
        self.waiters[..self.len]
            .iter()
            .flatten()
            .filter(|waiter| waiter.key == key)
            .count()
    }

    pub fn enqueue(&mut self, key: FutexKey, pid: Pid, bitset: u32) -> Result<(), FutexError> {
        if self.contains(pid) {
            return Err(FutexError::AlreadyWaiting);
        }
        if self.len >= MAX_PROCESSES {
            return Err(FutexError::Full);
        }
        self.waiters[self.len] = Some(Waiter { key, pid, bitset });
        self.len += 1;
        Ok(())
    }

    pub fn remove(&mut self, pid: Pid) -> bool {
        match self.position(pid) {
            Some(index) => {
                self.take(index);
                true
            }
            None => false,
        }
    }

    pub fn wake(&mut self, key: FutexKey, max_wake: usize, bitset: u32) -> PidList {
        let mut woken = PidList::new();
        let mut index = 0;
        while index < self.len && woken.len() < max_wake {
            match self.waiters[index] {
                Some(waiter) if waiter.key == key && waiter.bitset & bitset != 0 => {
                    woken.push(waiter.pid);
                    self.take(index);
                }
                _ => index += 1,
            }
        }
        woken
    }

    pub fn requeue(
        &mut self,
        src: FutexKey,
        dst: FutexKey,
        max_wake: usize,
        max_requeue: usize,
    ) -> Requeued {
        let woken = self.wake(src, max_wake, FUTEX_BITSET_MATCH_ANY);
        if src == dst {
            return Requeued { woken, moved: 0 };
        }
        let mut moving = [None; MAX_PROCESSES];
        let mut moved = 0;
        let mut index = 0;
        while index < self.len && moved < max_requeue {
            match self.waiters[index] {
                Some(waiter) if waiter.key == src => {
                    moving[moved] = Some(Waiter { key: dst, ..waiter });
                    moved += 1;
                    self.take(index);
                }
                _ => index += 1,
            }
        }
        for waiter in moving.iter().take(moved).flatten() {
            self.waiters[self.len] = Some(*waiter);
            self.len += 1;
        }
        Requeued { woken, moved }
    }

    fn position(&self, pid: Pid) -> Option<usize> {
        self.waiters[..self.len]
            .iter()
            .position(|slot| matches!(slot, Some(waiter) if waiter.pid == pid))
    }

    fn take(&mut self, index: usize) {
        for slot in index..self.len - 1 {
            self.waiters[slot] = self.waiters[slot + 1];
        }
        self.len -= 1;
        self.waiters[self.len] = None;
    }
}
