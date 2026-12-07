use core::mem::size_of;
use hosttest::fs::poll::{
    fdset_bytes, fdset_isset, fdset_set, ms_to_ticks, timespec_to_ms, timeval_to_ms, FdSet,
    PollFd, TimeSpec, TimeVal, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, POLLPRI, POLLRDNORM,
    POLLWRNORM,
};

#[test]
fn pollfd_size_is_8() {
    assert_eq!(size_of::<PollFd>(), 8);
}

#[test]
fn timespec_size_is_16() {
    assert_eq!(size_of::<TimeSpec>(), 16);
}

#[test]
fn timeval_size_is_16() {
    assert_eq!(size_of::<TimeVal>(), 16);
}

#[test]
fn poll_constants_match_linux() {
    assert_eq!(POLLIN, 0x0001);
    assert_eq!(POLLPRI, 0x0002);
    assert_eq!(POLLOUT, 0x0004);
    assert_eq!(POLLERR, 0x0008);
    assert_eq!(POLLHUP, 0x0010);
    assert_eq!(POLLNVAL, 0x0020);
    assert_eq!(POLLRDNORM, 0x0040);
    assert_eq!(POLLWRNORM, 0x0100);
}

#[test]
fn ms_to_ticks_ceiling() {
    assert_eq!(ms_to_ticks(0, 100), 0);
    assert_eq!(ms_to_ticks(10, 100), 1);
    assert_eq!(ms_to_ticks(11, 100), 2);
    assert_eq!(ms_to_ticks(1000, 100), 100);
    assert_eq!(ms_to_ticks(1, 100), 1);
    assert_eq!(ms_to_ticks(9, 100), 1);
}

#[test]
fn timespec_to_ms_valid() {
    let ts = TimeSpec { tv_sec: 1, tv_nsec: 500_000_000 };
    assert_eq!(timespec_to_ms(&ts), Some(1500));
}

#[test]
fn timespec_to_ms_zero() {
    let ts = TimeSpec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(timespec_to_ms(&ts), Some(0));
}

#[test]
fn timespec_to_ms_invalid_neg_sec() {
    let ts = TimeSpec { tv_sec: -1, tv_nsec: 0 };
    assert_eq!(timespec_to_ms(&ts), None);
}

#[test]
fn timespec_to_ms_invalid_neg_nsec() {
    let ts = TimeSpec { tv_sec: 0, tv_nsec: -1 };
    assert_eq!(timespec_to_ms(&ts), None);
}

#[test]
fn timespec_to_ms_invalid_nsec_overflow() {
    let ts = TimeSpec { tv_sec: 0, tv_nsec: 1_000_000_000 };
    assert_eq!(timespec_to_ms(&ts), None);
}

#[test]
fn timespec_to_ms_nsec_ceiling() {
    let ts = TimeSpec { tv_sec: 0, tv_nsec: 1 };
    assert_eq!(timespec_to_ms(&ts), Some(1));
}

#[test]
fn timeval_to_ms_valid() {
    let tv = TimeVal { tv_sec: 2, tv_usec: 500_000 };
    assert_eq!(timeval_to_ms(&tv), Some(2500));
}

#[test]
fn timeval_to_ms_invalid_neg() {
    let tv = TimeVal { tv_sec: -1, tv_usec: 0 };
    assert_eq!(timeval_to_ms(&tv), None);
}

#[test]
fn timeval_to_ms_invalid_usec_overflow() {
    let tv = TimeVal { tv_sec: 0, tv_usec: 1_000_000 };
    assert_eq!(timeval_to_ms(&tv), None);
}

#[test]
fn fdset_isset_basic() {
    let mut set: FdSet = 0;
    assert!(!fdset_isset(set, 0));
    fdset_set(&mut set, 0);
    assert!(fdset_isset(set, 0));
    assert!(!fdset_isset(set, 1));
}

#[test]
fn fdset_set_multiple() {
    let mut set: FdSet = 0;
    fdset_set(&mut set, 3);
    fdset_set(&mut set, 63);
    assert!(fdset_isset(set, 3));
    assert!(fdset_isset(set, 63));
    assert!(!fdset_isset(set, 2));
    assert!(!fdset_isset(set, 62));
}

#[test]
fn fdset_isset_out_of_range_is_false() {
    let set: FdSet = u64::MAX;
    assert!(!fdset_isset(set, 64));
    assert!(!fdset_isset(set, 100));
}

#[test]
fn fdset_bytes_zero() {
    assert_eq!(fdset_bytes(0), 0);
}

#[test]
fn fdset_bytes_one_to_64() {
    assert_eq!(fdset_bytes(1), 8);
    assert_eq!(fdset_bytes(64), 8);
}

#[test]
fn fdset_set_ignores_out_of_range() {
    let mut set: FdSet = 0;
    fdset_set(&mut set, 64);
    assert_eq!(set, 0);
}
