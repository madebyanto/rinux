pub mod abi;

use crate::arch::x86_64::cpu;
use crate::arch::x86_64::frame::UserContext;
use crate::arch::x86_64::gdt;
use crate::arch::x86_64::syscall::SyscallFrame;
use crate::console;
use crate::drivers::ps2;
use crate::drivers::tty;
use crate::fs;
use crate::fs::binfmt_elf;
use crate::fs::binfmt_elf::LoadError;
use crate::fs::elf;
use crate::fs::fd::{DupOutcome, FdEntry, FdError, FD_CLOEXEC, MAX_FDS};
use crate::fs::pipe::{self, PipeDirection};
use crate::fs::poll;
use crate::fs::vfs::{File, FileType, VfsError};
use crate::mm::uaccess;
use crate::net::unix::{
    self, BlockError, Errno, SendOutcome, SocketRef, SocketType, SocketWeak, UnixAddr, UnixSocket,
    BIND_TABLE, SOCKADDR_UN_MAX,
};
use crate::mm::user_memory::MapError;
use crate::mm::vma;
use crate::proc::futex::{self, WaitOutcome};
use crate::proc::scheduler::{self, ForkError, SchedulerError, SignalError, WaitResult};
use crate::proc::signal::{
    self, SigAction, SigSet, Signal, SignalFrame, StackRange,
};
use crate::proc::thread;
use crate::proc::wait::WaitTarget;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::size_of;

const MAX_IO: usize = 4096;
const MAX_PATH_BYTES: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct UserStat {
    ino: u32,
    mode: u32,
    size: u64,
    kind: u32,
    pad: u32,
}

const _: () = assert!(size_of::<UserStat>() == 24);

#[no_mangle]
pub extern "C" fn syscall_dispatch(frame: *mut SyscallFrame) -> u64 {
    let frame = unsafe { &mut *frame };
    let result = dispatch(frame);
    // The assembly stub stores this into the saved `rax`, so publish the
    // syscall result before a signal handler may overwrite it.
    frame.rax = result;
    // Signals are delivered on the way out to ring 3, exactly where Linux
    // checks `TIF_SIGPENDING`: before the interrupted instruction resumes.
    let mut context = UserContext::from_syscall_frame(frame);
    scheduler::deliver_pending_signals(&mut context);
    context.write_to_syscall_frame(frame);
    frame.rax
}

fn dispatch(frame: &mut SyscallFrame) -> u64 {
    let number = frame.rax;
    let arg0 = frame.rdi;
    let arg1 = frame.rsi;
    let arg2 = frame.rdx;
    match abi::classify(number) {
        Some(abi::Syscall::Read) => sys_read(arg0, arg1, arg2),
        Some(abi::Syscall::Write) => sys_write(arg0, arg1, arg2),
        Some(abi::Syscall::Open) => sys_open(arg0, arg1, arg2),
        Some(abi::Syscall::Close) => sys_close(arg0),
        Some(abi::Syscall::Stat) => sys_stat(arg0, arg1),
        Some(abi::Syscall::Lstat) => sys_lstat(arg0, arg1),
        Some(abi::Syscall::Ioctl) => sys_ioctl(arg0, arg1, arg2),
        Some(abi::Syscall::Lseek) => sys_lseek(arg0, arg1, arg2),
        Some(abi::Syscall::Mmap) => sys_mmap(arg0, arg1, arg2, frame.r10, frame.r8, frame.r9),
        Some(abi::Syscall::Mprotect) => sys_mprotect(arg0, arg1, arg2),
        Some(abi::Syscall::Munmap) => sys_munmap(arg0, arg1),
        Some(abi::Syscall::Brk) => sys_brk(arg0),
        Some(abi::Syscall::RtSigaction) => sys_sigaction(frame, arg0, arg1, arg2),
        Some(abi::Syscall::RtSigprocmask) => sys_sigprocmask(frame, arg0, arg1, arg2),
        Some(abi::Syscall::RtSigreturn) => sys_sigreturn(frame),
        Some(abi::Syscall::Pipe) => sys_pipe(arg0),
        Some(abi::Syscall::Dup) => sys_dup(arg0),
        Some(abi::Syscall::Dup2) => sys_dup2(arg0, arg1),
        Some(abi::Syscall::Dup3) => sys_dup3(arg0, arg1, arg2),
        Some(abi::Syscall::Fcntl) => sys_fcntl(arg0, arg1, arg2),
        Some(abi::Syscall::GetPid) => sys_getpid(),
        Some(abi::Syscall::GetTid) => sys_gettid(),
        Some(abi::Syscall::Clone) => sys_clone(frame, arg0, arg1, arg2, frame.r10, frame.r8),
        Some(abi::Syscall::SetTidAddress) => sys_set_tid_address(arg0),
        Some(abi::Syscall::ExitGroup) => sys_exit_group(arg0),
        Some(abi::Syscall::Tkill) => sys_tkill(arg0, arg1),
        Some(abi::Syscall::Tgkill) => sys_tgkill(arg0, arg1, arg2),
        Some(abi::Syscall::Futex) => sys_futex(arg0, arg1, arg2, frame.r10, frame.r8, frame.r9),
        Some(abi::Syscall::Fstat) => sys_fstat(arg0, arg1),
        Some(abi::Syscall::Socket) => sys_socket(arg0, arg1, arg2),
        Some(abi::Syscall::Socketpair) => sys_socketpair(arg0, arg1, arg2, frame.r10),
        Some(abi::Syscall::Shutdown) => sys_shutdown(arg0, arg1),
        Some(abi::Syscall::Sendto) => sys_sendto(arg0, arg1, arg2, frame.r10, frame.r8, frame.r9),
        Some(abi::Syscall::Recvfrom) => {
            sys_recvfrom(arg0, arg1, arg2, frame.r10, frame.r8, frame.r9)
        }
        Some(abi::Syscall::Connect) => sys_connect(arg0, arg1, arg2),
        Some(abi::Syscall::Accept) => sys_accept4(number, arg0, arg1, arg2, 0),
        Some(abi::Syscall::Accept4) => sys_accept4(number, arg0, arg1, arg2, frame.r10),
        Some(abi::Syscall::Bind) => sys_bind(arg0, arg1, arg2),
        Some(abi::Syscall::Listen) => sys_listen(arg0, arg1),
        Some(abi::Syscall::Getsockname) => sys_getsockname(arg0, arg1, arg2),
        Some(abi::Syscall::Getpeername) => sys_getpeername(arg0, arg1, arg2),
        Some(abi::Syscall::ArchPrctl) => sys_arch_prctl(arg0, arg1),
        Some(abi::Syscall::Fork) => sys_fork(frame),
        Some(abi::Syscall::Execve) => sys_execve(frame, arg0, arg1, arg2),
        Some(abi::Syscall::WaitPid) => sys_waitpid(arg0, arg1, arg2),
        Some(abi::Syscall::Kill) => sys_kill(arg0, arg1),
        Some(abi::Syscall::Truncate) => sys_truncate(arg0, arg1),
        Some(abi::Syscall::Ftruncate) => sys_ftruncate(arg0, arg1),
        Some(abi::Syscall::Rename) => sys_rename(arg0, arg1),
        Some(abi::Syscall::Mkdir) => sys_mkdir(arg0, arg1),
        Some(abi::Syscall::Rmdir) => sys_rmdir(arg0),
        Some(abi::Syscall::Link) => sys_link(arg0, arg1),
        Some(abi::Syscall::Unlink) => sys_unlink(arg0),
        Some(abi::Syscall::Symlink) => sys_symlink(arg0, arg1),
        Some(abi::Syscall::Readlink) => sys_readlink(arg0, arg1, arg2),
        Some(abi::Syscall::Sync) => sys_sync(),
        Some(abi::Syscall::Exit) => sys_exit(arg0),
        Some(abi::Syscall::SetPgid) => sys_setpgid(arg0, arg1),
        Some(abi::Syscall::GetPgid) => sys_getpgid(arg0),
        Some(abi::Syscall::SetSid) => sys_setsid(),
        Some(abi::Syscall::GetSid) => sys_getsid(arg0),
        Some(abi::Syscall::Poll) => sys_poll(arg0, arg1, arg2),
        Some(abi::Syscall::Select) => sys_select(arg0, arg1, arg2, frame.r10, frame.r8),
        Some(abi::Syscall::Ppoll) => sys_ppoll(frame, arg0, arg1, arg2, frame.r10, frame.r8),
        Some(abi::Syscall::Pselect6) => {
            sys_pselect6(frame, arg0, arg1, arg2, frame.r10, frame.r8, frame.r9)
        }
        Some(abi::Syscall::Mount) => sys_mount(arg0, arg1, arg2, frame.r10, frame.r8),
        Some(abi::Syscall::Umount2) => sys_umount2(arg0, arg1),
        Some(abi::Syscall::Getdents64) => sys_getdents64(arg0, arg1, arg2),
        Some(abi::Syscall::Umask) => sys_umask(arg0),
        Some(abi::Syscall::GetUid) => sys_getuid(),
        Some(abi::Syscall::GetGid) => sys_getgid(),
        Some(abi::Syscall::SetUid) => sys_setuid(arg0),
        Some(abi::Syscall::SetGid) => sys_setgid(arg0),
        Some(abi::Syscall::GetEuid) => sys_geteuid(),
        Some(abi::Syscall::GetEgid) => sys_getegid(),
        Some(abi::Syscall::SetReuid) => sys_setreuid(arg0, arg1),
        Some(abi::Syscall::SetRegid) => sys_setregid(arg0, arg1),
        Some(abi::Syscall::Access) => sys_access(arg0, arg1),
        Some(abi::Syscall::Faccessat) => sys_faccessat(arg0, arg1, arg2),
        Some(abi::Syscall::Faccessat2) => sys_faccessat2(arg0, arg1, arg2, frame.r10),
        Some(abi::Syscall::Chmod) => sys_chmod(arg0, arg1),
        Some(abi::Syscall::Fchmod) => sys_fchmod(arg0, arg1),
        Some(abi::Syscall::Chown) => sys_chown(arg0, arg1, arg2),
        Some(abi::Syscall::Fchown) => sys_fchown(arg0, arg1, arg2),
        Some(abi::Syscall::Lchown) => sys_lchown(arg0, arg1, arg2),
        Some(abi::Syscall::Fchownat) => sys_fchownat(arg0, arg1, arg2, frame.r10, frame.r8),
        Some(abi::Syscall::Fchmodat) => sys_fchmodat(arg0, arg1, arg2),
        Some(abi::Syscall::Utimensat) => sys_utimensat(arg0, arg1, arg2, frame.r10),
        None => abi::errno(abi::ENOSYS),
    }
}

fn sys_read(fd: u64, buf: u64, len: u64) -> u64 {
    let entry = match scheduler::current_fd_entry(fd as u32) {
        Ok(entry) => entry,
        Err(error) => return fd_errno(error),
    };
    match entry {
        FdEntry::Keyboard => {
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_writable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let buffer = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
            loop {
                match ps2::read_cooked_outcome(buffer) {
                    crate::drivers::tty::CookedOutcome::Data(n) => return n as u64,
                    crate::drivers::tty::CookedOutcome::Eof => return 0,
                    crate::drivers::tty::CookedOutcome::Empty => {}
                }
                if scheduler::pending_interrupting().is_some() {
                    scheduler::note_interrupted_syscall(abi::SYS_READ, true);
                    return abi::errno(abi::EINTR);
                }
                match scheduler::block_on_keyboard(|| ps2::cooked_available()) {
                    Ok(()) => {}
                    Err(scheduler::SchedulerError::KeyboardQueueFull) => {
                        return abi::errno(abi::EAGAIN)
                    }
                    Err(_) => return abi::errno(abi::EIO),
                }
            }
        }
        FdEntry::Console => abi::errno(abi::EINVAL),
        FdEntry::File(file) => {
            // Validate the descriptor and the user buffer before taking the
            // description lock: `current_user_*` re-enters the scheduler, and
            // a description lock must never be held across that.
            if file.flags() & abi::O_ACCMODE == abi::O_WRONLY {
                return abi::errno(abi::EBADF);
            }
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_writable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let buffer = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
            // Hold the description lock across the I/O and the offset update:
            // every descriptor that shares this description observes the same
            // file position, and two of them must not read the same offset.
            let mut state = file.state();
            let count = match fs::read_node(file.node, state.offset, buffer) {
                Ok(count) => count,
                Err(error) => return vfs_errno(error),
            };
            state.offset += count as u64;
            count as u64
        }
        FdEntry::Socket(socket) => socket_recv(&socket, buf, len, 0, abi::SYS_READ),
        FdEntry::Pipe(end) => {
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_writable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let buffer = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
            loop {
                match end.try_read(buffer) {
                    pipe::ReadOutcome::Data(count) => return count as u64,
                    pipe::ReadOutcome::EndOfFile => return 0,
                    pipe::ReadOutcome::Empty => {
                        // A wakeup may have been a signal rather than new data:
                        // the loop retries the pipe first and only then reports
                        // `EINTR` if an interrupting signal is still pending.
                        if scheduler::pending_interrupting().is_some() {
                            scheduler::note_interrupted_syscall(abi::SYS_READ, true);
                            return abi::errno(abi::EINTR);
                        }
                        if let Err(error) =
                            scheduler::block_on_pipe(end.id(), PipeDirection::Read, || end.readable())
                        {
                            return scheduler_errno(error);
                        }
                    }
                    pipe::ReadOutcome::WrongDirection => return abi::errno(abi::EBADF),
                }
            }
        }
    }
}

fn sys_write(fd: u64, buf: u64, len: u64) -> u64 {
    let entry = match scheduler::current_fd_entry(fd as u32) {
        Ok(entry) => entry,
        Err(error) => return fd_errno(error),
    };
    match entry {
        FdEntry::Console => {
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_readable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
            for byte in bytes {
                console::write_byte(*byte);
            }
            len as u64
        }
        FdEntry::Keyboard => abi::errno(abi::EBADF),
        FdEntry::File(file) => {
            // As in `read`, validate before taking the description lock so the
            // scheduler re-entered by `current_user_*` is never nested under it.
            if file.flags() & abi::O_ACCMODE == abi::O_RDONLY {
                return abi::errno(abi::EBADF);
            }
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_readable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
            // The shared description stays locked so `O_APPEND` and the
            // position update are atomic with respect to other descriptors
            // that refer to the same open file.
            let mut state = file.state();
            if state.flags & abi::O_APPEND != 0 {
                let (count, end) = match fs::append_node(file.node, bytes) {
                    Ok(result) => result,
                    Err(error) => return vfs_errno(error),
                };
                state.offset = end;
                count as u64
            } else {
                let count = match fs::write_node(file.node, state.offset, bytes) {
                    Ok(count) => count,
                    Err(error) => return vfs_errno(error),
                };
                state.offset += count as u64;
                count as u64
            }
        }
        FdEntry::Socket(socket) => socket_send(&socket, buf, len, 0, abi::SYS_WRITE),
        FdEntry::Pipe(end) => {
            if len == 0 {
                return 0;
            }
            let len = len as usize;
            if len > MAX_IO {
                return abi::errno(abi::EINVAL);
            }
            if !scheduler::current_user_readable(buf as usize, len) {
                return abi::errno(abi::EFAULT);
            }
            let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
            loop {
                match end.try_write(bytes) {
                    pipe::WriteOutcome::Written(count) => return count as u64,
                    pipe::WriteOutcome::Full => {
                        if scheduler::pending_interrupting().is_some() {
                            scheduler::note_interrupted_syscall(abi::SYS_WRITE, true);
                            return abi::errno(abi::EINTR);
                        }
                        if let Err(error) = scheduler::block_on_pipe(
                            end.id(),
                            PipeDirection::Write,
                            || end.writable(),
                        ) {
                            return scheduler_errno(error);
                        }
                    }
                    pipe::WriteOutcome::BrokenPipe => {
                        // As on Linux, the write reports `EPIPE` to the caller
                        // and the pending `SIGPIPE` is delivered on the way
                        // back to ring 3 (terminating the task by default).
                        let info =
                            signal::Siginfo::kernel(Signal::PIPE, signal::SI_KERNEL, 0);
                        let _ = scheduler::raise_current_signal(Signal::PIPE, info);
                        return abi::errno(abi::EPIPE);
                    }
                    pipe::WriteOutcome::WrongDirection => return abi::errno(abi::EBADF),
                }
            }
        }
    }
}

fn sys_open(path: u64, flags: u64, mode: u64) -> u64 {
    let flags = flags as u32;
    let access = match abi::validate_open_flags(flags) {
        Some(access) => access,
        None => return abi::errno(abi::EINVAL),
    };
    if flags & abi::O_TRUNC != 0 && !access.writable() {
        return abi::errno(abi::EACCES);
    }
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mode = if mode == 0 {
        0o644
    } else {
        (mode as u16) & 0o7777
    };
    let mode = scheduler::current_apply_umask(mode);
    let special = match path.as_str() {
        "/dev/tty" => Some(FdEntry::Keyboard),
        "/dev/console" => Some(FdEntry::Console),
        _ => None,
    };
    if let Some(entry) = special {
        return match scheduler::current_install_fd(entry) {
            Ok(fd) => fd as u64,
            Err(error) => fd_errno(error),
        };
    }
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let file = match fs::open_with_flags(&path, flags, mode, &cred) {
        Ok(file) => file,
        Err(error) => return vfs_errno(error),
    };
    match scheduler::current_open_fd(file.node, flags) {
        Ok(fd) => fd as u64,
        Err(error) => {
            let _ = fs::close_node(file.node);
            fd_errno(error)
        }
    }
}

fn sys_close(fd: u64) -> u64 {
    match scheduler::current_close_fd(fd as u32) {
        Ok(Some(node)) => match fs::close_node(node) {
            Ok(()) => 0,
            Err(error) => vfs_errno(error),
        },
        Ok(None) => 0,
        Err(error) => fd_errno(error),
    }
}

fn user_stat_of(stat: &fs::vfs::Stat) -> UserStat {
    let kind = match stat.kind {
        FileType::Regular => 1,
        FileType::Directory => 2,
        FileType::CharDevice => 3,
        FileType::Symlink => 4,
        FileType::Socket => 5,
        FileType::Other => 0,
    };
    UserStat {
        ino: stat.node,
        mode: stat.mode as u32,
        size: stat.size,
        kind,
        pad: 0,
    }
}

fn sys_fstat(fd: u64, buffer: u64) -> u64 {
    let entry = match scheduler::current_fd_entry(fd as u32) {
        Ok(entry) => entry,
        Err(error) => return fd_errno(error),
    };
    let user_stat = match &entry {
        FdEntry::File(file) => match fs::stat_node(file.node) {
            Ok(stat) => user_stat_of(&stat),
            Err(error) => return vfs_errno(error),
        },
        FdEntry::Socket(_) => UserStat {
            ino: 0,
            mode: abi::S_IFSOCK | 0o777,
            size: 0,
            kind: 5,
            pad: 0,
        },
        FdEntry::Pipe(_) => UserStat {
            ino: 0,
            mode: abi::S_IFIFO | 0o600,
            size: 0,
            kind: 6,
            pad: 0,
        },
        FdEntry::Keyboard | FdEntry::Console => UserStat {
            ino: 0,
            mode: abi::S_IFCHR | 0o620,
            size: 0,
            kind: 3,
            pad: 0,
        },
    };
    if !scheduler::current_user_writable(buffer as usize, size_of::<UserStat>()) {
        return abi::errno(abi::EFAULT);
    }
    unsafe { core::ptr::write_unaligned(buffer as *mut UserStat, user_stat) };
    0
}

fn sys_stat(path: u64, buffer: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let stat = match fs::stat_path(&path, &cred) {
        Ok(stat) => stat,
        Err(error) => return vfs_errno(error),
    };
    if !scheduler::current_user_writable(buffer as usize, size_of::<UserStat>()) {
        return abi::errno(abi::EFAULT);
    }
    let kind = match stat.kind {
        FileType::Regular => 1,
        FileType::Directory => 2,
        FileType::CharDevice => 3,
        FileType::Symlink => 4,
        FileType::Socket => 5,
        FileType::Other => 0,
    };
    let user_stat = UserStat {
        ino: stat.node,
        mode: stat.mode as u32,
        size: stat.size,
        kind,
        pad: 0,
    };
    unsafe { core::ptr::write_unaligned(buffer as *mut UserStat, user_stat) };
    0
}

fn sys_lstat(path: u64, buffer: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let stat = match fs::lstat_path(&path, &cred) {
        Ok(stat) => stat,
        Err(error) => return vfs_errno(error),
    };
    if !scheduler::current_user_writable(buffer as usize, size_of::<UserStat>()) {
        return abi::errno(abi::EFAULT);
    }
    let kind = match stat.kind {
        FileType::Regular => 1,
        FileType::Directory => 2,
        FileType::CharDevice => 3,
        FileType::Symlink => 4,
        FileType::Socket => 5,
        FileType::Other => 0,
    };
    let user_stat = UserStat {
        ino: stat.node,
        mode: stat.mode as u32,
        size: stat.size,
        kind,
        pad: 0,
    };
    unsafe { core::ptr::write_unaligned(buffer as *mut UserStat, user_stat) };
    0
}

fn sys_link(oldpath: u64, newpath: u64) -> u64 {
    let old = match user_path(oldpath) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new = match user_path(newpath) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::link(&old, &new, &cred) {
        Ok(()) => 0,
        Err(e) => vfs_errno(e),
    }
}

fn sys_symlink(target: u64, linkpath: u64) -> u64 {
    let tgt = match user_path(target) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let lp = match user_path(linkpath) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::symlink(&tgt, &lp, &cred) {
        Ok(_) => 0,
        Err(e) => vfs_errno(e),
    }
}

fn sys_readlink(path: u64, buf: u64, bufsiz: u64) -> u64 {
    let path = match user_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let bufsiz = bufsiz as usize;
    if bufsiz == 0 {
        return abi::errno(abi::EINVAL);
    }
    if !scheduler::current_user_writable(buf as usize, bufsiz) {
        return abi::errno(abi::EFAULT);
    }
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let target = match fs::readlink(&path, &cred) {
        Ok(t) => t,
        Err(e) => return vfs_errno(e),
    };
    let n = target.len().min(bufsiz);
    unsafe { core::ptr::copy_nonoverlapping(target.as_ptr(), buf as *mut u8, n) };
    n as u64
}

fn sys_lseek(fd: u64, offset: u64, whence: u64) -> u64 {
    let file = match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::File(file)) => file,
        Ok(_) => return abi::errno(abi::EINVAL),
        Err(error) => return fd_errno(error),
    };
    let mut state = file.state();
    let mut snapshot = File {
        node: file.node,
        offset: state.offset,
        flags: state.flags,
    };
    let new_offset = match fs::seek(&mut snapshot, offset as i64, whence as u8) {
        Ok(offset) => offset,
        Err(error) => return vfs_errno(error),
    };
    state.offset = new_offset;
    new_offset
}

/// `brk(2)`: the only Phase A call is the classic program break.
///
/// Linux reports the resulting break in `rax` even when the request is
/// refused, so the only error here is the absence of a current process.
fn sys_brk(requested: u64) -> u64 {
    match scheduler::current_brk(requested as usize) {
        Ok(break_address) => break_address as u64,
        Err(error) => scheduler_errno(error),
    }
}

/// `mmap(2)` for anonymous private mappings.
///
/// File-backed and shared mappings are rejected cleanly: `MAP_SHARED` is not
/// implemented yet and anything without `MAP_ANONYMOUS` needs a file backend.
fn sys_mmap(address: u64, length: u64, prot: u64, flags: u64, _fd: u64, _offset: u64) -> u64 {
    if length == 0 || prot > u32::MAX as u64 || flags > u32::MAX as u64 {
        return abi::errno(abi::EINVAL);
    }
    let prot = prot as u32;
    let flags = flags as u32;
    if !vma::valid_prot(prot) {
        return abi::errno(abi::EINVAL);
    }
    if flags & !vma::MAP_SUPPORTED != 0 {
        return abi::errno(abi::EINVAL);
    }
    if flags & vma::MAP_PRIVATE == 0 {
        return abi::errno(abi::EINVAL);
    }
    if flags & vma::MAP_ANONYMOUS == 0 {
        return abi::errno(abi::ENOSYS);
    }
    match scheduler::current_mmap(address as usize, length as usize, prot, flags) {
        Ok(base) => base as u64,
        Err(error) => map_errno(error),
    }
}

fn sys_munmap(address: u64, length: u64) -> u64 {
    match scheduler::current_munmap(address as usize, length as usize) {
        Ok(()) => 0,
        Err(error) => map_errno(error),
    }
}

fn sys_mprotect(address: u64, length: u64, prot: u64) -> u64 {
    if prot > u32::MAX as u64 {
        return abi::errno(abi::EINVAL);
    }
    match scheduler::current_mprotect(address as usize, length as usize, prot as u32) {
        Ok(()) => 0,
        Err(error) => map_errno(error),
    }
}

fn sys_truncate(path: u64, length: u64) -> u64 {
    if (length as i64) < 0 {
        return abi::errno(abi::EINVAL);
    }
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::truncate_path(&path, length, &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_ftruncate(fd: u64, length: u64) -> u64 {
    if (length as i64) < 0 {
        return abi::errno(abi::EINVAL);
    }
    let file = match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::File(file)) => file,
        Ok(_) => return abi::errno(abi::EBADF),
        Err(error) => return fd_errno(error),
    };
    if file.flags() & abi::O_ACCMODE == abi::O_RDONLY {
        return abi::errno(abi::EINVAL);
    }
    match fs::truncate_node(file.node, length) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_mkdir(path: u64, mode: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mode = if mode == 0 {
        0o755
    } else {
        (mode as u16) & 0o7777
    };
    let mode = scheduler::current_apply_umask(mode);
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::mkdir(&path, mode, &cred) {
        Ok(_) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_rmdir(path: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::rmdir(&path, &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_unlink(path: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::unlink(&path, &cred) {
        Ok(_) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_rename(old_path: u64, new_path: u64) -> u64 {
    let old_path = match user_path(old_path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let new_path = match user_path(new_path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::rename(&old_path, &new_path, &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_sync() -> u64 {
    match fs::sync() {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

const SOCKET_CHUNK: usize = 16 * 1024;

fn socket_entry(fd: u64) -> Result<SocketRef, u64> {
    match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::Socket(socket)) => Ok(socket),
        Ok(_) => Err(abi::errno(abi::ENOTSOCK)),
        Err(error) => Err(fd_errno(error)),
    }
}

fn socket_status_flags(socket: &SocketRef, command: u64, argument: u64) -> u64 {
    if command == abi::F_GETFL {
        let nonblock = if UnixSocket::nonblock(socket) {
            abi::O_NONBLOCK
        } else {
            0
        };
        return (abi::O_RDWR | nonblock) as u64;
    }
    UnixSocket::set_nonblock(socket, argument as u32 & abi::O_NONBLOCK != 0);
    0
}

fn raise_sigpipe() {
    let info = signal::Siginfo::kernel(Signal::PIPE, signal::SI_KERNEL, 0);
    let _ = scheduler::raise_current_signal(Signal::PIPE, info);
}

fn block_errno(error: BlockError<u64>) -> u64 {
    match error {
        BlockError::Errno(code) => abi::errno(code),
        BlockError::Wait(value) => value,
    }
}

fn socket_wait(
    id: usize,
    direction: PipeDirection,
    number: u64,
    restartable: bool,
    ready: impl FnOnce() -> bool,
) -> Result<(), u64> {
    if scheduler::pending_interrupting().is_some() {
        if restartable {
            scheduler::note_interrupted_syscall(number, true);
        }
        return Err(abi::errno(abi::EINTR));
    }
    scheduler::block_on_pipe(id, direction, ready).map_err(scheduler_errno)
}

fn socket_receive(
    socket: &SocketRef,
    buf: u64,
    len: u64,
    flags: u32,
    number: u64,
) -> Result<unix::Received, u64> {
    if !unix::flags_supported(flags) {
        return Err(abi::errno(abi::EOPNOTSUPP));
    }
    let len = len as usize;
    if len > 0 && !scheduler::current_user_writable(buf as usize, len) {
        return Err(abi::errno(abi::EFAULT));
    }
    let want = len.min(unix::DGRAM_MAX_BYTES);
    let mut bounce: Vec<u8> = Vec::new();
    if bounce.try_reserve_exact(want).is_err() {
        return Err(abi::errno(abi::ENOMEM));
    }
    bounce.resize(want, 0);
    UnixSocket::receive(
        socket,
        flags,
        len,
        &mut bounce,
        |offset, data| {
            if !data.is_empty() {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr(),
                        (buf as usize + offset) as *mut u8,
                        data.len(),
                    );
                }
            }
        },
        |received| {
            let id = UnixSocket::id(socket);
            socket_wait(id, PipeDirection::Read, number, received == 0, || {
                UnixSocket::readable(socket)
            })
        },
    )
    .map_err(block_errno)
}

fn socket_recv(socket: &SocketRef, buf: u64, len: u64, flags: u32, number: u64) -> u64 {
    match socket_receive(socket, buf, len, flags, number) {
        Ok(received) => received.count as u64,
        Err(error) => error,
    }
}

fn send_failure(outcome: SendOutcome, flags: u32) -> u64 {
    match outcome {
        SendOutcome::Sent(count) => count as u64,
        SendOutcome::WouldBlock => abi::errno(abi::EAGAIN),
        SendOutcome::BrokenPipe => {
            if unix::raises_sigpipe(flags) {
                raise_sigpipe();
            }
            abi::errno(abi::EPIPE)
        }
        SendOutcome::NotConnected => abi::errno(abi::ENOTCONN),
        SendOutcome::TooBig => abi::errno(abi::EMSGSIZE),
        SendOutcome::NoMemory => abi::errno(abi::ENOMEM),
        SendOutcome::Refused => abi::errno(abi::ECONNREFUSED),
        SendOutcome::NotPermitted => abi::errno(abi::EPERM),
        SendOutcome::WrongType => abi::errno(abi::EPROTOTYPE),
    }
}

fn socket_send(socket: &SocketRef, buf: u64, len: u64, flags: u32, number: u64) -> u64 {
    if !unix::flags_supported(flags) {
        return abi::errno(abi::EOPNOTSUPP);
    }
    let len = len as usize;
    if len > 0 && !scheduler::current_user_readable(buf as usize, len) {
        return abi::errno(abi::EFAULT);
    }
    let kind = UnixSocket::kind(socket);
    if kind == SocketType::Datagram && len > unix::DGRAM_MAX_BYTES {
        return abi::errno(abi::EMSGSIZE);
    }
    let block = unix::should_block(UnixSocket::nonblock(socket), flags);
    let chunk = match kind {
        SocketType::Datagram => len,
        SocketType::Stream => len.min(SOCKET_CHUNK),
    };
    let mut bounce: Vec<u8> = Vec::new();
    if bounce.try_reserve_exact(chunk).is_err() {
        return abi::errno(abi::ENOMEM);
    }
    bounce.resize(chunk, 0);
    let mut sent = 0usize;
    loop {
        let take = (len - sent).min(chunk);
        if take > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (buf as usize + sent) as *const u8,
                    bounce.as_mut_ptr(),
                    take,
                );
            }
        }
        let partial = |error: u64| if sent > 0 { sent as u64 } else { error };
        match UnixSocket::send(socket, &bounce[..take], flags) {
            SendOutcome::Sent(count) => {
                sent += count;
                if sent >= len {
                    return sent as u64;
                }
            }
            SendOutcome::WouldBlock => {
                if !block {
                    return partial(abi::errno(abi::EAGAIN));
                }
                let id = UnixSocket::write_wait_id(socket);
                if let Err(error) = socket_wait(id, PipeDirection::Write, number, sent == 0, || {
                    UnixSocket::writable(socket, take)
                }) {
                    return partial(error);
                }
            }
            outcome => return partial(send_failure(outcome, flags)),
        }
    }
}

fn errno_of(error: VfsError) -> Errno {
    (vfs_errno(error) as i64).wrapping_neg()
}

struct SocketNodePin(u32);

impl Drop for SocketNodePin {
    fn drop(&mut self) {
        let _ = fs::close_node(self.0);
    }
}

fn user_socket_bytes(addr: u64, addrlen: u64) -> Result<([u8; SOCKADDR_UN_MAX], usize), u64> {
    let length = addrlen as i32;
    if length < 2 || length as usize > SOCKADDR_UN_MAX {
        return Err(abi::errno(abi::EINVAL));
    }
    let length = length as usize;
    if !scheduler::current_user_readable(addr as usize, length) {
        return Err(abi::errno(abi::EFAULT));
    }
    let mut raw = [0u8; SOCKADDR_UN_MAX];
    unsafe {
        core::ptr::copy_nonoverlapping(addr as *const u8, raw.as_mut_ptr(), length);
    }
    Ok((raw, length))
}

fn user_socket_address(addr: u64, addrlen: u64) -> Result<UnixAddr, u64> {
    let (raw, length) = user_socket_bytes(addr, addrlen)?;
    unix::parse_sockaddr_un(&raw[..length]).map_err(abi::errno)
}

fn resolve_address(kind: SocketType, address: &UnixAddr) -> Result<SocketRef, Errno> {
    unix::resolve(&BIND_TABLE, kind, address, |path| {
        let path = core::str::from_utf8(path).map_err(|_| abi::EINVAL)?;
        let cred = scheduler::current_cred().ok_or(abi::ESRCH)?;
        fs::lookup_socket(path, &cred).map_err(errno_of)
    })
}

struct AddressOutput {
    addr: u64,
    addrlen: u64,
}

impl AddressOutput {
    fn capacity(&self) -> Result<usize, u64> {
        let length = self.addrlen as usize;
        if !scheduler::current_user_readable(length, 4)
            || !scheduler::current_user_writable(length, 4)
        {
            return Err(abi::errno(abi::EFAULT));
        }
        let capacity = unsafe { core::ptr::read_unaligned(self.addrlen as *const i32) };
        if capacity < 0 {
            return Err(abi::errno(abi::EINVAL));
        }
        let span = (capacity as usize).min(SOCKADDR_UN_MAX);
        if span > 0 && !scheduler::current_user_writable(self.addr as usize, span) {
            return Err(abi::errno(abi::EFAULT));
        }
        Ok(capacity as usize)
    }

    fn write(&self, raw: &[u8]) -> Result<(), u64> {
        let count = self.capacity()?.min(raw.len());
        unsafe {
            if count > 0 {
                core::ptr::copy_nonoverlapping(raw.as_ptr(), self.addr as *mut u8, count);
            }
            core::ptr::write_unaligned(self.addrlen as *mut u32, raw.len() as u32);
        }
        Ok(())
    }

    fn write_name(&self, name: Option<&UnixAddr>) -> Result<(), u64> {
        let (raw, _) = unix::serialize_sockaddr_un(name.unwrap_or(&UnixAddr::Unnamed));
        self.write(&raw)
    }
}

fn sys_bind(fd: u64, addr: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let address = match user_socket_address(addr, addrlen) {
        Ok(address) => address,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let outcome = UnixSocket::bind(&socket, &BIND_TABLE, address, |path| {
        let path = core::str::from_utf8(path).map_err(|_| abi::EINVAL)?;
        let mode = scheduler::current_apply_umask(0o777);
        match fs::create_socket(path, mode, &cred) {
            Ok(node) => Ok((node, Box::new(SocketNodePin(node)) as unix::NodePin)),
            Err(VfsError::AlreadyExists) => Err(abi::EADDRINUSE),
            Err(error) => Err(errno_of(error)),
        }
    });
    match outcome {
        Ok(()) => 0,
        Err(code) => abi::errno(code),
    }
}

fn sys_listen(fd: u64, backlog: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    match UnixSocket::listen(&socket, backlog as u32) {
        Ok(()) => 0,
        Err(code) => abi::errno(code),
    }
}

fn sys_connect(fd: u64, addr: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let (raw, length) = match user_socket_bytes(addr, addrlen) {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    let kind = UnixSocket::kind(&socket);
    if kind == SocketType::Datagram
        && unix::sockaddr_family(&raw[..length]) == Some(abi::AF_UNSPEC)
    {
        UnixSocket::disconnect_datagram(&socket);
        return 0;
    }
    let address = match unix::parse_sockaddr_un(&raw[..length]) {
        Ok(address) => address,
        Err(code) => return abi::errno(code),
    };
    if kind == SocketType::Datagram {
        let outcome = resolve_address(kind, &address)
            .and_then(|target| UnixSocket::connect_datagram(&socket, &target));
        return match outcome {
            Ok(()) => 0,
            Err(code) => abi::errno(code),
        };
    }
    let outcome = UnixSocket::connect_stream(
        &socket,
        || resolve_address(kind, &address),
        || {
            let id = scheduler::allocate_pipe().map_err(scheduler_errno)?;
            Ok(UnixSocket::new(id, SocketType::Stream, false))
        },
        |id, listener: SocketWeak| {
            socket_wait(id, PipeDirection::Write, abi::SYS_CONNECT, true, || {
                listener
                    .upgrade()
                    .map_or(true, |listener| UnixSocket::connectable(&listener))
            })
        },
    );
    match outcome {
        Ok(()) => 0,
        Err(error) => block_errno(error),
    }
}

fn sys_accept4(number: u64, fd: u64, addr: u64, addrlen: u64, flags: u64) -> u64 {
    let flags = u64::from(flags as u32);
    if flags & !(abi::SOCK_NONBLOCK | abi::SOCK_CLOEXEC) != 0 {
        return abi::errno(abi::EINVAL);
    }
    let listener = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let output = if addr != 0 {
        let output = AddressOutput { addr, addrlen };
        if let Err(error) = output.capacity() {
            return error;
        }
        Some(output)
    } else {
        None
    };
    match scheduler::current_free_fds() {
        Ok(0) => return abi::errno(abi::EMFILE),
        Ok(_) => {}
        Err(error) => return fd_errno(error),
    }
    let server = loop {
        match UnixSocket::try_accept(&listener) {
            Ok(Some(server)) => break server,
            Ok(None) => {}
            Err(code) => return abi::errno(code),
        }
        if UnixSocket::nonblock(&listener) {
            return abi::errno(abi::EAGAIN);
        }
        let id = UnixSocket::id(&listener);
        if let Err(error) = socket_wait(id, PipeDirection::Read, number, true, || {
            UnixSocket::acceptable(&listener)
        }) {
            return error;
        }
    };
    UnixSocket::set_nonblock(&server, flags & abi::SOCK_NONBLOCK != 0);
    let new_fd = match scheduler::current_install_socket(&server, flags & abi::SOCK_CLOEXEC != 0) {
        Ok(new_fd) => new_fd,
        Err(error) => {
            UnixSocket::requeue(&listener, server);
            return fd_errno(error);
        }
    };
    if let Some(output) = output {
        let name = UnixSocket::peer_name(&server).ok().flatten();
        if let Err(error) = output.write_name(name.as_deref()) {
            let _ = sys_close(new_fd as u64);
            return error;
        }
    }
    new_fd as u64
}

fn sys_getsockname(fd: u64, addr: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let name = UnixSocket::local_name(&socket);
    match (AddressOutput { addr, addrlen }).write_name(name.as_deref()) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

fn sys_getpeername(fd: u64, addr: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let name = match UnixSocket::peer_name(&socket) {
        Ok(name) => name,
        Err(code) => return abi::errno(code),
    };
    match (AddressOutput { addr, addrlen }).write_name(name.as_deref()) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

fn sys_socket(domain: u64, sock_type: u64, protocol: u64) -> u64 {
    let spec = match unix::parse_socket_args(domain, sock_type, protocol) {
        Ok(spec) => spec,
        Err(error) => return abi::errno(error.errno()),
    };
    let id = match scheduler::allocate_pipe() {
        Ok(id) => id,
        Err(error) => return scheduler_errno(error),
    };
    let socket = UnixSocket::new(id, spec.kind, spec.nonblock);
    match scheduler::current_install_socket(&socket, spec.cloexec) {
        Ok(fd) => fd as u64,
        Err(error) => fd_errno(error),
    }
}

fn sys_socketpair(domain: u64, sock_type: u64, protocol: u64, sv: u64) -> u64 {
    let spec = match unix::parse_socket_args(domain, sock_type, protocol) {
        Ok(spec) => spec,
        Err(error) => return abi::errno(error.errno()),
    };
    if !scheduler::current_user_writable(sv as usize, size_of::<[i32; 2]>()) {
        return abi::errno(abi::EFAULT);
    }
    let first_id = match scheduler::allocate_pipe() {
        Ok(id) => id,
        Err(error) => return scheduler_errno(error),
    };
    let second_id = match scheduler::allocate_pipe() {
        Ok(id) => id,
        Err(error) => {
            scheduler::release_pipe(first_id);
            return scheduler_errno(error);
        }
    };
    let (first, second) = UnixSocket::pair(spec.kind, first_id, second_id, spec.nonblock);
    let (first_fd, second_fd) =
        match scheduler::current_install_socket_pair(&first, &second, spec.cloexec) {
            Ok(pair) => pair,
            Err(error) => return fd_errno(error),
        };
    unsafe {
        core::ptr::write_unaligned(sv as *mut [i32; 2], [first_fd as i32, second_fd as i32]);
    }
    0
}

fn sys_shutdown(fd: u64, how: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    match UnixSocket::shutdown(&socket, how as u32) {
        Ok(()) => 0,
        Err(error) => abi::errno(error.errno()),
    }
}

fn sys_sendto(fd: u64, buf: u64, len: u64, flags: u64, dest: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    if dest == 0 {
        return socket_send(&socket, buf, len, flags as u32, abi::SYS_SENDTO);
    }
    if UnixSocket::kind(&socket) == SocketType::Stream {
        return if UnixSocket::state(&socket) == unix::ConnState::Connected {
            abi::errno(abi::EISCONN)
        } else {
            abi::errno(abi::EOPNOTSUPP)
        };
    }
    socket_send_to(&socket, buf, len, flags as u32, dest, addrlen)
}

fn socket_send_to(
    socket: &SocketRef,
    buf: u64,
    len: u64,
    flags: u32,
    dest: u64,
    addrlen: u64,
) -> u64 {
    if !unix::flags_supported(flags) {
        return abi::errno(abi::EOPNOTSUPP);
    }
    let address = match user_socket_address(dest, addrlen) {
        Ok(address) => address,
        Err(error) => return error,
    };
    let len = len as usize;
    if len > unix::DGRAM_MAX_BYTES {
        return abi::errno(abi::EMSGSIZE);
    }
    if len > 0 && !scheduler::current_user_readable(buf as usize, len) {
        return abi::errno(abi::EFAULT);
    }
    let mut data: Vec<u8> = Vec::new();
    if data.try_reserve_exact(len).is_err() {
        return abi::errno(abi::ENOMEM);
    }
    data.resize(len, 0);
    if len > 0 {
        unsafe {
            core::ptr::copy_nonoverlapping(buf as *const u8, data.as_mut_ptr(), len);
        }
    }
    let outcome = UnixSocket::send_datagram_to(
        socket,
        &data,
        flags,
        || resolve_address(SocketType::Datagram, &address),
        |id, target: SocketWeak| {
            socket_wait(id, PipeDirection::Write, abi::SYS_SENDTO, true, || {
                target
                    .upgrade()
                    .map_or(true, |target| UnixSocket::has_space(&target, len))
            })
        },
    );
    match outcome {
        Ok(outcome) => send_failure(outcome, flags),
        Err(error) => block_errno(error),
    }
}

fn sys_recvfrom(fd: u64, buf: u64, len: u64, flags: u64, src: u64, addrlen: u64) -> u64 {
    let socket = match socket_entry(fd) {
        Ok(socket) => socket,
        Err(error) => return error,
    };
    let output = AddressOutput { addr: src, addrlen };
    if src != 0 {
        if let Err(error) = output.capacity() {
            return error;
        }
    }
    let received = match socket_receive(&socket, buf, len, flags as u32, abi::SYS_RECVFROM) {
        Ok(received) => received,
        Err(error) => return error,
    };
    if src != 0 {
        let written = match (UnixSocket::kind(&socket), received.source.as_deref()) {
            (SocketType::Datagram, Some(name)) => output.write_name(Some(name)),
            _ => output.write(&[]),
        };
        if let Err(error) = written {
            return error;
        }
    }
    received.count as u64
}

fn sys_pipe(fds: u64) -> u64 {
    if !scheduler::current_user_writable(fds as usize, size_of::<[i32; 2]>()) {
        return abi::errno(abi::EFAULT);
    }
    let id = match scheduler::allocate_pipe() {
        Ok(id) => id,
        Err(error) => return scheduler_errno(error),
    };
    let (read_end, write_end) = match pipe::create(id) {
        Ok(ends) => ends,
        Err(_) => return abi::errno(abi::ENOMEM),
    };
    let (read_fd, write_fd) = match scheduler::current_install_pipe(&read_end, &write_end) {
        Ok(pair) => pair,
        Err(error) => return fd_errno(error),
    };
    unsafe {
        core::ptr::write_unaligned(fds as *mut [i32; 2], [read_fd as i32, write_fd as i32]);
    }
    0
}

/// Finishes a successful duplicate.
///
/// A replaced descriptor may own a pipe endpoint whose destructor re-enters the
/// scheduler, so it is released here, after `current_dup_*` dropped the
/// scheduler lock. The inode open count of a replaced file descriptor is
/// released with `close_node`.
fn dup_success(outcome: DupOutcome) -> u64 {
    let replaced_node = outcome.replaced.as_ref().and_then(FdEntry::node);
    drop(outcome.replaced);
    if let Some(node) = replaced_node {
        let _ = fs::close_node(node);
    }
    outcome.fd as u64
}

fn sys_dup(oldfd: u64) -> u64 {
    match scheduler::current_dup_lowest(oldfd as u32, 0, 0) {
        Ok(outcome) => dup_success(outcome),
        Err(error) => fd_errno(error),
    }
}

fn sys_dup2(oldfd: u64, newfd: u64) -> u64 {
    let oldfd = oldfd as u32;
    let newfd = newfd as u32;
    if newfd as usize >= MAX_FDS {
        return abi::errno(abi::EBADF);
    }
    // `dup2(oldfd, oldfd)` validates `oldfd` but is otherwise a no-op: it must
    // not clear `FD_CLOEXEC`.
    if oldfd == newfd {
        return match scheduler::current_fd_entry(oldfd) {
            Ok(_) => newfd as u64,
            Err(error) => fd_errno(error),
        };
    }
    match scheduler::current_dup_to(oldfd, newfd, 0) {
        Ok(outcome) => dup_success(outcome),
        Err(error) => fd_errno(error),
    }
}

fn sys_dup3(oldfd: u64, newfd: u64, flags: u64) -> u64 {
    let oldfd = oldfd as u32;
    let newfd = newfd as u32;
    if oldfd == newfd {
        return abi::errno(abi::EINVAL);
    }
    let flags = flags as u32;
    if flags & !abi::O_CLOEXEC != 0 {
        return abi::errno(abi::EINVAL);
    }
    let cloexec = if flags & abi::O_CLOEXEC != 0 {
        FD_CLOEXEC
    } else {
        0
    };
    match scheduler::current_dup_to(oldfd, newfd, cloexec) {
        Ok(outcome) => dup_success(outcome),
        Err(error) => fd_errno(error),
    }
}

fn sys_fcntl(fd: u64, command: u64, argument: u64) -> u64 {
    let fd = fd as u32;
    if command == abi::F_GETFL || command == abi::F_SETFL {
        if let Ok(FdEntry::Socket(socket)) = scheduler::current_fd_entry(fd) {
            return socket_status_flags(&socket, command, argument);
        }
    }
    match command {
        abi::F_DUPFD | abi::F_DUPFD_CLOEXEC => {
            // The argument is an `int`; a negative minimum or one outside the
            // descriptor table cannot name a slot.
            if (argument as i64) < 0 || argument as usize >= MAX_FDS {
                return abi::errno(abi::EINVAL);
            }
            let cloexec = if command == abi::F_DUPFD_CLOEXEC {
                FD_CLOEXEC
            } else {
                0
            };
            match scheduler::current_dup_lowest(fd, argument as u32, cloexec) {
                Ok(outcome) => dup_success(outcome),
                Err(error) => fd_errno(error),
            }
        }
        abi::F_GETFD => match scheduler::current_fd_flags(fd) {
            Ok(flags) => flags as u64,
            Err(error) => fd_errno(error),
        },
        abi::F_SETFD => match scheduler::current_set_fd_flags(fd, argument as u32) {
            Ok(()) => 0,
            Err(error) => fd_errno(error),
        },
        abi::F_GETFL => match scheduler::current_file_description(fd) {
            Ok(file) => file.flags() as u64,
            Err(error) => fd_errno(error),
        },
        abi::F_SETFL => match scheduler::current_file_description(fd) {
            Ok(file) => {
                file.update_status_flags(argument as u32);
                0
            }
            Err(error) => fd_errno(error),
        },
        _ => abi::errno(abi::EINVAL),
    }
}

fn sys_fork(frame: &SyscallFrame) -> u64 {
    match scheduler::clone_current(frame, &thread::CloneRequest::FORK, 0, 0) {
        Ok(pid) => {
            crate::kprintln!(
                "fork: parent {} child {}",
                scheduler::current_pid().unwrap_or(0),
                pid
            );
            pid as u64
        }
        Err(error) => fork_errno(error),
    }
}

fn sys_clone(
    frame: &SyscallFrame,
    flags: u64,
    newsp: u64,
    parent_tid: u64,
    child_tid: u64,
    tls: u64,
) -> u64 {
    let request = match thread::parse_clone(flags, newsp, tls) {
        Ok(request) => request,
        Err(thread::CloneError::Invalid) => return abi::errno(abi::EINVAL),
        Err(thread::CloneError::BadTls) => return abi::errno(abi::EPERM),
    };
    let tid_size = size_of::<i32>();
    if request.parent_settid && !scheduler::current_user_writable(parent_tid as usize, tid_size) {
        return abi::errno(abi::EFAULT);
    }
    if (request.child_settid || request.child_cleartid)
        && !scheduler::current_user_writable(child_tid as usize, tid_size)
    {
        return abi::errno(abi::EFAULT);
    }
    if let Some(stack) = request.new_stack {
        let word = size_of::<u64>() as u64;
        if stack < word || !scheduler::current_user_writable((stack - word) as usize, word as usize)
        {
            return abi::errno(abi::EFAULT);
        }
    }
    match scheduler::clone_current(frame, &request, parent_tid, child_tid) {
        Ok(tid) => {
            crate::kprintln!(
                "clone: parent {} child {} flags {:#x}",
                scheduler::current_pid().unwrap_or(0),
                tid,
                flags
            );
            tid as u64
        }
        Err(error) => fork_errno(error),
    }
}

fn sys_set_tid_address(tidptr: u64) -> u64 {
    match scheduler::set_current_clear_child_tid(thread::tid_address(tidptr)) {
        Some(tid) => tid as u64,
        None => abi::errno(abi::ESRCH),
    }
}

/// Closes descriptors marked `FD_CLOEXEC` after a successful `execve`.
///
/// The table detaches them under the scheduler lock; pipe endpoints are dropped
/// and VFS open counts released afterwards, so neither destructor runs while
/// that lock is held.
fn close_cloexec_for_exec() {
    scheduler::unshare_current_files();
    let removed = match scheduler::take_cloexec_fds() {
        Ok(removed) => removed,
        Err(_) => return,
    };
    let nodes: Vec<u32> = removed.iter().filter_map(FdEntry::node).collect();
    drop(removed);
    for node in nodes {
        let _ = fs::close_node(node);
    }
}

fn sys_execve(frame: &mut SyscallFrame, path: u64, argv: u64, envp: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let argv = match user_strings(argv) {
        Ok(argv) => argv,
        Err(error) => return error,
    };
    let envp = match user_strings(envp) {
        Ok(envp) => envp,
        Err(error) => return error,
    };
    let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let envp_refs: Vec<&str> = envp.iter().map(String::as_str).collect();
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    let image = match binfmt_elf::load(&path, &argv_refs, &envp_refs, &cred) {
        Ok(image) => image,
        Err(error) => return load_errno(error),
    };
    if let Err(error) = scheduler::collapse_group_for_exec() {
        return scheduler_errno(error);
    }
    scheduler::release_clear_child_tid();
    let binfmt_elf::ExecImage {
        entry,
        stack_top,
        address_space,
        vma,
        heap_start,
        heap_break,
        exec_mode,
        exec_uid,
        exec_gid,
    } = image;
    let new_root = address_space.root();
    let old = match scheduler::replace_image(address_space, vma, heap_start, heap_break) {
        Ok(old) => old,
        Err(_) => return abi::errno(abi::EIO),
    };
    cpu::write_cr3(new_root);
    drop(old);
    scheduler::current_apply_exec_bits(exec_mode, exec_uid, exec_gid);
    // The image is committed; there is no error path left. Exec keeps the
    // blocked mask but resets caught dispositions and discards pending signals.
    let _ = scheduler::reset_signals_for_exec();
    close_cloexec_for_exec();
    frame.r15 = 0;
    frame.r14 = 0;
    frame.r13 = 0;
    frame.r12 = 0;
    frame.r11 = 0;
    frame.r10 = 0;
    frame.r9 = 0;
    frame.r8 = 0;
    frame.rbp = 0;
    frame.rdi = 0;
    frame.rsi = 0;
    frame.rdx = 0;
    frame.rcx = 0;
    frame.rbx = 0;
    frame.rax = 0;
    frame.user_rip = entry;
    frame.user_rsp = stack_top;
    frame.user_rflags = 0x202;
    crate::kprintln!(
        "execve: pid {} {}",
        scheduler::current_pid().unwrap_or(0),
        path
    );
    0
}

fn sys_waitpid(pid: u64, status: u64, options: u64) -> u64 {
    if options & !abi::WNOHANG != 0 {
        return abi::errno(abi::EINVAL);
    }
    let no_hang = options & abi::WNOHANG != 0;
    if !scheduler::current_user_writable(status as usize, 4) {
        return abi::errno(abi::EFAULT);
    }
    let target = match pid as i32 {
        -1 => WaitTarget::Any,
        value if value > 0 => WaitTarget::Pid(value as u32),
        _ => return abi::errno(abi::EINVAL),
    };
    loop {
        match scheduler::try_wait(target) {
            WaitResult::Reaped(child, exit_status) => {
                let wait_status = exit_status.wait_status();
                unsafe {
                    core::ptr::write_unaligned(status as *mut i32, wait_status);
                }
                crate::kprintln!("waitpid: reaped pid {}", child);
                return child as u64;
            }
            WaitResult::NoChild => return abi::errno(abi::ECHILD),
            WaitResult::Block => {
                if no_hang {
                    return 0;
                }
                // Reaping is retried at the top of the loop before `EINTR` is
                // reported, so a child that exited while blocked is collected
                // even when a `SIGCHLD`/other signal is pending.
                if scheduler::pending_interrupting().is_some() {
                    scheduler::note_interrupted_syscall(abi::SYS_WAITPID, true);
                    return abi::errno(abi::EINTR);
                }
                if let Err(error) = scheduler::block_on_child(target) {
                    return scheduler_errno(error);
                }
            }
        }
    }
}

fn sys_getpid() -> u64 {
    match scheduler::current_tgid() {
        Some(tgid) => tgid as u64,
        None => abi::errno(abi::ESRCH),
    }
}

fn sys_gettid() -> u64 {
    match scheduler::current_pid() {
        Some(pid) => pid as u64,
        None => abi::errno(abi::ESRCH),
    }
}

fn sys_arch_prctl(code: u64, address: u64) -> u64 {
    match code as u32 as u64 {
        abi::ARCH_SET_FS => {
            if !thread::valid_user_fs_base(address) {
                return abi::errno(abi::EPERM);
            }
            match scheduler::current_set_fs_base(address) {
                Ok(()) => 0,
                Err(error) => scheduler_errno(error),
            }
        }
        abi::ARCH_GET_FS => {
            if !scheduler::current_user_writable(address as usize, size_of::<u64>()) {
                return abi::errno(abi::EFAULT);
            }
            let base = cpu::read_fs_base();
            unsafe { core::ptr::write_unaligned(address as *mut u64, base) };
            0
        }
        _ => abi::errno(abi::EINVAL),
    }
}

fn sys_exit(code: u64) -> u64 {
    scheduler::exit_current(code as i32)
}

fn sys_exit_group(code: u64) -> u64 {
    scheduler::exit_group_current(code as i32)
}

fn signal_arg(signal: u64) -> Result<Option<Signal>, u64> {
    let raw_signal = signal as i32;
    if raw_signal < 0 {
        return Err(abi::errno(abi::EINVAL));
    }
    if raw_signal == 0 {
        return Ok(None);
    }
    match u8::try_from(raw_signal).ok().and_then(Signal::from_u8) {
        Some(signal) => Ok(Some(signal)),
        None => Err(abi::errno(abi::EINVAL)),
    }
}

fn futex_word(address: u64) -> Option<u32> {
    if !scheduler::current_user_readable(address as usize, size_of::<u32>()) {
        return None;
    }
    Some(unsafe { core::ptr::read_volatile(address as *const u32) })
}

fn futex_error(error: futex::FutexError) -> u64 {
    match error {
        futex::FutexError::Misaligned | futex::FutexError::BadBitset => abi::errno(abi::EINVAL),
        futex::FutexError::Full | futex::FutexError::AlreadyWaiting => abi::errno(abi::ENOMEM),
    }
}

fn futex_deadline(cmd: u32, timeout: u64) -> Result<Option<u64>, u64> {
    if timeout == 0 {
        return Ok(None);
    }
    if !scheduler::current_user_readable(timeout as usize, size_of::<poll::TimeSpec>()) {
        return Err(abi::errno(abi::EFAULT));
    }
    let spec = unsafe { core::ptr::read_unaligned(timeout as *const poll::TimeSpec) };
    match poll::timespec_to_ms(&spec) {
        None => Err(abi::errno(abi::EINVAL)),
        Some(ms) => Ok(Some(futex::wait_deadline(
            cmd == abi::FUTEX_WAIT_BITSET,
            scheduler::current_ticks(),
            ms as u64,
        ))),
    }
}

fn futex_wait(cmd: u32, uaddr: u64, val: u64, timeout: u64, val3: u64) -> u64 {
    let bitset = match futex::bitset_for(cmd, val3 as u32) {
        Ok(bitset) => bitset,
        Err(error) => return futex_error(error),
    };
    let key = match scheduler::futex_key(uaddr) {
        Ok(key) => key,
        Err(error) => return futex_error(error),
    };
    if futex_word(uaddr).is_none() {
        return abi::errno(abi::EFAULT);
    }
    let deadline = match futex_deadline(cmd, timeout) {
        Ok(deadline) => deadline,
        Err(error) => return error,
    };
    let expected = val as u32;
    if futex_word(uaddr) != Some(expected) {
        return abi::errno(abi::EAGAIN);
    }
    let pid = match scheduler::futex_prepare_wait(key, bitset) {
        Ok(pid) => pid,
        Err(error) => return futex_error(error),
    };
    if futex_word(uaddr) != Some(expected) {
        return if scheduler::futex_cancel(pid) {
            abi::errno(abi::EAGAIN)
        } else {
            0
        };
    }
    match scheduler::futex_sleep(pid, deadline) {
        WaitOutcome::Woken => 0,
        WaitOutcome::TimedOut => abi::errno(abi::ETIMEDOUT),
        WaitOutcome::Interrupted | WaitOutcome::Sleep => {
            scheduler::note_interrupted_syscall(abi::SYS_FUTEX, timeout == 0);
            abi::errno(abi::EINTR)
        }
    }
}

fn futex_wake_call(cmd: u32, uaddr: u64, val: u64, val3: u64) -> u64 {
    let bitset = match futex::bitset_for(cmd, val3 as u32) {
        Ok(bitset) => bitset,
        Err(error) => return futex_error(error),
    };
    let key = match scheduler::futex_key(uaddr) {
        Ok(key) => key,
        Err(error) => return futex_error(error),
    };
    if futex_word(uaddr).is_none() {
        return abi::errno(abi::EFAULT);
    }
    scheduler::futex_wake_key(key, futex::count_arg(val), bitset) as u64
}

fn futex_requeue(cmd: u32, uaddr: u64, val: u64, val2: u64, uaddr2: u64, val3: u64) -> u64 {
    let source = match scheduler::futex_key(uaddr) {
        Ok(key) => key,
        Err(error) => return futex_error(error),
    };
    let target = match scheduler::futex_key(uaddr2) {
        Ok(key) => key,
        Err(error) => return futex_error(error),
    };
    let Some(current) = futex_word(uaddr) else {
        return abi::errno(abi::EFAULT);
    };
    if futex_word(uaddr2).is_none() {
        return abi::errno(abi::EFAULT);
    }
    if cmd == abi::FUTEX_CMP_REQUEUE && current != val3 as u32 {
        return abi::errno(abi::EAGAIN);
    }
    scheduler::futex_requeue_keys(source, target, futex::count_arg(val), futex::count_arg(val2))
        as u64
}

fn sys_futex(uaddr: u64, op: u64, val: u64, timeout: u64, uaddr2: u64, val3: u64) -> u64 {
    let Some(op) = futex::parse_op(op as u32) else {
        return abi::errno(abi::ENOSYS);
    };
    match op.cmd {
        abi::FUTEX_WAIT | abi::FUTEX_WAIT_BITSET => futex_wait(op.cmd, uaddr, val, timeout, val3),
        abi::FUTEX_WAKE | abi::FUTEX_WAKE_BITSET => futex_wake_call(op.cmd, uaddr, val, val3),
        abi::FUTEX_REQUEUE | abi::FUTEX_CMP_REQUEUE => {
            futex_requeue(op.cmd, uaddr, val, timeout, uaddr2, val3)
        }
        abi::FUTEX_FD
        | abi::FUTEX_WAKE_OP
        | abi::FUTEX_LOCK_PI
        | abi::FUTEX_UNLOCK_PI
        | abi::FUTEX_TRYLOCK_PI => abi::errno(abi::ENOSYS),
        _ => abi::errno(abi::ENOSYS),
    }
}

fn sys_tkill(tid: u64, signal: u64) -> u64 {
    let tid = tid as i32;
    if tid <= 0 {
        return abi::errno(abi::EINVAL);
    }
    let signal = match signal_arg(signal) {
        Ok(signal) => signal,
        Err(error) => return error,
    };
    match scheduler::send_signal_to_thread(None, tid as u32, signal) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_tgkill(tgid: u64, tid: u64, signal: u64) -> u64 {
    let tgid = tgid as i32;
    let tid = tid as i32;
    if tgid <= 0 || tid <= 0 {
        return abi::errno(abi::EINVAL);
    }
    let signal = match signal_arg(signal) {
        Ok(signal) => signal,
        Err(error) => return error,
    };
    match scheduler::send_signal_to_thread(Some(tgid as u32), tid as u32, signal) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_kill(pid: u64, signal: u64) -> u64 {
    let signal = match signal_arg(signal) {
        Ok(signal) => signal,
        Err(error) => return error,
    };

    let result = match pid as i32 {
        target if target > 0 => match signal {
            Some(signal) => scheduler::send_signal(target as u32, signal),
            None => scheduler::check_signal_target(target as u32),
        },
        // No process groups: pid 0 means the calling process.
        0 => match scheduler::current_tgid() {
            Some(current) => match signal {
                Some(signal) => scheduler::send_signal(current, signal),
                None => Ok(()),
            },
            None => Err(SignalError::NoCurrentProcess),
        },
        // Broadcast to every process this one may signal, except init and self.
        -1 => scheduler::send_signal_all(signal),
        _ => return abi::errno(abi::EINVAL),
    };
    match result {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_sigaction(frame: &SyscallFrame, sig: u64, act: u64, oldact: u64) -> u64 {
    if frame.r10 != abi::SIGSET_SIZE as u64 {
        return abi::errno(abi::EINVAL);
    }
    let signal = match u8::try_from(sig).ok().and_then(Signal::from_u8) {
        Some(signal) => signal,
        None => return abi::errno(abi::EINVAL),
    };
    // SIGKILL/SIGSTOP have no queryable disposition, as on Linux.
    if signal.is_uncatchable() {
        return abi::errno(abi::EINVAL);
    }
    let action_size = size_of::<abi::KernelSigAction>();
    if act != 0 && !scheduler::current_user_readable(act as usize, action_size) {
        return abi::errno(abi::EFAULT);
    }
    if oldact != 0 && !scheduler::current_user_writable(oldact as usize, action_size) {
        return abi::errno(abi::EFAULT);
    }

    let previous = if act != 0 {
        let raw = unsafe { core::ptr::read_unaligned(act as *const abi::KernelSigAction) };
        match scheduler::install_signal_action(signal, action_from_user(raw)) {
            Ok(previous) => previous,
            Err(error) => return signal_errno(error),
        }
    } else {
        match scheduler::signal_action(signal) {
            Ok(action) => action,
            Err(error) => return signal_errno(error),
        }
    };

    if oldact != 0 {
        let outgoing = action_to_user(previous);
        unsafe { core::ptr::write_unaligned(oldact as *mut abi::KernelSigAction, outgoing) };
    }
    0
}

fn sys_sigprocmask(frame: &SyscallFrame, how: u64, set: u64, oldset: u64) -> u64 {
    if frame.r10 != abi::SIGSET_SIZE as u64 {
        return abi::errno(abi::EINVAL);
    }
    if how > scheduler::SIG_SETMASK {
        return abi::errno(abi::EINVAL);
    }
    if set != 0 && !scheduler::current_user_readable(set as usize, abi::SIGSET_SIZE) {
        return abi::errno(abi::EFAULT);
    }
    if oldset != 0 && !scheduler::current_user_writable(oldset as usize, abi::SIGSET_SIZE) {
        return abi::errno(abi::EFAULT);
    }

    let previous = if set != 0 {
        let bits = unsafe { core::ptr::read_unaligned(set as *const u64) };
        match scheduler::set_blocked_signals(how, SigSet::from_bits(bits)) {
            Ok(previous) => previous,
            Err(error) => return signal_errno(error),
        }
    } else {
        match scheduler::blocked_signals() {
            Ok(previous) => previous,
            Err(error) => return signal_errno(error),
        }
    };

    if oldset != 0 {
        unsafe { core::ptr::write_unaligned(oldset as *mut u64, previous.bits()) };
    }
    0
}

/// `rt_sigreturn`: restores the context saved by the last delivery.
///
/// The trampoline runs one word into the frame (`rsp == frame + 8`), so
/// [`signal::locate_frame`] walks back to the base. Everything read here is
/// user-writable, so the magic, stack range, selectors and resume addresses
/// are all revalidated before any register is trusted.
fn sys_sigreturn(frame: &mut SyscallFrame) -> u64 {
    let Some(signal_frame) = read_signal_frame(frame.user_rsp) else {
        // Linux turns a corrupt `rt_sigreturn` into SIGSEGV; Rinux has no
        // recoverable kernel frame to return to, so terminate instead.
        scheduler::exit_current_signaled(Signal::SEGV);
    };
    let saved = signal_frame.context;
    if saved.cs != gdt::USER_CODE_RPL3 as u64
        || saved.ss != gdt::USER_DATA_RPL3 as u64
        || !user_executable(saved.rip)
        || !uaccess::stack_valid(saved.rsp as usize, 0)
    {
        scheduler::exit_current_signaled(Signal::SEGV);
    }
    if scheduler::finish_sigreturn(SigSet::from_bits(signal_frame.saved_mask)).is_err() {
        scheduler::exit_current_signaled(Signal::SEGV);
    }
    let mut context = UserContext::from_sig_context(saved);
    context.rflags = signal::sanitize_rflags(saved.rflags);
    context.write_to_syscall_frame(frame);
    // Returning `rax` here makes `syscall.S` store the restored value, not a
    // syscall return code, into the interrupted register.
    context.rax
}

/// Validates and copies the frame the trampoline pointed at.
fn read_signal_frame(user_rsp: u64) -> Option<SignalFrame> {
    let stack = StackRange {
        base: uaccess::STACK_BASE as u64,
        top: uaccess::STACK_TOP as u64,
    };
    let address = signal::locate_frame(user_rsp, stack)?;
    let frame = unsafe { SignalFrame::read_from(address) };
    if frame.signal().is_none() {
        return None;
    }
    Some(frame)
}

/// Whether `rip` may be resumed: an executable VMA (program text, the
/// trampoline page or an executable anonymous mapping).
fn user_executable(address: u64) -> bool {
    scheduler::current_user_executable(address as usize, 1)
}

fn user_path(pointer: u64) -> Result<String, u64> {
    let mut bytes = Vec::new();
    for offset in 0..MAX_PATH_BYTES {
        let address = (pointer as usize)
            .checked_add(offset)
            .ok_or_else(|| abi::errno(abi::EFAULT))?;
        if !scheduler::current_user_readable(address, 1) {
            return Err(abi::errno(abi::EFAULT));
        }
        let byte = unsafe { core::ptr::read_volatile(address as *const u8) };
        if byte == 0 {
            return core::str::from_utf8(&bytes)
                .map(String::from)
                .map_err(|_| abi::errno(abi::EINVAL));
        }
        bytes.push(byte);
    }
    Err(abi::errno(abi::ENAMETOOLONG))
}

fn user_strings(pointer: u64) -> Result<Vec<String>, u64> {
    if pointer == 0 {
        return Ok(Vec::new());
    }
    let mut strings = Vec::new();
    let mut total = 0usize;
    for index in 0..=elf::MAX_ARGS {
        let address = (pointer as usize)
            .checked_add(index * 8)
            .ok_or_else(|| abi::errno(abi::EFAULT))?;
        if !scheduler::current_user_readable(address, 8) {
            return Err(abi::errno(abi::EFAULT));
        }
        let string_pointer = unsafe { core::ptr::read_unaligned(address as *const u64) };
        if string_pointer == 0 {
            return Ok(strings);
        }
        let string = user_string(string_pointer)?;
        total = total
            .checked_add(string.len() + 1)
            .ok_or_else(|| abi::errno(abi::E2BIG))?;
        if total > elf::MAX_ARG_BYTES {
            return Err(abi::errno(abi::E2BIG));
        }
        strings.push(string);
    }
    Err(abi::errno(abi::E2BIG))
}

fn user_string(pointer: u64) -> Result<String, u64> {
    let mut bytes = Vec::new();
    for offset in 0..=elf::MAX_STRING {
        let address = (pointer as usize)
            .checked_add(offset)
            .ok_or_else(|| abi::errno(abi::EFAULT))?;
        if !scheduler::current_user_readable(address, 1) {
            return Err(abi::errno(abi::EFAULT));
        }
        let byte = unsafe { core::ptr::read_volatile(address as *const u8) };
        if byte == 0 {
            return core::str::from_utf8(&bytes)
                .map(String::from)
                .map_err(|_| abi::errno(abi::EINVAL));
        }
        if offset == elf::MAX_STRING {
            return Err(abi::errno(abi::E2BIG));
        }
        bytes.push(byte);
    }
    Err(abi::errno(abi::E2BIG))
}

fn action_from_user(raw: abi::KernelSigAction) -> SigAction {
    SigAction {
        handler: raw.handler,
        flags: raw.flags,
        restorer: raw.restorer,
        mask: SigSet::from_bits(raw.mask),
    }
}

fn action_to_user(action: SigAction) -> abi::KernelSigAction {
    abi::KernelSigAction {
        handler: action.handler,
        flags: action.flags,
        restorer: action.restorer,
        mask: action.mask.bits(),
    }
}

fn sys_ioctl(fd: u64, request: u64, arg: u64) -> u64 {
    let entry = match scheduler::current_fd_entry(fd as u32) {
        Ok(entry) => entry,
        Err(error) => return fd_errno(error),
    };
    let is_tty = matches!(entry, FdEntry::Keyboard | FdEntry::Console);
    if !is_tty {
        return abi::errno(abi::ENOTTY);
    }
    let req = request as u32;
    match req {
        tty::TCGETS => {
            if !scheduler::current_user_writable(arg as usize, core::mem::size_of::<tty::Termios>()) {
                return abi::errno(abi::EFAULT);
            }
            let termios = cpu::without_interrupts(|| scheduler::TTY.lock().termios);
            unsafe { core::ptr::write_unaligned(arg as *mut tty::Termios, termios) };
            0
        }
        tty::TCSETS | tty::TCSETSW | tty::TCSETSF => {
            if !scheduler::current_user_readable(arg as usize, core::mem::size_of::<tty::Termios>()) {
                return abi::errno(abi::EFAULT);
            }
            let new_termios =
                unsafe { core::ptr::read_unaligned(arg as *const tty::Termios) };
            cpu::without_interrupts(|| scheduler::TTY.lock().termios = new_termios);
            0
        }
        tty::TIOCGWINSZ => {
            if !scheduler::current_user_writable(arg as usize, core::mem::size_of::<tty::Winsize>()) {
                return abi::errno(abi::EFAULT);
            }
            let ws = cpu::without_interrupts(|| scheduler::TTY.lock().winsize);
            unsafe { core::ptr::write_unaligned(arg as *mut tty::Winsize, ws) };
            0
        }
        tty::TIOCSWINSZ => {
            if !scheduler::current_user_readable(arg as usize, core::mem::size_of::<tty::Winsize>()) {
                return abi::errno(abi::EFAULT);
            }
            let ws = unsafe { core::ptr::read_unaligned(arg as *const tty::Winsize) };
            cpu::without_interrupts(|| scheduler::TTY.lock().winsize = ws);
            0
        }
        tty::TIOCGPGRP => {
            if !scheduler::current_user_writable(arg as usize, 4) {
                return abi::errno(abi::EFAULT);
            }
            let pgid = scheduler::get_foreground_pgid();
            unsafe { core::ptr::write_unaligned(arg as *mut i32, pgid as i32) };
            0
        }
        tty::TIOCSPGRP => {
            if !scheduler::current_user_readable(arg as usize, 4) {
                return abi::errno(abi::EFAULT);
            }
            let pgid = unsafe { core::ptr::read_unaligned(arg as *const i32) };
            if pgid <= 0 {
                return abi::errno(abi::EINVAL);
            }
            scheduler::set_foreground_pgid(pgid as u32);
            0
        }
        _ => abi::errno(abi::EINVAL),
    }
}

fn sys_setpgid(pid: u64, pgid: u64) -> u64 {
    let pid = pid as i32;
    let pgid = pgid as i32;
    if pid < 0 || pgid < 0 {
        return abi::errno(abi::EINVAL);
    }
    let target_pid = if pid == 0 {
        match scheduler::current_pid() {
            Some(p) => p,
            None => return abi::errno(abi::ESRCH),
        }
    } else {
        pid as u32
    };
    let new_pgid = if pgid == 0 { target_pid } else { pgid as u32 };
    match scheduler::set_pgid(target_pid, new_pgid) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_getpgid(pid: u64) -> u64 {
    let pid = pid as i32;
    if pid < 0 {
        return abi::errno(abi::EINVAL);
    }
    let target_pid = if pid == 0 {
        match scheduler::current_pid() {
            Some(p) => p,
            None => return abi::errno(abi::ESRCH),
        }
    } else {
        pid as u32
    };
    match scheduler::get_pgid(target_pid) {
        Some(pgid) => pgid as u64,
        None => abi::errno(abi::ESRCH),
    }
}

fn sys_setsid() -> u64 {
    match scheduler::set_current_sid() {
        Ok(sid) => sid as u64,
        Err(error) => signal_errno(error),
    }
}

fn sys_getsid(pid: u64) -> u64 {
    let pid = pid as i32;
    if pid < 0 {
        return abi::errno(abi::EINVAL);
    }
    let target_pid = if pid == 0 {
        match scheduler::current_pid() {
            Some(p) => p,
            None => return abi::errno(abi::ESRCH),
        }
    } else {
        pid as u32
    };
    match scheduler::get_sid(target_pid) {
        Some(sid) => sid as u64,
        None => abi::errno(abi::ESRCH),
    }
}

fn sys_umask(mask: u64) -> u64 {
    scheduler::current_umask(Some((mask as u16) & 0o777)) as u64
}

fn sys_getuid() -> u64 {
    scheduler::current_cred().map(|c| c.uid).unwrap_or(0) as u64
}

fn sys_getgid() -> u64 {
    scheduler::current_cred().map(|c| c.gid).unwrap_or(0) as u64
}

fn sys_geteuid() -> u64 {
    scheduler::current_cred().map(|c| c.euid).unwrap_or(0) as u64
}

fn sys_getegid() -> u64 {
    scheduler::current_cred().map(|c| c.egid).unwrap_or(0) as u64
}

fn sys_setuid(uid: u64) -> u64 {
    match scheduler::current_setuid(uid as u32) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_setgid(gid: u64) -> u64 {
    match scheduler::current_setgid(gid as u32) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn id_arg(value: u64) -> i64 {
    if value as u32 == u32::MAX {
        -1
    } else {
        (value as u32) as i64
    }
}

fn sys_setreuid(ruid: u64, euid: u64) -> u64 {
    match scheduler::current_setreuid(id_arg(ruid), id_arg(euid)) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_setregid(rgid: u64, egid: u64) -> u64 {
    match scheduler::current_setregid(id_arg(rgid), id_arg(egid)) {
        Ok(()) => 0,
        Err(error) => signal_errno(error),
    }
}

fn sys_access(path: u64, mode: u64) -> u64 {
    sys_faccessat2(abi::AT_FDCWD as u64, path, mode, 0)
}

fn sys_faccessat(dirfd: u64, path: u64, mode: u64) -> u64 {
    sys_faccessat2(dirfd, path, mode, 0)
}

fn sys_faccessat2(dirfd: u64, path: u64, mode: u64, flags: u64) -> u64 {
    let dirfd = dirfd as u32 as i32;
    if dirfd != abi::AT_FDCWD {
        return abi::errno(abi::EBADF);
    }
    let mode = mode as u32;
    if mode & !(abi::X_OK | abi::W_OK | abi::R_OK) != 0 {
        return abi::errno(abi::EINVAL);
    }
    let flags = flags as u32;
    if flags & !(abi::AT_EACCESS | abi::AT_SYMLINK_NOFOLLOW) != 0 {
        return abi::errno(abi::EINVAL);
    }
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mut cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    if flags & abi::AT_EACCESS == 0 {
        cred.euid = cred.uid;
        cred.egid = cred.gid;
    }
    let stat_result = if flags & abi::AT_SYMLINK_NOFOLLOW != 0 {
        fs::lstat_path(&path, &cred)
    } else {
        fs::stat_path(&path, &cred)
    };
    let stat = match stat_result {
        Ok(stat) => stat,
        Err(error) => return vfs_errno(error),
    };
    if mode == abi::F_OK as u32 {
        return 0;
    }
    if cred.check_access(stat.mode, stat.uid, stat.gid, mode as u8, false) {
        0
    } else {
        abi::errno(abi::EACCES)
    }
}

fn owner_arg(value: u64) -> Option<u32> {
    if value as u32 == u32::MAX {
        None
    } else {
        Some(value as u32)
    }
}

fn current_unix_time() -> u32 {
    (crate::arch::x86_64::pit::uptime_ms() / 1000) as u32
}

enum AtTarget {
    Path(String),
    Node(crate::fs::vfs::NodeId),
}

fn resolve_at(dirfd: u64, path_ptr: u64, flags: u32) -> Result<AtTarget, u64> {
    let dirfd = dirfd as u32 as i32;
    if path_ptr == 0 {
        return match scheduler::current_fd_entry(dirfd as u32) {
            Ok(FdEntry::File(file)) => Ok(AtTarget::Node(file.node)),
            Ok(_) => Err(abi::errno(abi::EBADF)),
            Err(error) => Err(fd_errno(error)),
        };
    }
    let path = user_path(path_ptr)?;
    if path.is_empty() && flags & abi::AT_EMPTY_PATH != 0 {
        return match scheduler::current_fd_entry(dirfd as u32) {
            Ok(FdEntry::File(file)) => Ok(AtTarget::Node(file.node)),
            Ok(_) => Err(abi::errno(abi::EBADF)),
            Err(error) => Err(fd_errno(error)),
        };
    }
    if dirfd != abi::AT_FDCWD {
        return Err(abi::errno(abi::EBADF));
    }
    Ok(AtTarget::Path(path))
}

fn sys_chmod(path: u64, mode: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mode = (mode as u16) & 0o7777;
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::chmod(&path, mode, &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_fchmod(fd: u64, mode: u64) -> u64 {
    let node = match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::File(file)) => file.node,
        Ok(_) => return abi::errno(abi::EBADF),
        Err(error) => return fd_errno(error),
    };
    let mode = (mode as u16) & 0o7777;
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::chmod_node(node, mode, &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_fchmodat(dirfd: u64, path: u64, mode: u64) -> u64 {
    if dirfd as u32 as i32 != abi::AT_FDCWD {
        return abi::errno(abi::EBADF);
    }
    sys_chmod(path, mode)
}

fn sys_chown(path: u64, uid: u64, gid: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::chown(&path, owner_arg(uid), owner_arg(gid), &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_lchown(path: u64, uid: u64, gid: u64) -> u64 {
    let path = match user_path(path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::lchown(&path, owner_arg(uid), owner_arg(gid), &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_fchown(fd: u64, uid: u64, gid: u64) -> u64 {
    let node = match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::File(file)) => file.node,
        Ok(_) => return abi::errno(abi::EBADF),
        Err(error) => return fd_errno(error),
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match fs::chown_node(node, owner_arg(uid), owner_arg(gid), &cred) {
        Ok(()) => 0,
        Err(error) => vfs_errno(error),
    }
}

fn sys_fchownat(dirfd: u64, path: u64, uid: u64, gid: u64, flags: u64) -> u64 {
    let flags = flags as u32;
    if flags & !(abi::AT_SYMLINK_NOFOLLOW | abi::AT_EMPTY_PATH) != 0 {
        return abi::errno(abi::EINVAL);
    }
    let uid = owner_arg(uid);
    let gid = owner_arg(gid);
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match resolve_at(dirfd, path, flags) {
        Ok(AtTarget::Node(node)) => match fs::chown_node(node, uid, gid, &cred) {
            Ok(()) => 0,
            Err(error) => vfs_errno(error),
        },
        Ok(AtTarget::Path(path)) => {
            let result = if flags & abi::AT_SYMLINK_NOFOLLOW != 0 {
                fs::lchown(&path, uid, gid, &cred)
            } else {
                fs::chown(&path, uid, gid, &cred)
            };
            match result {
                Ok(()) => 0,
                Err(error) => vfs_errno(error),
            }
        }
        Err(error) => error,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UserTimespec {
    sec: i64,
    nsec: i64,
}

fn sys_utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> u64 {
    let flags = flags as u32;
    if flags & !(abi::AT_SYMLINK_NOFOLLOW | abi::AT_EMPTY_PATH) != 0 {
        return abi::errno(abi::EINVAL);
    }
    let (atime, mtime) = if times == 0 {
        (Some(current_unix_time()), Some(current_unix_time()))
    } else {
        if !scheduler::current_user_readable(times as usize, size_of::<[UserTimespec; 2]>()) {
            return abi::errno(abi::EFAULT);
        }
        let raw = unsafe { core::ptr::read_unaligned(times as *const [UserTimespec; 2]) };
        let converted = match (convert_timespec(raw[0]), convert_timespec(raw[1])) {
            (Ok(a), Ok(m)) => (a, m),
            (Err(e), _) | (_, Err(e)) => return e,
        };
        converted
    };
    let cred = match scheduler::current_cred() {
        Some(cred) => cred,
        None => return abi::errno(abi::ESRCH),
    };
    match resolve_at(dirfd, path, flags) {
        Ok(AtTarget::Node(node)) => match fs::utimens_node(node, atime, mtime, &cred) {
            Ok(()) => 0,
            Err(error) => vfs_errno(error),
        },
        Ok(AtTarget::Path(path)) => {
            let follow = flags & abi::AT_SYMLINK_NOFOLLOW == 0;
            match fs::utimens(&path, atime, mtime, &cred, follow) {
                Ok(()) => 0,
                Err(error) => vfs_errno(error),
            }
        }
        Err(error) => error,
    }
}

fn convert_timespec(ts: UserTimespec) -> Result<Option<u32>, u64> {
    if ts.nsec == abi::UTIME_OMIT {
        Ok(None)
    } else if ts.nsec == abi::UTIME_NOW {
        Ok(Some(current_unix_time()))
    } else if ts.nsec < 0 || ts.nsec > 999_999_999 || ts.sec < 0 {
        Err(abi::errno(abi::EINVAL))
    } else {
        Ok(Some(ts.sec as u32))
    }
}

fn signal_errno(error: SignalError) -> u64 {
    match error {
        SignalError::NotInitialized | SignalError::NoCurrentProcess => abi::errno(abi::ESRCH),
        SignalError::NoSuchProcess => abi::errno(abi::ESRCH),
        SignalError::PermissionDenied => abi::errno(abi::EPERM),
        SignalError::Uncatchable
        | SignalError::UnsupportedFlags
        | SignalError::InvalidHandler
        | SignalError::InvalidHow => abi::errno(abi::EINVAL),
    }
}

fn fd_errno(error: FdError) -> u64 {
    match error {
        FdError::InvalidFd | FdError::NoProcess => abi::errno(abi::EBADF),
        FdError::NoFreeFd => abi::errno(abi::EMFILE),
    }
}

fn map_errno(error: MapError) -> u64 {
    match error {
        MapError::Invalid | MapError::Protected => abi::errno(abi::EINVAL),
        MapError::NoMemory => abi::errno(abi::ENOMEM),
    }
}

fn fork_errno(error: ForkError) -> u64 {
    match error {
        ForkError::NoCurrent => abi::errno(abi::ESRCH),
        ForkError::NoFreeSlot | ForkError::PidExhausted | ForkError::QueueFull => {
            abi::errno(abi::EAGAIN)
        }
        ForkError::OutOfMemory => abi::errno(abi::ENOMEM),
        ForkError::Invalid => abi::errno(abi::EINVAL),
        ForkError::GroupExiting => abi::errno(abi::EAGAIN),
    }
}

fn scheduler_errno(error: SchedulerError) -> u64 {
    match error {
        SchedulerError::NotInitialized | SchedulerError::NoCurrentProcess => {
            abi::errno(abi::ESRCH)
        }
        SchedulerError::KeyboardQueueFull => abi::errno(abi::EAGAIN),
        SchedulerError::PipeTableFull => abi::errno(abi::ENFILE),
        SchedulerError::InvalidPipe => abi::errno(abi::EBADF),
        SchedulerError::AlreadyInitialized => abi::errno(abi::EIO),
        SchedulerError::Interrupted => abi::errno(abi::EINTR),
    }
}

fn load_errno(error: LoadError) -> u64 {
    abi::errno(error.errno())
}

fn vfs_errno(error: VfsError) -> u64 {
    match error {
        VfsError::NotMounted => abi::errno(abi::EIO),
        VfsError::NotFound => abi::errno(abi::ENOENT),
        VfsError::NotDirectory => abi::errno(abi::ENOTDIR),
        VfsError::NotFile => abi::errno(abi::EISDIR),
        VfsError::AlreadyExists => abi::errno(abi::EEXIST),
        VfsError::NotEmpty => abi::errno(abi::ENOTEMPTY),
        VfsError::Busy => abi::errno(abi::EBUSY),
        VfsError::InvalidArgument => abi::errno(abi::EINVAL),
        VfsError::InvalidPath => abi::errno(abi::EINVAL),
        VfsError::InvalidOffset => abi::errno(abi::EINVAL),
        VfsError::Corrupt => abi::errno(abi::EIO),
        VfsError::Device => abi::errno(abi::EIO),
        VfsError::Unsupported => abi::errno(abi::EOPNOTSUPP),
        VfsError::ReadOnly => abi::errno(abi::EROFS),
        VfsError::NoSpace => abi::errno(abi::ENOSPC),
        VfsError::FileTooLarge => abi::errno(abi::EFBIG),
        VfsError::CrossDevice => abi::errno(abi::EXDEV),
        VfsError::Permission => abi::errno(abi::EPERM),
        VfsError::Access => abi::errno(abi::EACCES),
        VfsError::Loop => abi::errno(abi::ELOOP),
        VfsError::NoSuchDevice => abi::errno(abi::ENXIO),
        VfsError::NotSocket => abi::errno(abi::ECONNREFUSED),
    }
}

fn install_poll_sigmask(sigmask_ptr: u64, sigsetsize: u64) -> Option<crate::proc::signal::SigSet> {
    if sigmask_ptr == 0 {
        return None;
    }
    if sigsetsize != abi::SIGSET_SIZE as u64 {
        return None;
    }
    if !scheduler::current_user_readable(sigmask_ptr as usize, abi::SIGSET_SIZE) {
        return None;
    }
    let bits = unsafe { core::ptr::read_unaligned(sigmask_ptr as *const u64) };
    let new_mask = SigSet::from_bits(bits).without_uncatchable();
    let original = scheduler::blocked_signals().ok()?;
    let _ = scheduler::set_blocked_signals(scheduler::SIG_SETMASK, new_mask);
    scheduler::set_saved_sigmask(original);
    Some(original)
}

fn restore_poll_sigmask(saved: Option<crate::proc::signal::SigSet>) {
    if let Some(mask) = saved {
        let _ = scheduler::set_blocked_signals(scheduler::SIG_SETMASK, mask);
        let _ = scheduler::take_saved_sigmask();
    }
}

type PollSubs = [Option<(usize, PipeDirection)>; 2];

fn fd_poll_revents(entry: &FdEntry, events: i16) -> (i16, bool, PollSubs) {
    match entry {
        FdEntry::Keyboard => {
            let can_read = ps2::cooked_available();
            let r = if can_read { poll::POLLIN | poll::POLLRDNORM } else { 0 };
            let r = r & (events | poll::POLLERR | poll::POLLHUP);
            let wait_kbd = !can_read && (events & (poll::POLLIN | poll::POLLRDNORM)) != 0;
            (r, wait_kbd, [None, None])
        }
        FdEntry::Console => {
            let r = (poll::POLLOUT | poll::POLLWRNORM) & (events | poll::POLLERR | poll::POLLHUP);
            (r, false, [None, None])
        }
        FdEntry::File(file) => {
            let flags = file.flags() & abi::O_ACCMODE;
            let readable = flags != abi::O_WRONLY;
            let writable = flags != abi::O_RDONLY;
            let mut r: i16 = 0;
            if readable && (events & (poll::POLLIN | poll::POLLRDNORM)) != 0 {
                r |= poll::POLLIN | poll::POLLRDNORM;
            }
            if writable && (events & (poll::POLLOUT | poll::POLLWRNORM)) != 0 {
                r |= poll::POLLOUT | poll::POLLWRNORM;
            }
            (r, false, [None, None])
        }
        FdEntry::Pipe(end) => {
            let dir = if end.direction() == PipeDirection::Read {
                PipeDirection::Read
            } else {
                PipeDirection::Write
            };
            let (ready_bit, ready) = match dir {
                PipeDirection::Read => (poll::POLLIN | poll::POLLRDNORM, end.readable()),
                PipeDirection::Write => (poll::POLLOUT | poll::POLLWRNORM, end.writable()),
            };
            let r = if ready { ready_bit & (events | poll::POLLERR | poll::POLLHUP) } else { 0 };
            if end.direction() == PipeDirection::Write && end.writable() {
                let state = r;
                let _ = state;
            }
            let wait_pipe = if !ready && (events & ready_bit) != 0 {
                Some((end.id(), dir))
            } else {
                None
            };
            (r, false, [wait_pipe, None])
        }
        FdEntry::Socket(socket) => {
            let r = UnixSocket::poll_events(socket, events);
            let id = UnixSocket::id(socket);
            let want_in = events & (poll::POLLIN | poll::POLLRDNORM) != 0;
            let want_out = events & (poll::POLLOUT | poll::POLLWRNORM) != 0;
            let wait_in = if r == 0 && want_in { Some((id, PipeDirection::Read)) } else { None };
            let wait_out = if r == 0 && want_out {
                Some((UnixSocket::write_wait_id(socket), PipeDirection::Write))
            } else {
                None
            };
            (r, false, [wait_in, wait_out])
        }
    }
}

fn do_poll(
    pollfds: &mut [poll::PollFd],
    entries: &[Option<FdEntry>],
    deadline: Option<u64>,
    syscall_number: u64,
) -> u64 {
    let nfds = pollfds.len();
    loop {
        let mut total: i32 = 0;
        let mut want_kbd = false;
        let mut pipe_subs = [(0usize, PipeDirection::Read); poll::MAX_POLL_FDS * 2];
        let mut pipe_count = 0;

        for i in 0..nfds {
            pollfds[i].revents = 0;
            if pollfds[i].fd < 0 {
                continue;
            }
            match &entries[i] {
                None => {
                    pollfds[i].revents = poll::POLLNVAL;
                    total += 1;
                }
                Some(entry) => {
                    let (rev, kbd, pipe_sub) =
                        fd_poll_revents(entry, pollfds[i].events);
                    if rev != 0 {
                        pollfds[i].revents = rev;
                        total += 1;
                    }
                    if kbd {
                        want_kbd = true;
                    }
                    for sub in pipe_sub.into_iter().flatten() {
                        if pipe_count < poll::MAX_POLL_FDS * 2 {
                            pipe_subs[pipe_count] = sub;
                            pipe_count += 1;
                        }
                    }
                }
            }
        }

        if total > 0 {
            return total as u64;
        }

        if let Some(d) = deadline {
            if scheduler::current_ticks() >= d {
                return 0;
            }
        }

        if scheduler::pending_interrupting().is_some() {
            scheduler::note_interrupted_syscall(syscall_number, false);
            return abi::errno(abi::EINTR);
        }

        let pipe_snap: [(usize, PipeDirection); poll::MAX_POLL_FDS * 2] =
            core::array::from_fn(|i| if i < pipe_count { pipe_subs[i] } else { (0, PipeDirection::Read) });
        let pc = pipe_count;
        let kb = want_kbd;

        let _ = scheduler::block_on_poll(
            deadline,
            kb,
            &pipe_snap[..pc],
            || {
                if kb && ps2::cooked_available() {
                    return true;
                }
                (0..nfds).any(|i| {
                    pollfds[i].fd >= 0
                        && match &entries[i] {
                            None => true,
                            Some(entry) => fd_poll_revents(entry, pollfds[i].events).0 != 0,
                        }
                })
            },
        );
    }
}

fn sys_poll(fds: u64, nfds: u64, timeout: u64) -> u64 {
    if nfds > poll::MAX_POLL_FDS as u64 {
        return abi::errno(abi::EINVAL);
    }
    let nfds = nfds as usize;
    let fds_size = nfds * size_of::<poll::PollFd>();
    if fds_size > 0 {
        if !scheduler::current_user_readable(fds as usize, fds_size) {
            return abi::errno(abi::EFAULT);
        }
        if !scheduler::current_user_writable(fds as usize, fds_size) {
            return abi::errno(abi::EFAULT);
        }
    }
    let timeout_ms = timeout as i32;
    let deadline = if timeout_ms < 0 {
        None
    } else {
        let ms = timeout_ms as u64;
        let ticks = poll::ms_to_ticks(ms, 100);
        Some(scheduler::current_ticks() + ticks)
    };
    let mut pollfds = [poll::PollFd { fd: -1, events: 0, revents: 0 }; poll::MAX_POLL_FDS];
    let mut entries: [Option<FdEntry>; poll::MAX_POLL_FDS] = core::array::from_fn(|_| None);
    if nfds > 0 {
        let src = unsafe { core::slice::from_raw_parts(fds as *const poll::PollFd, nfds) };
        pollfds[..nfds].copy_from_slice(src);
    }
    for i in 0..nfds {
        if pollfds[i].fd >= 0 {
            entries[i] = scheduler::current_fd_entry(pollfds[i].fd as u32).ok();
        }
    }
    let result = do_poll(&mut pollfds[..nfds], &entries[..nfds], deadline, abi::SYS_POLL);
    if nfds > 0 {
        let dst = unsafe { core::slice::from_raw_parts_mut(fds as *mut poll::PollFd, nfds) };
        for i in 0..nfds {
            dst[i].revents = pollfds[i].revents;
        }
    }
    result
}

fn sys_ppoll(
    _frame: &SyscallFrame,
    fds: u64,
    nfds: u64,
    ts_ptr: u64,
    sigmask_ptr: u64,
    sigsetsize: u64,
) -> u64 {
    if nfds > poll::MAX_POLL_FDS as u64 {
        return abi::errno(abi::EINVAL);
    }
    let nfds = nfds as usize;
    let fds_size = nfds * size_of::<poll::PollFd>();
    if fds_size > 0 {
        if !scheduler::current_user_readable(fds as usize, fds_size) {
            return abi::errno(abi::EFAULT);
        }
        if !scheduler::current_user_writable(fds as usize, fds_size) {
            return abi::errno(abi::EFAULT);
        }
    }
    let deadline = if ts_ptr == 0 {
        None
    } else {
        if !scheduler::current_user_readable(ts_ptr as usize, size_of::<poll::TimeSpec>()) {
            return abi::errno(abi::EFAULT);
        }
        let ts = unsafe { core::ptr::read_unaligned(ts_ptr as *const poll::TimeSpec) };
        match poll::timespec_to_ms(&ts) {
            None => return abi::errno(abi::EINVAL),
            Some(ms) => {
                let ticks = poll::ms_to_ticks(ms as u64, 100);
                Some(scheduler::current_ticks() + ticks)
            }
        }
    };
    let saved = install_poll_sigmask(sigmask_ptr, sigsetsize);
    let mut pollfds = [poll::PollFd { fd: -1, events: 0, revents: 0 }; poll::MAX_POLL_FDS];
    let mut entries: [Option<FdEntry>; poll::MAX_POLL_FDS] = core::array::from_fn(|_| None);
    if nfds > 0 {
        let src = unsafe { core::slice::from_raw_parts(fds as *const poll::PollFd, nfds) };
        pollfds[..nfds].copy_from_slice(src);
    }
    for i in 0..nfds {
        if pollfds[i].fd >= 0 {
            entries[i] = scheduler::current_fd_entry(pollfds[i].fd as u32).ok();
        }
    }
    let result = do_poll(&mut pollfds[..nfds], &entries[..nfds], deadline, abi::SYS_PPOLL);
    restore_poll_sigmask(saved);
    if nfds > 0 && result != abi::errno(abi::EINTR) {
        let dst = unsafe { core::slice::from_raw_parts_mut(fds as *mut poll::PollFd, nfds) };
        for i in 0..nfds {
            dst[i].revents = pollfds[i].revents;
        }
    }
    result
}

fn select_fds_to_pollfds(
    nfds: u32,
    readfds: u64,
    writefds: u64,
    exceptfds: u64,
    pollfds: &mut [poll::PollFd],
    entries: &mut [Option<FdEntry>],
) -> Result<usize, u64> {
    let mut count = 0;
    for fd in 0..nfds {
        let mut events: i16 = 0;
        if readfds != 0 {
            let set = unsafe { core::ptr::read_unaligned(readfds as *const poll::FdSet) };
            if poll::fdset_isset(set, fd) {
                events |= poll::POLLIN | poll::POLLRDNORM;
            }
        }
        if writefds != 0 {
            let set = unsafe { core::ptr::read_unaligned(writefds as *const poll::FdSet) };
            if poll::fdset_isset(set, fd) {
                events |= poll::POLLOUT | poll::POLLWRNORM;
            }
        }
        if exceptfds != 0 {
            let set = unsafe { core::ptr::read_unaligned(exceptfds as *const poll::FdSet) };
            if poll::fdset_isset(set, fd) {
                events |= poll::POLLPRI;
            }
        }
        if events != 0 {
            if count >= poll::MAX_POLL_FDS {
                return Err(abi::errno(abi::EINVAL));
            }
            let entry = match scheduler::current_fd_entry(fd) {
                Ok(e) => e,
                Err(_) => return Err(abi::errno(abi::EBADF)),
            };
            pollfds[count] = poll::PollFd { fd: fd as i32, events, revents: 0 };
            entries[count] = Some(entry);
            count += 1;
        }
    }
    Ok(count)
}

fn write_select_results(
    pollfds: &[poll::PollFd],
    nfds: u32,
    readfds: u64,
    writefds: u64,
    exceptfds: u64,
) -> i32 {
    let requested = |pointer: u64| -> poll::FdSet {
        if pointer == 0 {
            0
        } else {
            unsafe { core::ptr::read_unaligned(pointer as *const poll::FdSet) }
        }
    };
    let (rd_in, wr_in, ex_in) = (requested(readfds), requested(writefds), requested(exceptfds));
    let mut rd: poll::FdSet = 0;
    let mut wr: poll::FdSet = 0;
    let mut ex: poll::FdSet = 0;
    let mut total = 0i32;
    for pfd in pollfds {
        if pfd.fd < 0 || pfd.fd as u32 >= nfds {
            continue;
        }
        let fd = pfd.fd as u32;
        if poll::fdset_isset(rd_in, fd) && pfd.revents & poll::READ_EVENTS != 0 {
            poll::fdset_set(&mut rd, fd);
            total += 1;
        }
        if poll::fdset_isset(wr_in, fd) && pfd.revents & poll::WRITE_EVENTS != 0 {
            poll::fdset_set(&mut wr, fd);
            total += 1;
        }
        if poll::fdset_isset(ex_in, fd) && pfd.revents & poll::EXCEPT_EVENTS != 0 {
            poll::fdset_set(&mut ex, fd);
            total += 1;
        }
    }
    if readfds != 0 {
        unsafe { core::ptr::write_unaligned(readfds as *mut poll::FdSet, rd) };
    }
    if writefds != 0 {
        unsafe { core::ptr::write_unaligned(writefds as *mut poll::FdSet, wr) };
    }
    if exceptfds != 0 {
        unsafe { core::ptr::write_unaligned(exceptfds as *mut poll::FdSet, ex) };
    }
    total
}

fn do_select(
    nfds: u32,
    readfds: u64,
    writefds: u64,
    exceptfds: u64,
    deadline: Option<u64>,
    syscall_number: u64,
) -> u64 {
    let mut pollfds = [poll::PollFd { fd: -1, events: 0, revents: 0 }; poll::MAX_POLL_FDS];
    let mut entries: [Option<FdEntry>; poll::MAX_POLL_FDS] = core::array::from_fn(|_| None);
    let count = match select_fds_to_pollfds(
        nfds, readfds, writefds, exceptfds, &mut pollfds, &mut entries,
    ) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let result = do_poll(&mut pollfds[..count], &entries[..count], deadline, syscall_number);
    if result == abi::errno(abi::EINTR) {
        return result;
    }
    if result > 0 {
        let total = write_select_results(&pollfds[..count], nfds, readfds, writefds, exceptfds);
        return total as u64;
    }
    if readfds != 0 {
        unsafe { core::ptr::write_unaligned(readfds as *mut poll::FdSet, 0u64) };
    }
    if writefds != 0 {
        unsafe { core::ptr::write_unaligned(writefds as *mut poll::FdSet, 0u64) };
    }
    if exceptfds != 0 {
        unsafe { core::ptr::write_unaligned(exceptfds as *mut poll::FdSet, 0u64) };
    }
    0
}

fn sys_select(nfds: u64, readfds: u64, writefds: u64, exceptfds: u64, timeout: u64) -> u64 {
    if nfds > 64 {
        return abi::errno(abi::EINVAL);
    }
    let nfds32 = nfds as u32;
    let fdset_size = poll::fdset_bytes(nfds32);
    if readfds != 0 && !scheduler::current_user_readable(readfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if writefds != 0 && !scheduler::current_user_readable(writefds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if exceptfds != 0 && !scheduler::current_user_readable(exceptfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if readfds != 0 && !scheduler::current_user_writable(readfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if writefds != 0 && !scheduler::current_user_writable(writefds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if exceptfds != 0 && !scheduler::current_user_writable(exceptfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    let deadline = if timeout == 0 {
        None
    } else {
        if !scheduler::current_user_readable(timeout as usize, size_of::<poll::TimeVal>()) {
            return abi::errno(abi::EFAULT);
        }
        let tv = unsafe { core::ptr::read_unaligned(timeout as *const poll::TimeVal) };
        match poll::timeval_to_ms(&tv) {
            None => return abi::errno(abi::EINVAL),
            Some(ms) => {
                let ticks = poll::ms_to_ticks(ms as u64, 100);
                Some(scheduler::current_ticks() + ticks)
            }
        }
    };
    do_select(nfds32, readfds, writefds, exceptfds, deadline, abi::SYS_SELECT)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pselect6Data {
    ss: u64,
    ss_len: u64,
}

fn sys_pselect6(
    _frame: &SyscallFrame,
    nfds: u64,
    readfds: u64,
    writefds: u64,
    exceptfds: u64,
    timeout: u64,
    sigdata: u64,
) -> u64 {
    if nfds > 64 {
        return abi::errno(abi::EINVAL);
    }
    let nfds32 = nfds as u32;
    let fdset_size = poll::fdset_bytes(nfds32);
    if readfds != 0 && !scheduler::current_user_readable(readfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if writefds != 0 && !scheduler::current_user_readable(writefds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if exceptfds != 0 && !scheduler::current_user_readable(exceptfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if readfds != 0 && !scheduler::current_user_writable(readfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if writefds != 0 && !scheduler::current_user_writable(writefds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    if exceptfds != 0 && !scheduler::current_user_writable(exceptfds as usize, fdset_size) {
        return abi::errno(abi::EFAULT);
    }
    let deadline = if timeout == 0 {
        None
    } else {
        if !scheduler::current_user_readable(timeout as usize, size_of::<poll::TimeSpec>()) {
            return abi::errno(abi::EFAULT);
        }
        let ts = unsafe { core::ptr::read_unaligned(timeout as *const poll::TimeSpec) };
        match poll::timespec_to_ms(&ts) {
            None => return abi::errno(abi::EINVAL),
            Some(ms) => {
                let ticks = poll::ms_to_ticks(ms as u64, 100);
                Some(scheduler::current_ticks() + ticks)
            }
        }
    };
    let (sigmask_ptr, sigsetsize) = if sigdata != 0 {
        if !scheduler::current_user_readable(sigdata as usize, size_of::<Pselect6Data>()) {
            return abi::errno(abi::EFAULT);
        }
        let d = unsafe { core::ptr::read_unaligned(sigdata as *const Pselect6Data) };
        (d.ss, d.ss_len)
    } else {
        (0, 0)
    };
    let saved = install_poll_sigmask(sigmask_ptr, sigsetsize);
    let result = do_select(nfds32, readfds, writefds, exceptfds, deadline, abi::SYS_PSELECT6);
    restore_poll_sigmask(saved);
    result
}

fn sys_mount(_source: u64, target: u64, fstype: u64, _flags: u64, _data: u64) -> u64 {
    let target = match user_path(target) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let fstype = match user_path(fstype) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match fs::stat_path(&target, &crate::proc::cred::Credentials::root()) {
        Ok(stat) if stat.kind == FileType::Directory => {}
        Ok(_) => return abi::errno(abi::ENOTDIR),
        Err(e) => return vfs_errno(e),
    }
    match fstype.as_str() {
        "ext2" => abi::errno(abi::EBUSY),
        "devfs" => {
            let seed = crate::proc::scheduler::current_ticks() | 1;
            match fs::mount_fs(&target, alloc::boxed::Box::new(crate::fs::devfs::DevFs::new(seed))) {
                Ok(()) => 0,
                Err(e) => vfs_errno(e),
            }
        }
        "procfs" => {
            match fs::mount_fs(&target, alloc::boxed::Box::new(crate::fs::procfs::ProcFs::new(
                alloc::boxed::Box::new(crate::fs::KernelProcInfo),
            ))) {
                Ok(()) => 0,
                Err(e) => vfs_errno(e),
            }
        }
        "tmpfs" => {
            match fs::mount_fs(&target, alloc::boxed::Box::new(crate::fs::tmpfs::TmpFs::new())) {
                Ok(()) => 0,
                Err(e) => vfs_errno(e),
            }
        }
        _ => abi::errno(abi::ENODEV),
    }
}

fn sys_umount2(target: u64, flags: u64) -> u64 {
    if flags != 0 && flags != abi::MNT_DETACH {
        return abi::errno(abi::EINVAL);
    }
    if flags == abi::MNT_DETACH {
        return abi::errno(abi::EINVAL);
    }
    let target = match user_path(target) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match fs::umount(&target) {
        Ok(()) => 0,
        Err(e) => vfs_errno(e),
    }
}

fn filetype_to_dtype(kind: FileType) -> u8 {
    match kind {
        FileType::Regular => 8,
        FileType::Directory => 4,
        FileType::CharDevice => 2,
        FileType::Symlink => 10,
        FileType::Socket => 12,
        FileType::Other => 0,
    }
}

fn write_dirent64(buf: &mut [u8], offset: usize, ino: u64, next_off: u64, dtype: u8, name: &[u8]) -> Option<usize> {
    let name_len = name.len();
    let base_size = size_of::<u64>() * 2 + size_of::<u16>() + size_of::<u8>();
    let total = (base_size + name_len + 1 + 7) & !7;
    if offset + total > buf.len() {
        return None;
    }
    let dst = &mut buf[offset..offset + total];
    dst[..8].copy_from_slice(&ino.to_ne_bytes());
    dst[8..16].copy_from_slice(&next_off.to_ne_bytes());
    dst[16..18].copy_from_slice(&(total as u16).to_ne_bytes());
    dst[18] = dtype;
    dst[19..19 + name_len].copy_from_slice(name);
    dst[19 + name_len] = 0;
    Some(total)
}

fn sys_getdents64(fd: u64, buf: u64, count: u64) -> u64 {
    let count = count as usize;
    if count == 0 {
        return 0;
    }
    if !scheduler::current_user_writable(buf as usize, count) {
        return abi::errno(abi::EFAULT);
    }
    let file_desc = match scheduler::current_fd_entry(fd as u32) {
        Ok(FdEntry::File(f)) => f,
        Ok(_) => return abi::errno(abi::ENOTDIR),
        Err(e) => return fd_errno(e),
    };
    let node = file_desc.node;
    let mut state = file_desc.state();
    let mut cursor = crate::fs::vfs::DirCursor {
        block: state.offset >> 16,
        offset: (state.offset & 0xFFFF) as u16,
    };
    let mut written = 0usize;
    let buf_slice = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, count) };
    loop {
        match fs::readdir(node, &mut cursor) {
            Err(e) => return vfs_errno(e),
            Ok(None) => break,
            Ok(Some(de)) => {
                let next_off = (cursor.block << 16) | (cursor.offset as u64);
                let dtype = filetype_to_dtype(de.kind);
                let name_bytes = de.name.as_bytes();
                match write_dirent64(buf_slice, written, de.node as u64, next_off, dtype, name_bytes) {
                    None => break,
                    Some(sz) => {
                        state.offset = next_off;
                        written += sz;
                    }
                }
            }
        }
    }
    written as u64
}
