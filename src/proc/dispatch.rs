use super::pid::Pid;
use super::queue::ReadyQueue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Idle,
    Task(Pid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    pub from: Slot,
    pub to: Slot,
}

pub trait Tasks {
    fn exists(&self, pid: Pid) -> bool;
    fn is_running(&self, pid: Pid) -> bool;
    fn set_ready(&mut self, pid: Pid);
    fn set_running(&mut self, pid: Pid);
}

pub fn switch<T: Tasks>(current: &mut Option<Pid>, ready: &mut ReadyQueue, tasks: &mut T) -> Switch {
    let from = match *current {
        Some(pid) if tasks.exists(pid) => Slot::Task(pid),
        _ => Slot::Idle,
    };

    if let Some(pid) = *current {
        if tasks.is_running(pid) {
            tasks.set_ready(pid);
            let _ = ready.push(pid);
        }
    }

    let next = ready.pop();
    *current = None;

    let to = match next {
        Some(pid) if tasks.exists(pid) => {
            tasks.set_running(pid);
            *current = Some(pid);
            Slot::Task(pid)
        }
        _ => Slot::Idle,
    };

    Switch { from, to }
}
