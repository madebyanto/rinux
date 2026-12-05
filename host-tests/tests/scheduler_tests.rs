use hosttest::dispatch::{switch, Slot, Switch, Tasks};
use hosttest::pid::Pid;
use hosttest::queue::ReadyQueue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Running,
    Blocked,
}

struct Table {
    tasks: Vec<(Pid, State)>,
}

impl Table {
    fn state(&self, pid: Pid) -> State {
        self.tasks
            .iter()
            .find(|(candidate, _)| *candidate == pid)
            .map(|(_, state)| *state)
            .expect("task exists")
    }

    fn set(&mut self, pid: Pid, state: State) {
        let entry = self
            .tasks
            .iter_mut()
            .find(|(candidate, _)| *candidate == pid)
            .expect("task exists");
        entry.1 = state;
    }
}

impl Tasks for Table {
    fn exists(&self, pid: Pid) -> bool {
        self.tasks.iter().any(|(candidate, _)| *candidate == pid)
    }

    fn is_running(&self, pid: Pid) -> bool {
        self.tasks
            .iter()
            .any(|(candidate, state)| *candidate == pid && *state == State::Running)
    }

    fn set_ready(&mut self, pid: Pid) {
        self.set(pid, State::Ready);
    }

    fn set_running(&mut self, pid: Pid) {
        self.set(pid, State::Running);
    }
}

#[test]
fn blocked_task_with_empty_queue_leaves_no_current() {
    let mut table = Table {
        tasks: vec![(2, State::Running)],
    };
    let mut ready = ReadyQueue::new();
    let mut current = Some(2);

    table.set(2, State::Blocked);
    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Task(2),
            to: Slot::Idle,
        }
    );
    assert_eq!(current, None);
    assert_eq!(table.state(2), State::Blocked);

    let tick = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        tick,
        Switch {
            from: Slot::Idle,
            to: Slot::Idle,
        }
    );
    assert_eq!(current, None);
    assert_eq!(table.state(2), State::Blocked);
    assert_eq!(ready.pop(), None);
}

#[test]
fn woken_task_is_resumed_from_idle() {
    let mut table = Table {
        tasks: vec![(2, State::Blocked)],
    };
    let mut ready = ReadyQueue::new();
    let mut current = None;

    table.set(2, State::Ready);
    ready.push_front(2).unwrap();
    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Idle,
            to: Slot::Task(2),
        }
    );
    assert_eq!(current, Some(2));
    assert_eq!(table.state(2), State::Running);
}

#[test]
fn lone_yielding_task_keeps_running() {
    let mut table = Table {
        tasks: vec![(2, State::Running)],
    };
    let mut ready = ReadyQueue::new();
    let mut current = Some(2);

    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Task(2),
            to: Slot::Task(2),
        }
    );
    assert_eq!(current, Some(2));
    assert_eq!(table.state(2), State::Running);
}

#[test]
fn ready_task_is_rotated_behind_running_task() {
    let mut table = Table {
        tasks: vec![(2, State::Running), (3, State::Ready)],
    };
    let mut ready = ReadyQueue::new();
    ready.push(3).unwrap();
    let mut current = Some(2);

    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Task(2),
            to: Slot::Task(3),
        }
    );
    assert_eq!(current, Some(3));
    assert_eq!(table.state(2), State::Ready);
    assert_eq!(table.state(3), State::Running);
    assert_eq!(ready.pop(), Some(2));
}

#[test]
fn vanished_current_task_is_treated_as_idle() {
    let mut table = Table { tasks: vec![] };
    let mut ready = ReadyQueue::new();
    let mut current = Some(9);

    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Idle,
            to: Slot::Idle,
        }
    );
    assert_eq!(current, None);
}

#[test]
fn queued_task_that_vanished_falls_back_to_idle() {
    let mut table = Table { tasks: vec![] };
    let mut ready = ReadyQueue::new();
    ready.push(5).unwrap();
    let mut current = None;

    let result = switch(&mut current, &mut ready, &mut table);

    assert_eq!(
        result,
        Switch {
            from: Slot::Idle,
            to: Slot::Idle,
        }
    );
    assert_eq!(current, None);
    assert_eq!(ready.pop(), None);
}
