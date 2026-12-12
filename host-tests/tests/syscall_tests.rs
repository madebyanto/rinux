use core::mem::size_of;

use hosttest::syscall_abi::{
    classify, errno, validate_open_flags, KernelSigAction, OpenAccess, Syscall, E2BIG, EBADF,
    EBUSY, ECHILD, EEXIST, EFAULT, EINTR, EINVAL, ELOOP, ENOMEM, ENOSYS, ENOENT, ENOTEMPTY,
    EOPNOTSUPP, EPERM, EROFS, ESRCH, ENOTTY, F_DUPFD, F_DUPFD_CLOEXEC, F_GETFD, F_GETFL,
    F_SETFD, F_SETFL, FD_CLOEXEC, O_ACCMODE, O_APPEND, O_CLOEXEC, O_CREAT, O_DSYNC, O_EXCL,
    O_NOFOLLOW, O_NONBLOCK, O_RDONLY, O_RDWR, O_SYNC, O_TRUNC, O_WRONLY, SIGSET_SIZE, SYS_BRK,
    SYS_CLONE, SYS_CLOSE, SYS_DUP, SYS_DUP2, SYS_DUP3, SYS_EXECVE, SYS_EXIT, SYS_FCNTL, SYS_FORK,
    SYS_FTRUNCATE, SYS_GETPID, SYS_GETPGID, SYS_GETSID, SYS_IOCTL, SYS_KILL, SYS_LINK,
    SYS_LSEEK, SYS_LSTAT, SYS_MKDIR, SYS_MMAP, SYS_MPROTECT, SYS_MUNMAP, SYS_OPEN, SYS_PIPE,
    SYS_POLL, SYS_PPOLL, SYS_PSELECT6, SYS_READ, SYS_READLINK, SYS_RENAME, SYS_RMDIR,
    SYS_RT_SIGACTION, SYS_RT_SIGPROCMASK, SYS_RT_SIGRETURN, SYS_SELECT, SYS_SETPGID, SYS_SETSID,
    SYS_STAT, SYS_SYMLINK, SYS_SYNC, SYS_TRUNCATE, SYS_UNLINK, SYS_WAITPID, SYS_WRITE,
    SYS_MOUNT, SYS_UMOUNT2, EXDEV, ENODEV, MNT_DETACH,
    SYS_UMASK, SYS_GETUID, SYS_GETGID, SYS_SETUID, SYS_SETGID, SYS_GETEUID, SYS_GETEGID,
    SYS_SETREUID, SYS_SETREGID,
    SYS_ACCESS, SYS_FACCESSAT, SYS_FACCESSAT2, F_OK, X_OK, W_OK, R_OK, AT_FDCWD,
    AT_SYMLINK_NOFOLLOW, AT_EACCESS, EACCES,
    SYS_CHMOD, SYS_FCHMOD, SYS_CHOWN, SYS_FCHOWN, SYS_LCHOWN, SYS_FCHOWNAT, SYS_FCHMODAT,
    SYS_UTIMENSAT, AT_EMPTY_PATH, UTIME_NOW, UTIME_OMIT,
    SYS_ARCH_PRCTL, SYS_GETTID, ARCH_SET_FS, ARCH_GET_FS,
    SYS_EXIT_GROUP, SYS_SET_TID_ADDRESS, SYS_TGKILL, SYS_TKILL, SYS_FUTEX, ETIMEDOUT,
    FUTEX_CMD_MASK, FUTEX_WAIT, FUTEX_WAKE, FUTEX_FD, FUTEX_REQUEUE, FUTEX_CMP_REQUEUE,
    FUTEX_WAKE_OP, FUTEX_LOCK_PI, FUTEX_UNLOCK_PI, FUTEX_TRYLOCK_PI, FUTEX_WAIT_BITSET,
    FUTEX_WAKE_BITSET, FUTEX_PRIVATE_FLAG, FUTEX_CLOCK_REALTIME, FUTEX_BITSET_MATCH_ANY,
    SYS_FSTAT, SYS_SOCKET, SYS_CONNECT, SYS_ACCEPT, SYS_SENDTO, SYS_RECVFROM, SYS_SHUTDOWN,
    SYS_BIND, SYS_LISTEN, SYS_GETSOCKNAME, SYS_GETPEERNAME, SYS_SOCKETPAIR, SYS_ACCEPT4,
    AF_UNIX, AF_LOCAL, AF_INET, SOCK_STREAM, SOCK_DGRAM, SOCK_SEQPACKET, SOCK_NONBLOCK,
    SOCK_CLOEXEC, SOCK_TYPE_MASK, SHUT_RD, SHUT_WR, SHUT_RDWR, MSG_PEEK, MSG_DONTWAIT,
    MSG_NOSIGNAL, EAFNOSUPPORT, EADDRINUSE, EADDRNOTAVAIL, ENOTCONN, ECONNREFUSED, EISCONN,
    EPROTONOSUPPORT, ESOCKTNOSUPPORT, ENOTSOCK, EMSGSIZE, S_IFMT, S_IFSOCK, S_IFIFO, S_IFCHR,
};

#[test]
fn classifies_linux_syscall_numbers() {
    assert_eq!(classify(SYS_READ), Some(Syscall::Read));
    assert_eq!(classify(SYS_WRITE), Some(Syscall::Write));
    assert_eq!(classify(SYS_OPEN), Some(Syscall::Open));
    assert_eq!(classify(SYS_CLOSE), Some(Syscall::Close));
    assert_eq!(classify(SYS_STAT), Some(Syscall::Stat));
    assert_eq!(classify(SYS_LSEEK), Some(Syscall::Lseek));
    assert_eq!(classify(SYS_MMAP), Some(Syscall::Mmap));
    assert_eq!(classify(SYS_MPROTECT), Some(Syscall::Mprotect));
    assert_eq!(classify(SYS_MUNMAP), Some(Syscall::Munmap));
    assert_eq!(classify(SYS_BRK), Some(Syscall::Brk));
    assert_eq!(classify(SYS_RT_SIGACTION), Some(Syscall::RtSigaction));
    assert_eq!(classify(SYS_RT_SIGPROCMASK), Some(Syscall::RtSigprocmask));
    assert_eq!(classify(SYS_RT_SIGRETURN), Some(Syscall::RtSigreturn));
    assert_eq!(classify(SYS_PIPE), Some(Syscall::Pipe));
    assert_eq!(classify(SYS_DUP), Some(Syscall::Dup));
    assert_eq!(classify(SYS_DUP2), Some(Syscall::Dup2));
    assert_eq!(classify(SYS_DUP3), Some(Syscall::Dup3));
    assert_eq!(classify(SYS_FCNTL), Some(Syscall::Fcntl));
    assert_eq!(classify(SYS_FORK), Some(Syscall::Fork));
    assert_eq!(classify(SYS_EXECVE), Some(Syscall::Execve));
    assert_eq!(classify(SYS_WAITPID), Some(Syscall::WaitPid));
    assert_eq!(classify(SYS_KILL), Some(Syscall::Kill));
    assert_eq!(classify(SYS_GETPID), Some(Syscall::GetPid));
    assert_eq!(classify(SYS_TRUNCATE), Some(Syscall::Truncate));
    assert_eq!(classify(SYS_FTRUNCATE), Some(Syscall::Ftruncate));
    assert_eq!(classify(SYS_RENAME), Some(Syscall::Rename));
    assert_eq!(classify(SYS_MKDIR), Some(Syscall::Mkdir));
    assert_eq!(classify(SYS_RMDIR), Some(Syscall::Rmdir));
    assert_eq!(classify(SYS_LINK), Some(Syscall::Link));
    assert_eq!(classify(SYS_UNLINK), Some(Syscall::Unlink));
    assert_eq!(classify(SYS_SYMLINK), Some(Syscall::Symlink));
    assert_eq!(classify(SYS_READLINK), Some(Syscall::Readlink));
    assert_eq!(classify(SYS_LSTAT), Some(Syscall::Lstat));
    assert_eq!(classify(SYS_SYNC), Some(Syscall::Sync));
    assert_eq!(classify(SYS_EXIT), Some(Syscall::Exit));
    assert_eq!(classify(SYS_IOCTL), Some(Syscall::Ioctl));
    assert_eq!(classify(SYS_SETPGID), Some(Syscall::SetPgid));
    assert_eq!(classify(SYS_GETPGID), Some(Syscall::GetPgid));
    assert_eq!(classify(SYS_SETSID), Some(Syscall::SetSid));
    assert_eq!(classify(SYS_GETSID), Some(Syscall::GetSid));
    assert_eq!(classify(SYS_POLL), Some(Syscall::Poll));
    assert_eq!(classify(SYS_SELECT), Some(Syscall::Select));
    assert_eq!(classify(SYS_PPOLL), Some(Syscall::Ppoll));
    assert_eq!(classify(SYS_PSELECT6), Some(Syscall::Pselect6));
}

#[test]
fn validates_open_flags_and_access_modes() {
    assert_eq!(validate_open_flags(O_RDONLY), Some(OpenAccess::ReadOnly));
    assert_eq!(validate_open_flags(O_WRONLY), Some(OpenAccess::WriteOnly));
    assert_eq!(validate_open_flags(O_RDWR), Some(OpenAccess::ReadWrite));
    assert_eq!(validate_open_flags(O_ACCMODE), None);
    assert_eq!(validate_open_flags(0o200000), None);

    let flags = O_RDWR | O_CREAT | O_EXCL | O_TRUNC | O_APPEND | O_CLOEXEC | O_NONBLOCK | O_NOFOLLOW;
    assert_eq!(validate_open_flags(flags), Some(OpenAccess::ReadWrite));
    assert_eq!(
        validate_open_flags(O_WRONLY | O_APPEND),
        Some(OpenAccess::WriteOnly)
    );
    assert_eq!(
        validate_open_flags(O_RDWR | O_SYNC | O_DSYNC),
        Some(OpenAccess::ReadWrite)
    );
    assert!(OpenAccess::ReadOnly.readable());
    assert!(!OpenAccess::ReadOnly.writable());
    assert!(OpenAccess::WriteOnly.writable());
    assert!(OpenAccess::ReadWrite.readable() && OpenAccess::ReadWrite.writable());
}

#[test]
fn descriptor_syscalls_and_fcntl_commands_use_linux_values() {
    assert_eq!(SYS_DUP, 32);
    assert_eq!(SYS_DUP2, 33);
    assert_eq!(SYS_FCNTL, 72);
    assert_eq!(SYS_DUP3, 292);

    assert_eq!(FD_CLOEXEC, 1);
    assert_eq!(F_DUPFD, 0);
    assert_eq!(F_GETFD, 1);
    assert_eq!(F_SETFD, 2);
    assert_eq!(F_GETFL, 3);
    assert_eq!(F_SETFL, 4);
    assert_eq!(F_DUPFD_CLOEXEC, 1030);
    assert_eq!(O_CLOEXEC, 0o2000000);
    assert_eq!(O_NONBLOCK, 0o4000);
}

#[test]
fn brk_uses_the_linux_number() {
    assert_eq!(SYS_BRK, 12);
}

#[test]
fn memory_mapping_syscalls_use_the_linux_numbers() {
    assert_eq!(SYS_MMAP, 9);
    assert_eq!(SYS_MPROTECT, 10);
    assert_eq!(SYS_MUNMAP, 11);
    assert_eq!(ENOMEM, 12);
}

#[test]
fn truncate_and_sync_use_linux_numbers() {
    assert_eq!(SYS_TRUNCATE, 76);
    assert_eq!(SYS_FTRUNCATE, 77);
    assert_eq!(SYS_SYNC, 162);
    assert_eq!(O_TRUNC, 0o1000);
    assert_eq!(O_APPEND, 0o2000);
    assert_eq!(EEXIST, 17);
    assert_eq!(EOPNOTSUPP, 95);
}

#[test]
fn namespace_syscalls_use_linux_numbers_and_errnos() {
    assert_eq!(SYS_RENAME, 82);
    assert_eq!(SYS_MKDIR, 83);
    assert_eq!(SYS_RMDIR, 84);
    assert_eq!(SYS_LINK, 86);
    assert_eq!(SYS_UNLINK, 87);
    assert_eq!(SYS_SYMLINK, 88);
    assert_eq!(SYS_READLINK, 89);
    assert_eq!(SYS_LSTAT, 6);
    assert_eq!(EBUSY, 16);
    assert_eq!(ENOTEMPTY, 39);
    assert_eq!(ELOOP, 40);
    assert_eq!(O_NOFOLLOW, 0o400000);
    assert_eq!(errno(ENOTEMPTY), (-(ENOTEMPTY as i64)) as u64);
    assert_eq!(errno(EBUSY), (-(EBUSY as i64)) as u64);
    assert_eq!(errno(ELOOP), (-(ELOOP as i64)) as u64);
}

#[test]
fn rejects_unknown_syscall_numbers() {
    assert_eq!(classify(54), None);
    assert_eq!(classify(58), None);
    assert_eq!(classify(100), None);
    assert_eq!(classify(u64::MAX), None);
}

#[test]
fn kernel_sigaction_matches_the_linux_abi() {
    assert_eq!(size_of::<KernelSigAction>(), 32);
    assert_eq!(SIGSET_SIZE, 8);
    assert_eq!(SYS_RT_SIGACTION, 13);
    assert_eq!(SYS_RT_SIGPROCMASK, 14);
    assert_eq!(SYS_RT_SIGRETURN, 15);
    assert_eq!(SYS_KILL, 62);
}

#[test]
fn enotty_is_25() {
    assert_eq!(ENOTTY, 25);
    assert_eq!(errno(ENOTTY), (-(ENOTTY as i64)) as u64);
}

#[test]
fn ioctl_syscall_number_is_16() {
    assert_eq!(SYS_IOCTL, 16);
}

#[test]
fn process_group_syscall_numbers() {
    assert_eq!(SYS_SETPGID, 109);
    assert_eq!(SYS_GETPGID, 121);
    assert_eq!(SYS_SETSID, 112);
    assert_eq!(SYS_GETSID, 124);
}

#[test]
fn poll_select_syscall_numbers() {
    assert_eq!(SYS_POLL, 7);
    assert_eq!(SYS_SELECT, 23);
    assert_eq!(SYS_PPOLL, 271);
    assert_eq!(SYS_PSELECT6, 270);
}

#[test]
fn errno_encodes_negative_values() {
    assert_eq!(errno(EBADF), (-(EBADF as i64)) as u64);
    assert_eq!(errno(EFAULT), (-(EFAULT as i64)) as u64);
    assert_eq!(errno(EINVAL), (-(EINVAL as i64)) as u64);
    assert_eq!(errno(ENOSYS), (-(ENOSYS as i64)) as u64);
    assert_eq!(errno(ESRCH), (-(ESRCH as i64)) as u64);
    assert_eq!(errno(ENOENT), (-(ENOENT as i64)) as u64);
    assert_eq!(errno(EROFS), (-(EROFS as i64)) as u64);
    assert_eq!(errno(E2BIG), (-(E2BIG as i64)) as u64);
    assert_eq!(errno(ECHILD), (-(ECHILD as i64)) as u64);
    assert_eq!(errno(ENOMEM), (-(ENOMEM as i64)) as u64);
    assert_eq!(errno(EPERM), (-(EPERM as i64)) as u64);
    assert_eq!(errno(EINTR), (-(EINTR as i64)) as u64);
    assert_eq!(errno(EBADF) & (1 << 63), 1 << 63);
}

#[test]
fn mount_umount_syscall_numbers() {
    assert_eq!(SYS_MOUNT, 165);
    assert_eq!(SYS_UMOUNT2, 166);
    assert_eq!(MNT_DETACH, 2);
    assert_eq!(EXDEV, 18);
    assert_eq!(ENODEV, 19);
    assert_eq!(classify(SYS_MOUNT), Some(Syscall::Mount));
    assert_eq!(classify(SYS_UMOUNT2), Some(Syscall::Umount2));
}

#[test]
fn credential_syscall_numbers() {
    assert_eq!(SYS_UMASK, 95);
    assert_eq!(SYS_GETUID, 102);
    assert_eq!(SYS_GETGID, 104);
    assert_eq!(SYS_SETUID, 105);
    assert_eq!(SYS_SETGID, 106);
    assert_eq!(SYS_GETEUID, 107);
    assert_eq!(SYS_GETEGID, 108);
    assert_eq!(SYS_SETREUID, 113);
    assert_eq!(SYS_SETREGID, 114);
    assert_eq!(classify(SYS_UMASK), Some(Syscall::Umask));
    assert_eq!(classify(SYS_GETUID), Some(Syscall::GetUid));
    assert_eq!(classify(SYS_GETGID), Some(Syscall::GetGid));
    assert_eq!(classify(SYS_SETUID), Some(Syscall::SetUid));
    assert_eq!(classify(SYS_SETGID), Some(Syscall::SetGid));
    assert_eq!(classify(SYS_GETEUID), Some(Syscall::GetEuid));
    assert_eq!(classify(SYS_GETEGID), Some(Syscall::GetEgid));
    assert_eq!(classify(SYS_SETREUID), Some(Syscall::SetReuid));
    assert_eq!(classify(SYS_SETREGID), Some(Syscall::SetRegid));
}

#[test]
fn access_syscall_numbers() {
    assert_eq!(SYS_ACCESS, 21);
    assert_eq!(SYS_FACCESSAT, 269);
    assert_eq!(SYS_FACCESSAT2, 439);
    assert_eq!(F_OK, 0);
    assert_eq!(X_OK, 1);
    assert_eq!(W_OK, 2);
    assert_eq!(R_OK, 4);
    assert_eq!(AT_FDCWD, -100);
    assert_eq!(AT_SYMLINK_NOFOLLOW, 0x100);
    assert_eq!(AT_EACCESS, 0x200);
    assert_eq!(EACCES, 13);
    assert_eq!(classify(SYS_ACCESS), Some(Syscall::Access));
    assert_eq!(classify(SYS_FACCESSAT), Some(Syscall::Faccessat));
    assert_eq!(classify(SYS_FACCESSAT2), Some(Syscall::Faccessat2));
}

#[test]
fn metadata_syscall_numbers() {
    assert_eq!(SYS_CHMOD, 90);
    assert_eq!(SYS_FCHMOD, 91);
    assert_eq!(SYS_CHOWN, 92);
    assert_eq!(SYS_FCHOWN, 93);
    assert_eq!(SYS_LCHOWN, 94);
    assert_eq!(SYS_FCHOWNAT, 260);
    assert_eq!(SYS_FCHMODAT, 268);
    assert_eq!(SYS_UTIMENSAT, 280);
    assert_eq!(AT_EMPTY_PATH, 0x1000);
    assert_eq!(UTIME_NOW, (1 << 30) - 1);
    assert_eq!(UTIME_OMIT, (1 << 30) - 2);
    assert_eq!(classify(SYS_CHMOD), Some(Syscall::Chmod));
    assert_eq!(classify(SYS_FCHMOD), Some(Syscall::Fchmod));
    assert_eq!(classify(SYS_CHOWN), Some(Syscall::Chown));
    assert_eq!(classify(SYS_FCHOWN), Some(Syscall::Fchown));
    assert_eq!(classify(SYS_LCHOWN), Some(Syscall::Lchown));
    assert_eq!(classify(SYS_FCHOWNAT), Some(Syscall::Fchownat));
    assert_eq!(classify(SYS_FCHMODAT), Some(Syscall::Fchmodat));
    assert_eq!(classify(SYS_UTIMENSAT), Some(Syscall::Utimensat));
}

#[test]
fn classifies_thread_syscalls() {
    assert_eq!(SYS_ARCH_PRCTL, 158);
    assert_eq!(SYS_GETTID, 186);
    assert_eq!(ARCH_SET_FS, 0x1002);
    assert_eq!(ARCH_GET_FS, 0x1003);
    assert_eq!(classify(SYS_ARCH_PRCTL), Some(Syscall::ArchPrctl));
    assert_eq!(classify(SYS_GETTID), Some(Syscall::GetTid));
}

#[test]
fn classifies_clone_and_thread_group_syscalls() {
    assert_eq!(SYS_CLONE, 56);
    assert_eq!(SYS_TKILL, 200);
    assert_eq!(SYS_SET_TID_ADDRESS, 218);
    assert_eq!(SYS_EXIT_GROUP, 231);
    assert_eq!(SYS_TGKILL, 234);
    assert_eq!(classify(SYS_CLONE), Some(Syscall::Clone));
    assert_eq!(classify(SYS_TKILL), Some(Syscall::Tkill));
    assert_eq!(classify(SYS_SET_TID_ADDRESS), Some(Syscall::SetTidAddress));
    assert_eq!(classify(SYS_EXIT_GROUP), Some(Syscall::ExitGroup));
    assert_eq!(classify(SYS_TGKILL), Some(Syscall::Tgkill));
}

#[test]
fn classifies_futex_and_defines_its_constants() {
    assert_eq!(SYS_FUTEX, 202);
    assert_eq!(classify(SYS_FUTEX), Some(Syscall::Futex));
    assert_eq!(ETIMEDOUT, 110);
    assert_eq!(FUTEX_CMD_MASK, 0x7f);
    assert_eq!(
        [
            FUTEX_WAIT,
            FUTEX_WAKE,
            FUTEX_FD,
            FUTEX_REQUEUE,
            FUTEX_CMP_REQUEUE,
            FUTEX_WAKE_OP,
            FUTEX_LOCK_PI,
            FUTEX_UNLOCK_PI,
            FUTEX_TRYLOCK_PI,
            FUTEX_WAIT_BITSET,
            FUTEX_WAKE_BITSET,
        ],
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    );
    assert_eq!(FUTEX_PRIVATE_FLAG, 0x80);
    assert_eq!(FUTEX_CLOCK_REALTIME, 0x100);
    assert_eq!(FUTEX_BITSET_MATCH_ANY, 0xffff_ffff);
}

#[test]
fn classifies_socket_syscalls_and_defines_their_constants() {
    let numbers = [
        (SYS_FSTAT, 5, Syscall::Fstat),
        (SYS_SOCKET, 41, Syscall::Socket),
        (SYS_CONNECT, 42, Syscall::Connect),
        (SYS_ACCEPT, 43, Syscall::Accept),
        (SYS_SENDTO, 44, Syscall::Sendto),
        (SYS_RECVFROM, 45, Syscall::Recvfrom),
        (SYS_SHUTDOWN, 48, Syscall::Shutdown),
        (SYS_BIND, 49, Syscall::Bind),
        (SYS_LISTEN, 50, Syscall::Listen),
        (SYS_GETSOCKNAME, 51, Syscall::Getsockname),
        (SYS_GETPEERNAME, 52, Syscall::Getpeername),
        (SYS_SOCKETPAIR, 53, Syscall::Socketpair),
        (SYS_ACCEPT4, 288, Syscall::Accept4),
    ];
    for (constant, number, syscall) in numbers {
        assert_eq!(constant, number);
        assert_eq!(classify(number), Some(syscall));
    }
}

#[test]
fn socket_domains_types_flags_and_errors_match_linux() {
    assert_eq!((AF_UNIX, AF_LOCAL, AF_INET), (1, 1, 2));
    assert_eq!((SOCK_STREAM, SOCK_DGRAM, SOCK_SEQPACKET), (1, 2, 5));
    assert_eq!(SOCK_TYPE_MASK, 0xf);
    assert_eq!(SOCK_NONBLOCK, 0o4000);
    assert_eq!(SOCK_CLOEXEC, 0o2000000);
    assert_eq!(SOCK_NONBLOCK, O_NONBLOCK as u64);
    assert_eq!(SOCK_CLOEXEC, O_CLOEXEC as u64);
    assert_eq!((SHUT_RD, SHUT_WR, SHUT_RDWR), (0, 1, 2));
    assert_eq!((MSG_PEEK, MSG_DONTWAIT, MSG_NOSIGNAL), (0x02, 0x40, 0x4000));
    assert_eq!(EAFNOSUPPORT, 97);
    assert_eq!(EADDRINUSE, 98);
    assert_eq!(EADDRNOTAVAIL, 99);
    assert_eq!(ENOTCONN, 107);
    assert_eq!(ECONNREFUSED, 111);
    assert_eq!(EISCONN, 106);
    assert_eq!(EPROTONOSUPPORT, 93);
    assert_eq!(ESOCKTNOSUPPORT, 94);
    assert_eq!(EOPNOTSUPP, 95);
    assert_eq!(ENOTSOCK, 88);
    assert_eq!(EMSGSIZE, 90);
    assert_eq!(S_IFSOCK | 0o777, 0o140777);
    assert_eq!((S_IFMT, S_IFIFO, S_IFCHR), (0o170000, 0o010000, 0o020000));
}

#[test]
fn defines_connection_setup_constants() {
    assert_eq!(hosttest::syscall_abi::MSG_WAITALL, 0x100);
    assert_eq!(hosttest::syscall_abi::AF_UNSPEC, 0);
    assert_eq!(hosttest::syscall_abi::ENXIO, 6);
    assert_eq!(hosttest::syscall_abi::EPROTOTYPE, 91);
    assert_eq!(hosttest::syscall_abi::EADDRINUSE, 98);
    assert_eq!(hosttest::syscall_abi::ECONNREFUSED, 111);
}
