use hosttest::futex::{
    bitset_for, count_arg, parse_op, wait_deadline, wait_outcome, FutexError, FutexKey,
    FutexTable, WaitOutcome,
};
use hosttest::syscall_abi::*;

const SPACE_A: usize = 0x1000;
const SPACE_B: usize = 0x2000;
const WORD: u64 = 0x80_0000_1000;
const OTHER: u64 = 0x80_0000_1004;

fn key(space: usize, address: u64) -> FutexKey {
    FutexKey::new(space, address).expect("aligned key")
}

fn pids(list: &hosttest::futex::PidList) -> Vec<u32> {
    list.as_slice().to_vec()
}

#[test]
fn keys_require_four_byte_alignment() {
    for address in [WORD + 1, WORD + 2, WORD + 3] {
        assert_eq!(FutexKey::new(SPACE_A, address), Err(FutexError::Misaligned));
    }
    assert!(FutexKey::new(SPACE_A, WORD).is_ok());
    assert!(FutexKey::new(SPACE_A, 0).is_ok());
}

#[test]
fn keys_distinguish_address_spaces_and_words() {
    assert_eq!(key(SPACE_A, WORD), key(SPACE_A, WORD));
    assert_ne!(key(SPACE_A, WORD), key(SPACE_B, WORD));
    assert_ne!(key(SPACE_A, WORD), key(SPACE_A, OTHER));
    assert_eq!(key(SPACE_A, WORD).space(), SPACE_A);
    assert_eq!(key(SPACE_A, WORD).address(), WORD);
}

#[test]
fn wake_is_fifo() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    for pid in [5, 6, 7] {
        table.enqueue(k, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    assert_eq!(pids(&table.wake(k, 1, FUTEX_BITSET_MATCH_ANY)), vec![5]);
    assert_eq!(pids(&table.wake(k, 1, FUTEX_BITSET_MATCH_ANY)), vec![6]);
    assert_eq!(pids(&table.wake(k, 1, FUTEX_BITSET_MATCH_ANY)), vec![7]);
    assert!(table.wake(k, 1, FUTEX_BITSET_MATCH_ANY).is_empty());
    assert!(table.is_empty());
}

#[test]
fn wake_honours_max_wake() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    for pid in 1..=6 {
        table.enqueue(k, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    assert!(table.wake(k, 0, FUTEX_BITSET_MATCH_ANY).is_empty());
    assert_eq!(table.wake(k, 4, FUTEX_BITSET_MATCH_ANY).len(), 4);
    assert_eq!(table.waiting_on(k), 2);
    assert_eq!(table.wake(k, usize::MAX, FUTEX_BITSET_MATCH_ANY).len(), 2);
}

#[test]
fn wake_only_touches_its_own_key() {
    let mut table = FutexTable::new();
    table.enqueue(key(SPACE_A, WORD), 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(key(SPACE_A, OTHER), 2, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(key(SPACE_B, WORD), 3, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(pids(&table.wake(key(SPACE_A, WORD), 10, FUTEX_BITSET_MATCH_ANY)), vec![1]);
    assert!(table.contains(2));
    assert!(table.contains(3));
}

#[test]
fn private_futexes_are_isolated_per_address_space() {
    let mut table = FutexTable::new();
    table.enqueue(key(SPACE_A, WORD), 10, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(key(SPACE_B, WORD), 20, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(pids(&table.wake(key(SPACE_B, WORD), 10, FUTEX_BITSET_MATCH_ANY)), vec![20]);
    assert!(table.contains(10));
    assert_eq!(pids(&table.wake(key(SPACE_A, WORD), 10, FUTEX_BITSET_MATCH_ANY)), vec![10]);
}

#[test]
fn bitset_masks_select_waiters() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, 0b0001).unwrap();
    table.enqueue(k, 2, 0b0010).unwrap();
    table.enqueue(k, 3, 0b0110).unwrap();
    table.enqueue(k, 4, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(pids(&table.wake(k, 10, 0b1000)), vec![4]);
    assert!(table.wake(k, 10, 0b1000).is_empty());
    assert_eq!(pids(&table.wake(k, 10, 0b0100)), vec![3]);
    assert_eq!(pids(&table.wake(k, 10, 0b0011)), vec![1, 2]);
    assert!(table.is_empty());
}

#[test]
fn bitset_skips_non_matching_waiters_without_losing_order() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, 0b01).unwrap();
    table.enqueue(k, 2, 0b10).unwrap();
    table.enqueue(k, 3, 0b01).unwrap();
    assert_eq!(pids(&table.wake(k, 1, 0b10)), vec![2]);
    assert_eq!(pids(&table.wake(k, 10, 0b01)), vec![1, 3]);
}

#[test]
fn match_any_wakes_every_bitset() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    for (pid, bits) in [(1, 0x1), (2, 0x8000_0000), (3, 0xf0f0)] {
        table.enqueue(k, pid, bits).unwrap();
    }
    assert_eq!(pids(&table.wake(k, 10, FUTEX_BITSET_MATCH_ANY)), vec![1, 2, 3]);
}

#[test]
fn bitset_for_validates_zero_only_for_bitset_commands() {
    assert_eq!(bitset_for(FUTEX_WAIT, 0), Ok(FUTEX_BITSET_MATCH_ANY));
    assert_eq!(bitset_for(FUTEX_WAKE, 0), Ok(FUTEX_BITSET_MATCH_ANY));
    assert_eq!(bitset_for(FUTEX_WAIT_BITSET, 0), Err(FutexError::BadBitset));
    assert_eq!(bitset_for(FUTEX_WAKE_BITSET, 0), Err(FutexError::BadBitset));
    assert_eq!(bitset_for(FUTEX_WAIT_BITSET, 0x4), Ok(0x4));
    assert_eq!(bitset_for(FUTEX_WAKE_BITSET, 0xffff_ffff), Ok(0xffff_ffff));
}

#[test]
fn requeue_wakes_then_moves_the_rest() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    let dst = key(SPACE_A, OTHER);
    for pid in 1..=6 {
        table.enqueue(src, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    let result = table.requeue(src, dst, 1, 3);
    assert_eq!(pids(&result.woken), vec![1]);
    assert_eq!(result.moved, 3);
    assert_eq!(result.total(), 4);
    assert_eq!(table.waiting_on(src), 2);
    assert_eq!(table.waiting_on(dst), 3);
    assert_eq!(pids(&table.wake(dst, 10, FUTEX_BITSET_MATCH_ANY)), vec![2, 3, 4]);
    assert_eq!(pids(&table.wake(src, 10, FUTEX_BITSET_MATCH_ANY)), vec![5, 6]);
}

#[test]
fn requeue_appends_behind_existing_target_waiters() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    let dst = key(SPACE_A, OTHER);
    table.enqueue(dst, 90, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(src, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(src, 2, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.requeue(src, dst, 0, 10);
    assert_eq!(pids(&table.wake(dst, 10, FUTEX_BITSET_MATCH_ANY)), vec![90, 1, 2]);
}

#[test]
fn requeue_preserves_waiter_bitsets() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    let dst = key(SPACE_A, OTHER);
    table.enqueue(src, 1, 0b01).unwrap();
    table.enqueue(src, 2, 0b10).unwrap();
    table.requeue(src, dst, 0, 2);
    assert_eq!(pids(&table.wake(dst, 10, 0b10)), vec![2]);
    assert_eq!(pids(&table.wake(dst, 10, 0b01)), vec![1]);
}

#[test]
fn requeue_with_fewer_waiters_than_limits() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    let dst = key(SPACE_A, OTHER);
    table.enqueue(src, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    let result = table.requeue(src, dst, 5, 5);
    assert_eq!(pids(&result.woken), vec![1]);
    assert_eq!(result.moved, 0);
    assert!(table.is_empty());
}

#[test]
fn requeue_to_the_same_key_only_wakes() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    for pid in 1..=3 {
        table.enqueue(src, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    let result = table.requeue(src, src, 1, 10);
    assert_eq!(result.total(), 1);
    assert_eq!(table.waiting_on(src), 2);
}

#[test]
fn requeue_zero_limits_do_nothing() {
    let mut table = FutexTable::new();
    let src = key(SPACE_A, WORD);
    table.enqueue(src, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    let result = table.requeue(src, key(SPACE_A, OTHER), 0, 0);
    assert_eq!(result.total(), 0);
    assert_eq!(table.waiting_on(src), 1);
}

#[test]
fn remove_cleans_up_after_timeout_or_signal() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(k, 2, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert!(table.remove(1));
    assert!(!table.remove(1));
    assert!(!table.contains(1));
    assert_eq!(pids(&table.wake(k, 10, FUTEX_BITSET_MATCH_ANY)), vec![2]);
}

#[test]
fn a_task_cannot_wait_twice() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(
        table.enqueue(key(SPACE_A, OTHER), 1, FUTEX_BITSET_MATCH_ANY),
        Err(FutexError::AlreadyWaiting)
    );
    assert_eq!(table.len(), 1);
}

#[test]
fn table_capacity_matches_the_process_table() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    for pid in 0..32 {
        table.enqueue(k, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    assert_eq!(table.enqueue(k, 99, FUTEX_BITSET_MATCH_ANY), Err(FutexError::Full));
    assert_eq!(table.wake(k, usize::MAX, FUTEX_BITSET_MATCH_ANY).len(), 32);
    assert!(table.is_empty());
    table.enqueue(k, 99, FUTEX_BITSET_MATCH_ANY).unwrap();
}

#[test]
fn removing_from_the_middle_keeps_order_and_slots_reusable() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    for pid in 1..=5 {
        table.enqueue(k, pid, FUTEX_BITSET_MATCH_ANY).unwrap();
    }
    table.remove(3);
    table.enqueue(k, 9, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(pids(&table.wake(k, 10, FUTEX_BITSET_MATCH_ANY)), vec![1, 2, 4, 5, 9]);
}

#[test]
fn parse_op_splits_command_and_flags() {
    let plain = parse_op(FUTEX_WAIT).unwrap();
    assert_eq!((plain.cmd, plain.private, plain.realtime), (FUTEX_WAIT, false, false));
    let private = parse_op(FUTEX_WAKE | FUTEX_PRIVATE_FLAG).unwrap();
    assert_eq!((private.cmd, private.private), (FUTEX_WAKE, true));
    let realtime = parse_op(FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME).unwrap();
    assert_eq!(
        (realtime.cmd, realtime.private, realtime.realtime),
        (FUTEX_WAIT_BITSET, true, true)
    );
}

#[test]
fn parse_op_rejects_stray_bits_and_misplaced_clock_flag() {
    assert!(parse_op(0x200).is_none());
    assert!(parse_op(1 << 31).is_none());
    assert!(parse_op(FUTEX_WAIT | FUTEX_CLOCK_REALTIME).is_none());
    assert!(parse_op(FUTEX_WAKE | FUTEX_CLOCK_REALTIME).is_none());
}

#[test]
fn count_arguments_are_signed_ints() {
    assert_eq!(count_arg(0), 0);
    assert_eq!(count_arg(1), 1);
    assert_eq!(count_arg(i32::MAX as u64), i32::MAX as usize);
    assert_eq!(count_arg(0xffff_ffff), 0);
    assert_eq!(count_arg((-5i64) as u64), 0);
    assert_eq!(count_arg(0x1_0000_0003), 3);
}

#[test]
fn deadlines_are_relative_for_wait_and_absolute_for_bitset() {
    assert_eq!(wait_deadline(false, 100, 0), 100);
    assert_eq!(wait_deadline(false, 100, 10), 101);
    assert_eq!(wait_deadline(false, 100, 11), 102);
    assert_eq!(wait_deadline(false, 100, 1000), 200);
    assert_eq!(wait_deadline(true, 100, 1000), 100);
    assert_eq!(wait_deadline(true, 100, 5), 1);
    assert_eq!(wait_deadline(false, u64::MAX, 1000), u64::MAX);
}

#[test]
fn wait_outcome_prioritises_wakeup_then_signal_then_timeout() {
    assert_eq!(wait_outcome(false, true, true), WaitOutcome::Woken);
    assert_eq!(wait_outcome(false, false, false), WaitOutcome::Woken);
    assert_eq!(wait_outcome(true, true, true), WaitOutcome::Interrupted);
    assert_eq!(wait_outcome(true, false, true), WaitOutcome::TimedOut);
    assert_eq!(wait_outcome(true, false, false), WaitOutcome::Sleep);
}

#[test]
fn wakeup_between_enqueue_and_sleep_is_not_lost() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(pids(&table.wake(k, 1, FUTEX_BITSET_MATCH_ANY)), vec![1]);
    assert_eq!(
        wait_outcome(table.contains(1), false, false),
        WaitOutcome::Woken,
        "the waiter must see the wakeup instead of going to sleep"
    );
}

#[test]
fn timeout_cleanup_leaves_no_stale_waiter() {
    let mut table = FutexTable::new();
    let k = key(SPACE_A, WORD);
    table.enqueue(k, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    assert_eq!(wait_outcome(table.contains(1), false, true), WaitOutcome::TimedOut);
    assert!(table.remove(1));
    assert!(table.wake(k, 10, FUTEX_BITSET_MATCH_ANY).is_empty());
}

#[test]
fn joiner_wake_through_clear_child_tid_address() {
    let mut table = FutexTable::new();
    let tid_word = key(SPACE_A, 0x80_0000_8000);
    table.enqueue(tid_word, 1, FUTEX_BITSET_MATCH_ANY).unwrap();
    table.enqueue(key(SPACE_A, 0x80_0000_8004), 2, FUTEX_BITSET_MATCH_ANY).unwrap();
    let woken = table.wake(tid_word, 1, FUTEX_BITSET_MATCH_ANY);
    assert_eq!(pids(&woken), vec![1]);
    assert!(table.contains(2));
}
