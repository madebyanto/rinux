use core::mem::size_of;

pub const SYS_READ: u64 = 0;
pub const SYS_ACCESS: u64 = 21;
pub const SYS_FACCESSAT: u64 = 269;
pub const SYS_FACCESSAT2: u64 = 439;
pub const SYS_POLL: u64 = 7;
pub const SYS_SELECT: u64 = 23;
pub const SYS_IOCTL: u64 = 16;
pub const SYS_WRITE: u64 = 1;
pub const SYS_OPEN: u64 = 2;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_STAT: u64 = 4;
pub const SYS_LSTAT: u64 = 6;
pub const SYS_LSEEK: u64 = 8;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MPROTECT: u64 = 10;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_RT_SIGACTION: u64 = 13;
pub const SYS_RT_SIGPROCMASK: u64 = 14;
pub const SYS_RT_SIGRETURN: u64 = 15;
pub const SYS_PIPE: u64 = 22;
pub const SYS_DUP: u64 = 32;
pub const SYS_DUP2: u64 = 33;
pub const SYS_FORK: u64 = 57;
pub const SYS_EXECVE: u64 = 59;
pub const SYS_GETPID: u64 = 39;
pub const SYS_ARCH_PRCTL: u64 = 158;
pub const SYS_GETTID: u64 = 186;
pub const SYS_CLONE: u64 = 56;
pub const SYS_TKILL: u64 = 200;
pub const SYS_SET_TID_ADDRESS: u64 = 218;
pub const SYS_EXIT_GROUP: u64 = 231;
pub const SYS_TGKILL: u64 = 234;
pub const SYS_FUTEX: u64 = 202;
pub const SYS_FSTAT: u64 = 5;
pub const SYS_SOCKET: u64 = 41;
pub const SYS_CONNECT: u64 = 42;
pub const SYS_ACCEPT: u64 = 43;
pub const SYS_SENDTO: u64 = 44;
pub const SYS_RECVFROM: u64 = 45;
pub const SYS_SHUTDOWN: u64 = 48;
pub const SYS_BIND: u64 = 49;
pub const SYS_LISTEN: u64 = 50;
pub const SYS_GETSOCKNAME: u64 = 51;
pub const SYS_GETPEERNAME: u64 = 52;
pub const SYS_SOCKETPAIR: u64 = 53;
pub const SYS_ACCEPT4: u64 = 288;
#[allow(dead_code)]
pub const AF_UNSPEC: u16 = 0;
pub const AF_UNIX: u64 = 1;
#[allow(dead_code)]
pub const AF_LOCAL: u64 = 1;
#[allow(dead_code)]
pub const AF_INET: u64 = 2;
pub const SOCK_STREAM: u64 = 1;
pub const SOCK_DGRAM: u64 = 2;
#[allow(dead_code)]
pub const SOCK_SEQPACKET: u64 = 5;
pub const SOCK_TYPE_MASK: u64 = 0xf;
pub const SOCK_NONBLOCK: u64 = 0o4000;
pub const SOCK_CLOEXEC: u64 = 0o2000000;
pub const SHUT_RD: u32 = 0;
pub const SHUT_WR: u32 = 1;
pub const SHUT_RDWR: u32 = 2;
pub const MSG_PEEK: u32 = 0x02;
pub const MSG_DONTWAIT: u32 = 0x40;
pub const MSG_WAITALL: u32 = 0x100;
pub const MSG_NOSIGNAL: u32 = 0x4000;
#[allow(dead_code)]
pub const S_IFMT: u32 = 0o170000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFCHR: u32 = 0o020000;
pub const CLONE_SYSVSEM: u64 = 0x0004_0000;
pub const CLONE_DETACHED: u64 = 0x0040_0000;
pub const FUTEX_CMD_MASK: u32 = 0x7f;
pub const FUTEX_WAIT: u32 = 0;
pub const FUTEX_WAKE: u32 = 1;
pub const FUTEX_FD: u32 = 2;
pub const FUTEX_REQUEUE: u32 = 3;
pub const FUTEX_CMP_REQUEUE: u32 = 4;
pub const FUTEX_WAKE_OP: u32 = 5;
pub const FUTEX_LOCK_PI: u32 = 6;
pub const FUTEX_UNLOCK_PI: u32 = 7;
pub const FUTEX_TRYLOCK_PI: u32 = 8;
pub const FUTEX_WAIT_BITSET: u32 = 9;
pub const FUTEX_WAKE_BITSET: u32 = 10;
pub const FUTEX_PRIVATE_FLAG: u32 = 0x80;
pub const FUTEX_CLOCK_REALTIME: u32 = 0x100;
pub const FUTEX_BITSET_MATCH_ANY: u32 = 0xffff_ffff;
pub const CLONE_VM: u64 = 0x0000_0100;
pub const CLONE_FS: u64 = 0x0000_0200;
pub const CLONE_FILES: u64 = 0x0000_0400;
pub const CLONE_SIGHAND: u64 = 0x0000_0800;
pub const CLONE_PARENT: u64 = 0x0000_8000;
pub const CLONE_THREAD: u64 = 0x0001_0000;
pub const CLONE_SETTLS: u64 = 0x0008_0000;
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
pub const CSIGNAL: u64 = 0x0000_00ff;
pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;
pub const SYS_EXIT: u64 = 60;
pub const SYS_WAITPID: u64 = 61;
pub const SYS_KILL: u64 = 62;
pub const SYS_FCNTL: u64 = 72;
pub const SYS_TRUNCATE: u64 = 76;
pub const SYS_FTRUNCATE: u64 = 77;
pub const SYS_CHMOD: u64 = 90;
pub const SYS_FCHMOD: u64 = 91;
pub const SYS_CHOWN: u64 = 92;
pub const SYS_FCHOWN: u64 = 93;
pub const SYS_LCHOWN: u64 = 94;
pub const SYS_RENAME: u64 = 82;
pub const SYS_MKDIR: u64 = 83;
pub const SYS_RMDIR: u64 = 84;
pub const SYS_LINK: u64 = 86;
pub const SYS_UNLINK: u64 = 87;
pub const SYS_SYMLINK: u64 = 88;
pub const SYS_READLINK: u64 = 89;
pub const SYS_UMASK: u64 = 95;
pub const SYS_FCHOWNAT: u64 = 260;
pub const SYS_FCHMODAT: u64 = 268;
pub const SYS_UTIMENSAT: u64 = 280;
pub const SYS_GETUID: u64 = 102;
pub const SYS_GETGID: u64 = 104;
pub const SYS_SETUID: u64 = 105;
pub const SYS_SETGID: u64 = 106;
pub const SYS_GETEUID: u64 = 107;
pub const SYS_GETEGID: u64 = 108;
pub const SYS_SETREUID: u64 = 113;
pub const SYS_SETREGID: u64 = 114;
pub const SYS_SYNC: u64 = 162;
pub const SYS_DUP3: u64 = 292;
pub const SYS_SETPGID: u64 = 109;
pub const SYS_GETPGID: u64 = 121;
pub const SYS_SETSID: u64 = 112;
pub const SYS_GETSID: u64 = 124;
pub const SYS_PSELECT6: u64 = 270;
pub const SYS_PPOLL: u64 = 271;
pub const SYS_GETDENTS64: u64 = 217;
pub const SYS_MOUNT: u64 = 165;
pub const SYS_UMOUNT2: u64 = 166;

pub const MNT_DETACH: u64 = 2;

pub const F_OK: u32 = 0;
pub const X_OK: u32 = 1;
pub const W_OK: u32 = 2;
pub const R_OK: u32 = 4;

pub const AT_FDCWD: i32 = -100;
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
pub const AT_EACCESS: u32 = 0x200;
pub const AT_EMPTY_PATH: u32 = 0x1000;

pub const UTIME_NOW: i64 = (1 << 30) - 1;
pub const UTIME_OMIT: i64 = (1 << 30) - 2;

pub const EPERM: i64 = 1;
pub const ENOENT: i64 = 2;
#[allow(dead_code)]
pub const ENXIO: i64 = 6;
pub const E2BIG: i64 = 7;
pub const ENOEXEC: i64 = 8;
pub const ECHILD: i64 = 10;
pub const EAGAIN: i64 = 11;
pub const ENOMEM: i64 = 12;
pub const ESRCH: i64 = 3;
pub const EINTR: i64 = 4;
pub const EIO: i64 = 5;
pub const EBADF: i64 = 9;
pub const EACCES: i64 = 13;
pub const EFAULT: i64 = 14;
pub const EBUSY: i64 = 16;
pub const EEXIST: i64 = 17;
pub const EXDEV: i64 = 18;
pub const ENODEV: i64 = 19;
pub const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
pub const EINVAL: i64 = 22;
pub const ENFILE: i64 = 23;
pub const EMFILE: i64 = 24;
pub const EFBIG: i64 = 27;
pub const ENOSPC: i64 = 28;
pub const ENOTEMPTY: i64 = 39;
pub const ELOOP: i64 = 40;
pub const EPIPE: i64 = 32;
pub const EROFS: i64 = 30;
pub const ENAMETOOLONG: i64 = 36;
pub const ENOSYS: i64 = 38;
pub const EOPNOTSUPP: i64 = 95;
pub const ENOTTY: i64 = 25;
pub const ETIMEDOUT: i64 = 110;
pub const ENOTSOCK: i64 = 88;
pub const EMSGSIZE: i64 = 90;
pub const EPROTOTYPE: i64 = 91;
pub const EPROTONOSUPPORT: i64 = 93;
pub const ESOCKTNOSUPPORT: i64 = 94;
pub const EAFNOSUPPORT: i64 = 97;
pub const EADDRINUSE: i64 = 98;
#[allow(dead_code)]
pub const EADDRNOTAVAIL: i64 = 99;
pub const EISCONN: i64 = 106;
pub const ENOTCONN: i64 = 107;
pub const ECONNREFUSED: i64 = 111;

/// `open` flags live in the VFS layer so filesystem code can use them too.
#[allow(unused_imports)]
pub use crate::fs::fd::FD_CLOEXEC;
#[allow(unused_imports)]
pub use crate::fs::vfs::{
    O_ACCMODE, O_APPEND, O_CLOEXEC, O_CREAT, O_DSYNC, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_RDONLY,
    O_RDWR, O_SUPPORTED, O_SYNC, O_TRUNC, O_WRONLY,
};

/// `fcntl` commands supported by the descriptor layer.
pub const F_DUPFD: u64 = 0;
pub const F_GETFD: u64 = 1;
pub const F_SETFD: u64 = 2;
pub const F_GETFL: u64 = 3;
pub const F_SETFL: u64 = 4;
pub const F_DUPFD_CLOEXEC: u64 = 1030;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAccess {
    ReadOnly,
    WriteOnly,
    ReadWrite,
}

impl OpenAccess {
    #[allow(dead_code)]
    pub const fn readable(self) -> bool {
        !matches!(self, OpenAccess::WriteOnly)
    }

    pub const fn writable(self) -> bool {
        matches!(self, OpenAccess::WriteOnly | OpenAccess::ReadWrite)
    }
}

/// Validate the low 32 bits of an `open` flags argument.
pub fn validate_open_flags(flags: u32) -> Option<OpenAccess> {
    if flags & !O_SUPPORTED != 0 {
        return None;
    }
    match flags & O_ACCMODE {
        O_RDONLY => Some(OpenAccess::ReadOnly),
        O_WRONLY => Some(OpenAccess::WriteOnly),
        O_RDWR => Some(OpenAccess::ReadWrite),
        _ => None,
    }
}

/// `waitpid` option: return immediately when no child has exited.
pub const WNOHANG: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syscall {
    Read,
    Write,
    Open,
    Close,
    Stat,
    Ioctl,
    Lseek,
    Mmap,
    Mprotect,
    Munmap,
    Brk,
    RtSigaction,
    RtSigprocmask,
    RtSigreturn,
    Pipe,
    Dup,
    Dup2,
    Dup3,
    Fcntl,
    GetPid,
    Fork,
    Execve,
    WaitPid,
    Kill,
    Truncate,
    Ftruncate,
    Rename,
    Mkdir,
    Rmdir,
    Link,
    Unlink,
    Symlink,
    Readlink,
    Lstat,
    Sync,
    Exit,
    SetPgid,
    GetPgid,
    SetSid,
    GetSid,
    Poll,
    Select,
    Ppoll,
    Pselect6,
    Mount,
    Umount2,
    Getdents64,
    Umask,
    GetUid,
    GetGid,
    SetUid,
    SetGid,
    GetEuid,
    GetEgid,
    SetReuid,
    SetRegid,
    Access,
    Faccessat,
    Faccessat2,
    Chmod,
    Fchmod,
    Chown,
    Fchown,
    Lchown,
    Fchownat,
    Fchmodat,
    Utimensat,
    ArchPrctl,
    GetTid,
    Clone,
    SetTidAddress,
    ExitGroup,
    Tkill,
    Tgkill,
    Futex,
    Fstat,
    Socket,
    Connect,
    Accept,
    Sendto,
    Recvfrom,
    Shutdown,
    Bind,
    Listen,
    Getsockname,
    Getpeername,
    Socketpair,
    Accept4,
}

pub fn classify(number: u64) -> Option<Syscall> {
    match number {
        SYS_READ => Some(Syscall::Read),
        SYS_WRITE => Some(Syscall::Write),
        SYS_OPEN => Some(Syscall::Open),
        SYS_CLOSE => Some(Syscall::Close),
        SYS_STAT => Some(Syscall::Stat),
        SYS_LSTAT => Some(Syscall::Lstat),
        SYS_IOCTL => Some(Syscall::Ioctl),
        SYS_LSEEK => Some(Syscall::Lseek),
        SYS_MMAP => Some(Syscall::Mmap),
        SYS_MPROTECT => Some(Syscall::Mprotect),
        SYS_MUNMAP => Some(Syscall::Munmap),
        SYS_BRK => Some(Syscall::Brk),
        SYS_RT_SIGACTION => Some(Syscall::RtSigaction),
        SYS_RT_SIGPROCMASK => Some(Syscall::RtSigprocmask),
        SYS_RT_SIGRETURN => Some(Syscall::RtSigreturn),
        SYS_PIPE => Some(Syscall::Pipe),
        SYS_DUP => Some(Syscall::Dup),
        SYS_DUP2 => Some(Syscall::Dup2),
        SYS_DUP3 => Some(Syscall::Dup3),
        SYS_FCNTL => Some(Syscall::Fcntl),
        SYS_GETPID => Some(Syscall::GetPid),
        SYS_FORK => Some(Syscall::Fork),
        SYS_EXECVE => Some(Syscall::Execve),
        SYS_WAITPID => Some(Syscall::WaitPid),
        SYS_KILL => Some(Syscall::Kill),
        SYS_TRUNCATE => Some(Syscall::Truncate),
        SYS_FTRUNCATE => Some(Syscall::Ftruncate),
        SYS_RENAME => Some(Syscall::Rename),
        SYS_MKDIR => Some(Syscall::Mkdir),
        SYS_RMDIR => Some(Syscall::Rmdir),
        SYS_LINK => Some(Syscall::Link),
        SYS_UNLINK => Some(Syscall::Unlink),
        SYS_SYMLINK => Some(Syscall::Symlink),
        SYS_READLINK => Some(Syscall::Readlink),
        SYS_SYNC => Some(Syscall::Sync),
        SYS_EXIT => Some(Syscall::Exit),
        SYS_SETPGID => Some(Syscall::SetPgid),
        SYS_GETPGID => Some(Syscall::GetPgid),
        SYS_SETSID => Some(Syscall::SetSid),
        SYS_GETSID => Some(Syscall::GetSid),
        SYS_POLL => Some(Syscall::Poll),
        SYS_SELECT => Some(Syscall::Select),
        SYS_PPOLL => Some(Syscall::Ppoll),
        SYS_PSELECT6 => Some(Syscall::Pselect6),
        SYS_MOUNT => Some(Syscall::Mount),
        SYS_UMOUNT2 => Some(Syscall::Umount2),
        SYS_GETDENTS64 => Some(Syscall::Getdents64),
        SYS_UMASK => Some(Syscall::Umask),
        SYS_GETUID => Some(Syscall::GetUid),
        SYS_GETGID => Some(Syscall::GetGid),
        SYS_SETUID => Some(Syscall::SetUid),
        SYS_SETGID => Some(Syscall::SetGid),
        SYS_GETEUID => Some(Syscall::GetEuid),
        SYS_GETEGID => Some(Syscall::GetEgid),
        SYS_SETREUID => Some(Syscall::SetReuid),
        SYS_SETREGID => Some(Syscall::SetRegid),
        SYS_ACCESS => Some(Syscall::Access),
        SYS_FACCESSAT => Some(Syscall::Faccessat),
        SYS_FACCESSAT2 => Some(Syscall::Faccessat2),
        SYS_CHMOD => Some(Syscall::Chmod),
        SYS_FCHMOD => Some(Syscall::Fchmod),
        SYS_CHOWN => Some(Syscall::Chown),
        SYS_FCHOWN => Some(Syscall::Fchown),
        SYS_LCHOWN => Some(Syscall::Lchown),
        SYS_FCHOWNAT => Some(Syscall::Fchownat),
        SYS_FCHMODAT => Some(Syscall::Fchmodat),
        SYS_UTIMENSAT => Some(Syscall::Utimensat),
        SYS_ARCH_PRCTL => Some(Syscall::ArchPrctl),
        SYS_GETTID => Some(Syscall::GetTid),
        SYS_CLONE => Some(Syscall::Clone),
        SYS_SET_TID_ADDRESS => Some(Syscall::SetTidAddress),
        SYS_EXIT_GROUP => Some(Syscall::ExitGroup),
        SYS_TKILL => Some(Syscall::Tkill),
        SYS_TGKILL => Some(Syscall::Tgkill),
        SYS_FUTEX => Some(Syscall::Futex),
        SYS_FSTAT => Some(Syscall::Fstat),
        SYS_SOCKET => Some(Syscall::Socket),
        SYS_CONNECT => Some(Syscall::Connect),
        SYS_ACCEPT => Some(Syscall::Accept),
        SYS_SENDTO => Some(Syscall::Sendto),
        SYS_RECVFROM => Some(Syscall::Recvfrom),
        SYS_SHUTDOWN => Some(Syscall::Shutdown),
        SYS_BIND => Some(Syscall::Bind),
        SYS_LISTEN => Some(Syscall::Listen),
        SYS_GETSOCKNAME => Some(Syscall::Getsockname),
        SYS_GETPEERNAME => Some(Syscall::Getpeername),
        SYS_SOCKETPAIR => Some(Syscall::Socketpair),
        SYS_ACCEPT4 => Some(Syscall::Accept4),
        _ => None,
    }
}

/// Linux x86-64 `struct sigaction` as copied by `rt_sigaction`.
///
/// The field order is part of the kernel ABI: handler, flags, restorer, then
/// the 64-bit signal mask. Rinux accepts `sigsetsize == 8`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelSigAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

/// Width of the `sigset_t` exchanged by `rt_sigaction`/`rt_sigprocmask`.
pub const SIGSET_SIZE: usize = 8;

const _: () = assert!(size_of::<KernelSigAction>() == 32);

pub fn errno(code: i64) -> u64 {
    (-code) as u64
}
