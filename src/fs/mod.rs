pub mod binfmt_elf;
pub mod devfs;
pub mod elf;
pub mod ext2;
pub mod fd;
pub mod mbr;
pub mod pipe;
pub mod poll;
pub mod procfs;
pub mod tmpfs;
pub mod mount;
pub mod vfs;

use crate::drivers::ata;
use crate::proc::cred::Credentials;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use ext2::{BlockDevice, Ext2, Ext2Error};
use vfs::{DirCursor, DirEntry, File, NodeId, Stat, Vfs, VfsError};

static VFS: SpinLock<Option<Vfs>> = SpinLock::new(None);

pub struct MountInfo {
    pub partition: mbr::Partition,
    pub volume: String,
    pub block_size: usize,
    pub inode_size: u16,
    pub inodes: u32,
    pub blocks: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountError {
    Ata,
    Mbr(mbr::MbrError),
    PartitionOutOfRange,
    Ext2(Ext2Error),
}

impl core::fmt::Display for MountError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            MountError::Ata => write!(formatter, "ATA read failed"),
            MountError::Mbr(mbr::MbrError::Signature) => {
                write!(formatter, "no MBR signature 0x55AA")
            }
            MountError::Mbr(mbr::MbrError::NoPartition) => {
                write!(formatter, "no ext2 (type 0x83) partition")
            }
            MountError::Mbr(mbr::MbrError::OutOfRange) => {
                write!(formatter, "partition LBA out of range")
            }
            MountError::Mbr(mbr::MbrError::Misaligned) => {
                write!(formatter, "partition read misaligned")
            }
            MountError::PartitionOutOfRange => {
                write!(formatter, "partition extends beyond the ATA disk")
            }
            MountError::Ext2(error) => write!(formatter, "{}", error),
        }
    }
}

struct AtaDevice {
    start_lba: u32,
    sectors: u32,
}

impl AtaDevice {
    fn transfer_lba(
        &self,
        offset: u64,
        buffer_len: usize,
    ) -> Result<(u32, u32), Ext2Error> {
        if offset % 512 != 0 || buffer_len % 512 != 0 || buffer_len == 0 {
            return Err(Ext2Error::Device);
        }
        let count = (buffer_len / 512) as u32;
        let lba = mbr::absolute_lba(self.start_lba, offset).map_err(|_| Ext2Error::OutOfBounds)?;
        let end = lba as u64 + count as u64;
        let partition_end = self.start_lba as u64 + self.sectors as u64;
        if end > partition_end {
            return Err(Ext2Error::OutOfBounds);
        }
        Ok((lba, count))
    }
}

impl BlockDevice for AtaDevice {
    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), Ext2Error> {
        let (lba, count) = self.transfer_lba(offset, buffer.len())?;
        ata::read_sectors(lba, count as usize, buffer).map_err(|_| Ext2Error::Device)
    }

    fn write_at(&mut self, offset: u64, buffer: &[u8]) -> Result<(), Ext2Error> {
        let (lba, count) = self.transfer_lba(offset, buffer.len())?;
        ata::write_sectors(lba, count as usize, buffer).map_err(|_| Ext2Error::Device)
    }

    fn flush(&mut self) -> Result<(), Ext2Error> {
        ata::flush().map_err(|_| Ext2Error::Device)
    }
}

pub fn mount(disk_sectors: u32) -> Result<MountInfo, MountError> {
    let mut mbr_block = [0u8; 512];
    ata::read_sectors(0, 1, &mut mbr_block).map_err(|_| MountError::Ata)?;
    let partition = mbr::partition(&mbr_block).map_err(MountError::Mbr)?;
    let end = partition
        .start_lba
        .checked_add(partition.sectors)
        .ok_or(MountError::PartitionOutOfRange)?;
    if end > disk_sectors {
        return Err(MountError::PartitionOutOfRange);
    }
    let device = AtaDevice {
        start_lba: partition.start_lba,
        sectors: partition.sectors,
    };
    let filesystem = Ext2::mount_rw(device).map_err(MountError::Ext2)?;
    let volume = String::from(filesystem.superblock().volume_name());
    let info = MountInfo {
        partition,
        volume,
        block_size: filesystem.superblock().block_size(),
        inode_size: filesystem.superblock().inode_size(),
        inodes: filesystem.superblock().inodes_count(),
        blocks: filesystem.superblock().blocks_count(),
    };
    let mut vfs = VFS.lock();
    *vfs = Some(Vfs::new(Box::new(filesystem)));
    Ok(info)
}

pub fn root() -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.root_node()
}

pub fn readdir(node: NodeId, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.readdir(node, cursor)
}

pub fn open(path: &str, cred: &Credentials) -> Result<File, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.open(path, cred)
}

pub fn open_with_flags(path: &str, flags: u32, mode: u16, cred: &Credentials) -> Result<File, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.open_with_flags(path, flags, mode, cred)
}

pub fn stat_path(path: &str, cred: &Credentials) -> Result<Stat, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.stat(path, cred)
}

pub fn read_node(node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.read_at(node, offset, buffer)
}

#[allow(dead_code)]
pub fn stat_node(node: NodeId) -> Result<Stat, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.stat_node(node)
}

pub fn write_node(node: NodeId, offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.write_at(node, offset, buffer)
}

/// Append under a single VFS lock so the chosen offset and the write cannot be
/// interleaved with another writer.
pub fn append_node(node: NodeId, buffer: &[u8]) -> Result<(usize, u64), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    let mut file = File::new(node);
    vfs.append(&mut file, buffer)
}

pub fn truncate_node(node: NodeId, size: u64) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.truncate(node, size)
}

pub fn truncate_path(path: &str, size: u64, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.truncate_path(path, size, cred)
}

pub fn chmod(path: &str, mode: u16, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.chmod(path, mode, cred)
}

pub fn chmod_node(node: NodeId, mode: u16, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.chmod_node(node, mode, cred)
}

pub fn chown(path: &str, uid: Option<u32>, gid: Option<u32>, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.chown(path, uid, gid, cred)
}

pub fn lchown(path: &str, uid: Option<u32>, gid: Option<u32>, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.lchown(path, uid, gid, cred)
}

pub fn chown_node(node: NodeId, uid: Option<u32>, gid: Option<u32>, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.chown_node(node, uid, gid, cred)
}

pub fn utimens(
    path: &str,
    atime: Option<u32>,
    mtime: Option<u32>,
    cred: &Credentials,
    follow: bool,
) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.utimens(path, atime, mtime, cred, follow)
}

pub fn utimens_node(
    node: NodeId,
    atime: Option<u32>,
    mtime: Option<u32>,
    cred: &Credentials,
) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.utimens_node(node, atime, mtime, cred)
}

pub fn mkdir(path: &str, mode: u16, cred: &Credentials) -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.mkdir(path, mode, cred)
}

pub fn create_socket(path: &str, mode: u16, cred: &Credentials) -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.create_socket(path, mode, cred)
}

pub fn lookup_socket(path: &str, cred: &Credentials) -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.lookup_socket(path, cred)
}

pub fn rmdir(path: &str, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.rmdir(path, cred)
}

pub fn unlink(path: &str, cred: &Credentials) -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.unlink(path, cred)
}

pub fn rename(old_path: &str, new_path: &str, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.rename(old_path, new_path, cred)
}

/// Account for a descriptor inherited by `fork` or copied by `dup`.
pub fn retain_node(node: NodeId) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.retain(node);
    Ok(())
}

/// Release one descriptor, finishing a deferred unlink on the final close.
pub fn close_node(node: NodeId) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.close(node)
}

/// Flush dirty metadata and mark the superblock clean.
pub fn sync() -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.sync()
}

pub fn seek(file: &mut File, offset: i64, whence: u8) -> Result<u64, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.seek(file, offset, whence)
}

pub fn mount_fs(path: &str, fs: Box<dyn vfs::FileSystem>) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.add_mount(path, fs).map(|_| ())
}

pub fn symlink(target: &str, linkpath: &str, cred: &Credentials) -> Result<NodeId, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.symlink(target, linkpath, cred)
}

pub fn link(oldpath: &str, newpath: &str, cred: &Credentials) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.link(oldpath, newpath, cred)
}

pub fn readlink(path: &str, cred: &Credentials) -> Result<alloc::vec::Vec<u8>, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.readlink_path(path, cred)
}

pub fn lstat_path(path: &str, cred: &Credentials) -> Result<vfs::Stat, VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.lstat(path, cred)
}

pub fn umount(path: &str) -> Result<(), VfsError> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(VfsError::NotMounted)?;
    vfs.remove_mount(path)
}

pub fn is_mount_point(path: &str) -> bool {
    let guard = VFS.lock();
    guard
        .as_ref()
        .map(|vfs| vfs.is_mount_point(path))
        .unwrap_or(false)
}

#[cfg(target_os = "none")]
pub struct KernelProcInfo;

#[cfg(target_os = "none")]
impl procfs::ProcInfo for KernelProcInfo {
    fn uptime_ticks(&self) -> u64 {
        crate::proc::scheduler::current_ticks()
    }

    fn free_frames(&self) -> usize {
        crate::mm::frame_stats().0
    }

    fn total_frames(&self) -> usize {
        crate::mm::frame_stats().1
    }

    fn current_pid(&self) -> u32 {
        crate::proc::scheduler::current_tgid().unwrap_or(0)
    }

    fn list_processes(&self) -> alloc::vec::Vec<procfs::ProcEntry> {
        crate::proc::scheduler::list_proc_snapshots()
            .into_iter()
            .map(|s| procfs::ProcEntry {
                pid: s.pid,
                tgid: s.tgid,
                ppid: s.ppid,
                pgid: s.pgid,
                sid: s.sid,
                state_char: s.state_char,
                name: s.name,
                vm_size_kb: 0,
                uid: s.uid,
                euid: s.euid,
                gid: s.gid,
                egid: s.egid,
            })
            .collect()
    }
}

#[cfg(target_os = "none")]
pub fn auto_mount_virtual() {
    use alloc::boxed::Box;

    let root_cred = Credentials::root();
    let dirs = ["/dev", "/proc", "/tmp"];
    for dir in &dirs {
        let _ = mkdir(dir, 0o755, &root_cred);
    }

    let seed = crate::proc::scheduler::current_ticks() | 1;
    if let Err(e) = mount_fs("/dev", Box::new(devfs::DevFs::new(seed))) {
        crate::kprintln!("devfs mount failed: {}", e);
    } else {
        crate::kprintln!("devfs mounted at /dev");
    }

    if let Err(e) = mount_fs("/proc", Box::new(procfs::ProcFs::new(Box::new(KernelProcInfo)))) {
        crate::kprintln!("procfs mount failed: {}", e);
    } else {
        crate::kprintln!("procfs mounted at /proc");
    }

    if let Err(e) = mount_fs("/tmp", Box::new(tmpfs::TmpFs::new_with_root_mode(0o1777))) {
        crate::kprintln!("tmpfs mount failed: {}", e);
    } else {
        crate::kprintln!("tmpfs mounted at /tmp");
    }
}
