use core::mem::size_of;

pub const POLLIN: i16 = 0x0001;
pub const POLLPRI: i16 = 0x0002;
pub const POLLOUT: i16 = 0x0004;
pub const POLLERR: i16 = 0x0008;
pub const POLLHUP: i16 = 0x0010;
pub const POLLNVAL: i16 = 0x0020;
pub const POLLRDNORM: i16 = 0x0040;
pub const POLLWRNORM: i16 = 0x0100;

pub const READ_EVENTS: i16 = POLLIN | POLLRDNORM | POLLHUP | POLLERR;
pub const WRITE_EVENTS: i16 = POLLOUT | POLLWRNORM | POLLERR;
pub const EXCEPT_EVENTS: i16 = POLLPRI;

pub const MAX_POLL_FDS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

const _: () = assert!(size_of::<PollFd>() == 8);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TimeSpec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

const _: () = assert!(size_of::<TimeSpec>() == 16);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TimeVal {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

const _: () = assert!(size_of::<TimeVal>() == 16);

pub type FdSet = u64;

pub fn fdset_isset(set: FdSet, fd: u32) -> bool {
    fd < 64 && (set >> fd) & 1 != 0
}

pub fn fdset_set(set: &mut FdSet, fd: u32) {
    if fd < 64 {
        *set |= 1u64 << fd;
    }
}

pub fn fdset_bytes(nfds: u32) -> usize {
    if nfds == 0 {
        0
    } else {
        ((nfds as usize + 63) / 64) * 8
    }
}

pub fn ms_to_ticks(ms: u64, hz: u64) -> u64 {
    (ms * hz + 999) / 1000
}

pub fn timespec_to_ms(ts: &TimeSpec) -> Option<i64> {
    if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1_000_000_000 {
        return None;
    }
    let ms = ts
        .tv_sec
        .saturating_mul(1000)
        .saturating_add((ts.tv_nsec + 999_999) / 1_000_000);
    Some(ms)
}

pub fn timeval_to_ms(tv: &TimeVal) -> Option<i64> {
    if tv.tv_sec < 0 || tv.tv_usec < 0 || tv.tv_usec >= 1_000_000 {
        return None;
    }
    let ms = tv
        .tv_sec
        .saturating_mul(1000)
        .saturating_add((tv.tv_usec + 999) / 1000);
    Some(ms)
}
