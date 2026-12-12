use super::pipe::PipeEnd;
use crate::net::unix::SocketRef;
use super::vfs::{File, NodeId, O_APPEND, O_CLOEXEC, O_NONBLOCK};
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

pub const MAX_FDS: usize = 16;

/// Per-descriptor flags. These live on the descriptor slot, not on the shared
/// open file description, so `dup`/`fork` can share offsets and status flags
/// while keeping independent close-on-exec behaviour.
pub type FdFlags = u32;
pub const FD_CLOEXEC: FdFlags = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FdError {
    InvalidFd,
    NoFreeFd,
    NoProcess,
}

/// Mutable state of one open file description.
///
/// Every descriptor produced by `open`, `dup`, `dup2`, `dup3`, `fcntl` or
/// `fork` points at the same `FileDescription`, so they all observe the same
/// offset and status flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    pub offset: u64,
    pub flags: u32,
}

pub struct FileDescription {
    pub node: NodeId,
    state: SpinLock<FileState>,
}

impl FileDescription {
    pub fn new(file: File) -> Self {
        Self {
            node: file.node,
            state: SpinLock::new(FileState {
                offset: file.offset,
                flags: file.flags,
            }),
        }
    }

    /// Locks the shared offset/status state.
    ///
    /// Callers that move the file position must keep the guard across the I/O
    /// and the offset update, so two descriptors of the same description
    /// cannot race for the same offset.
    pub fn state(&self) -> crate::sync::SpinLockGuard<'_, FileState> {
        self.state.lock()
    }

    pub fn flags(&self) -> u32 {
        self.state.lock().flags
    }

    /// Test helper: moves the shared position directly, without I/O.
    #[allow(dead_code)]
    pub fn set_offset(&self, offset: u64) {
        self.state.lock().offset = offset;
    }

    /// Applies the mutable part of `fcntl(F_SETFL)`.
    ///
    /// The access mode and creation flags stay untouched; only `O_APPEND` and
    /// `O_NONBLOCK` can be changed after open.
    pub fn update_status_flags(&self, flags: u32) {
        const MUTABLE: u32 = O_APPEND | O_NONBLOCK;
        let mut state = self.state.lock();
        state.flags = (state.flags & !MUTABLE) | (flags & MUTABLE);
    }

    /// Test helper: reads the current description state as a `File`.
    #[allow(dead_code)]
    pub fn snapshot(&self) -> File {
        let state = self.state.lock();
        File {
            node: self.node,
            offset: state.offset,
            flags: state.flags,
        }
    }
}

impl fmt::Debug for FileDescription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock();
        formatter
            .debug_struct("FileDescription")
            .field("node", &self.node)
            .field("offset", &state.offset)
            .field("flags", &state.flags)
            .finish()
    }
}

#[derive(Clone)]
pub enum FdEntry {
    Keyboard,
    Console,
    /// A shared open file description. Cloning the `Arc` is what makes `dup`
    /// and `fork` share the file offset and status flags.
    File(Arc<FileDescription>),
    /// A pipe endpoint. Cloning shares the pipe, which is what makes `fork`
    /// inherit both ends and why an end closes only when every descriptor
    /// referring to it is gone.
    Pipe(Arc<PipeEnd>),
    Socket(SocketRef),
}

impl FdEntry {
    /// The VFS inode this descriptor keeps open, if any.
    pub fn node(&self) -> Option<NodeId> {
        match self {
            FdEntry::File(file) => Some(file.node),
            _ => None,
        }
    }
}

impl PartialEq for FdEntry {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (FdEntry::Keyboard, FdEntry::Keyboard) | (FdEntry::Console, FdEntry::Console) => true,
            (FdEntry::File(left), FdEntry::File(right)) => Arc::ptr_eq(left, right),
            (FdEntry::Pipe(left), FdEntry::Pipe(right)) => Arc::ptr_eq(left, right),
            (FdEntry::Socket(left), FdEntry::Socket(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl Eq for FdEntry {}

impl fmt::Debug for FdEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FdEntry::Keyboard => formatter.write_str("Keyboard"),
            FdEntry::Console => formatter.write_str("Console"),
            FdEntry::File(file) => formatter.debug_tuple("File").field(file).finish(),
            FdEntry::Pipe(end) => formatter.debug_tuple("Pipe").field(end).finish(),
            FdEntry::Socket(_) => formatter.write_str("Socket"),
        }
    }
}

/// Result of duplicating a descriptor.
///
/// `replaced` and `node` are handed back to the caller so it can raise the VFS
/// open count for the new descriptor and release a replaced file/pipe outside
/// the scheduler lock.
#[derive(Debug)]
pub struct DupOutcome {
    pub fd: u32,
    pub node: Option<NodeId>,
    pub replaced: Option<FdEntry>,
}

#[derive(Clone)]
pub struct FdTable {
    entries: [Option<FdEntry>; MAX_FDS],
    flags: [FdFlags; MAX_FDS],
}

impl FdTable {
    pub const fn new() -> Self {
        Self {
            entries: [
                Some(FdEntry::Keyboard),
                Some(FdEntry::Console),
                Some(FdEntry::Console),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ],
            flags: [0; MAX_FDS],
        }
    }

    /// Installs the standard console file descriptors.
    ///
    /// fd 0 reads from the keyboard, fd 1 and fd 2 write to the console.
    pub fn init_stdio(&mut self) {
        self.entries[0] = Some(FdEntry::Keyboard);
        self.entries[1] = Some(FdEntry::Console);
        self.entries[2] = Some(FdEntry::Console);
        self.flags[0] = 0;
        self.flags[1] = 0;
        self.flags[2] = 0;
    }

    #[allow(dead_code)]
    pub const fn empty() -> Self {
        Self {
            entries: [
                None, None, None, None, None, None, None, None, None, None, None, None, None, None,
                None, None,
            ],
            flags: [0; MAX_FDS],
        }
    }

    /// Installs `entry` at the lowest free descriptor, without `FD_CLOEXEC`.
    pub fn install(&mut self, entry: FdEntry) -> Result<u32, FdError> {
        self.install_from(entry, 0, 0)
    }

    /// Installs `entry` at the lowest free descriptor >= `min`.
    pub fn install_from(
        &mut self,
        entry: FdEntry,
        min: u32,
        flags: FdFlags,
    ) -> Result<u32, FdError> {
        let start = min as usize;
        if start >= MAX_FDS {
            return Err(FdError::NoFreeFd);
        }
        for fd in start..MAX_FDS {
            if self.entries[fd].is_none() {
                self.entries[fd] = Some(entry);
                self.flags[fd] = flags & FD_CLOEXEC;
                return Ok(fd as u32);
            }
        }
        Err(FdError::NoFreeFd)
    }

    pub fn open_file(&mut self, node: NodeId, flags: u32) -> Result<u32, FdError> {
        let cloexec = if flags & O_CLOEXEC != 0 {
            FD_CLOEXEC
        } else {
            0
        };
        // `O_CLOEXEC` is a per-descriptor flag on Linux, not part of F_GETFL.
        let file = File::with_flags(node, flags & !O_CLOEXEC);
        self.install_from(
            FdEntry::File(Arc::new(FileDescription::new(file))),
            0,
            cloexec,
        )
    }

    /// Number of descriptors that can still be allocated.
    pub fn free_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.is_none()).count()
    }

    /// Removes and returns a descriptor without dropping it under the caller's
    /// lock. Close paths use this so pipe teardown can wake peers safely.
    pub fn take(&mut self, fd: u32) -> Result<FdEntry, FdError> {
        let index = fd as usize;
        if index >= MAX_FDS {
            return Err(FdError::InvalidFd);
        }
        let entry = self.entries[index].take().ok_or(FdError::InvalidFd)?;
        self.flags[index] = 0;
        Ok(entry)
    }

    /// Removes `fd` and hands the entry back to the caller.
    ///
    /// Descriptors 0-2 are the standard console descriptors and cannot be
    /// closed. The entry is returned rather than dropped here so that a close
    /// path holding the scheduler lock can release a pipe endpoint (whose
    /// destructor wakes blocked peers) after unlocking.
    pub fn close(&mut self, fd: u32) -> Result<FdEntry, FdError> {
        if fd < 3 {
            return Err(FdError::InvalidFd);
        }
        self.take(fd)
    }

    /// Duplicates `oldfd` at the lowest free descriptor >= `min`.
    pub fn duplicate_lowest(
        &mut self,
        oldfd: u32,
        min: u32,
        flags: FdFlags,
    ) -> Result<DupOutcome, FdError> {
        let entry = self.entry(oldfd)?;
        let node = entry.node();
        let fd = self.install_from(entry, min, flags)?;
        Ok(DupOutcome {
            fd,
            node,
            replaced: None,
        })
    }

    /// Duplicates `oldfd` to exactly `newfd`, returning the entry it replaced.
    ///
    /// `oldfd == newfd` is the `dup2` no-op: it validates the descriptor but
    /// leaves both the entry and its per-descriptor flags untouched.
    pub fn duplicate_to(
        &mut self,
        oldfd: u32,
        newfd: u32,
        flags: FdFlags,
    ) -> Result<DupOutcome, FdError> {
        if newfd as usize >= MAX_FDS {
            return Err(FdError::InvalidFd);
        }
        if oldfd == newfd {
            self.entry(oldfd)?;
            return Ok(DupOutcome {
                fd: newfd,
                node: None,
                replaced: None,
            });
        }
        let entry = self.entry(oldfd)?;
        let node = entry.node();
        let replaced = self.replace(newfd, entry, flags);
        Ok(DupOutcome {
            fd: newfd,
            node,
            replaced,
        })
    }

    fn replace(&mut self, fd: u32, entry: FdEntry, flags: FdFlags) -> Option<FdEntry> {
        let index = fd as usize;
        self.flags[index] = flags & FD_CLOEXEC;
        self.entries[index].replace(entry)
    }

    /// Reads the per-descriptor flags (`F_GETFD`).
    pub fn fd_flags(&self, fd: u32) -> Result<FdFlags, FdError> {
        let index = fd as usize;
        if index >= MAX_FDS || self.entries[index].is_none() {
            return Err(FdError::InvalidFd);
        }
        Ok(self.flags[index])
    }

    /// Writes the per-descriptor flags (`F_SETFD`).
    pub fn set_fd_flags(&mut self, fd: u32, flags: FdFlags) -> Result<(), FdError> {
        let index = fd as usize;
        if index >= MAX_FDS || self.entries[index].is_none() {
            return Err(FdError::InvalidFd);
        }
        self.flags[index] = flags & FD_CLOEXEC;
        Ok(())
    }

    /// The shared description behind `fd`, if it is a file descriptor.
    pub fn file_description(&self, fd: u32) -> Result<Arc<FileDescription>, FdError> {
        match self.entry(fd)? {
            FdEntry::File(file) => Ok(file),
            _ => Err(FdError::InvalidFd),
        }
    }

    /// Removes every descriptor marked `FD_CLOEXEC` for `execve`.
    ///
    /// Entries are returned rather than dropped so the caller can release pipe
    /// endpoints and VFS open counts after unlocking the scheduler.
    pub fn take_cloexec(&mut self) -> Vec<FdEntry> {
        let mut removed = Vec::new();
        for fd in 0..MAX_FDS {
            if self.flags[fd] & FD_CLOEXEC == 0 {
                continue;
            }
            self.flags[fd] = 0;
            if let Some(entry) = self.entries[fd].take() {
                removed.push(entry);
            }
        }
        removed
    }

    /// One entry per open file descriptor, used by `fork` to duplicate the
    /// VFS open counts and by exit to release them.
    pub fn file_nodes(&self) -> Vec<NodeId> {
        self.entries
            .iter()
            .filter_map(|entry| entry.as_ref().and_then(FdEntry::node))
            .collect()
    }

    pub fn entry(&self, fd: u32) -> Result<FdEntry, FdError> {
        let index = fd as usize;
        if index >= MAX_FDS {
            return Err(FdError::InvalidFd);
        }
        self.entries[index]
            .clone()
            .ok_or(FdError::InvalidFd)
    }

    /// Test helper: moves the position shared by every descriptor of `fd`.
    #[allow(dead_code)]
    pub fn set_offset(&mut self, fd: u32, offset: u64) -> Result<(), FdError> {
        match self.file_description(fd) {
            Ok(file) => {
                file.set_offset(offset);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}
